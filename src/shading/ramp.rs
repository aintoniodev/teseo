//! Tabla densa del color de un sombreado axial o radial frente al parámetro.
//!
//! Con 64 muestras por píxel, evaluar la función en cada una cuesta miles de
//! instrucciones. La tabla guarda `STEPS` tramos y solo interpola los que se
//! apartan de la función, en su punto medio, menos de `TOLERANCE`; en los demás
//! (saltos, picos, curvas cerradas) la función se evalúa de verdad.

use super::{Shading, ShadingKind};
use crate::function::BatchFunction;
use crate::geom::{Matrix, Point};
use std::sync::OnceLock;

/// Tramos de la tabla, y los de la fina para las funciones con muchos tramos
/// que no se pueden interpolar (muestreadas con más muestras que tramos).
const STEPS: usize = 1024;
const FINE_STEPS: usize = 8192;
/// Medio nivel de 8 bits.
const TOLERANCE: f32 = 0.5 / 255.0;
/// Parte del dominio que un píxel puede abarcar para resolverse con un color.
const SPAN: f64 = 1.0 / 128.0;

pub(crate) struct Ramp {
    low: f64,
    /// Tramos por unidad del parámetro.
    scale: f64,
    nodes: Vec<[f32; 3]>,
    smooth: Vec<bool>,
    /// La función tiene partes de las que no se conocen los cortes.
    opaque: Option<Opaque>,
}

/// Lo que hace falta para afinar después la tabla de una función opaca.
struct Opaque {
    cuts: Vec<f64>,
    /// La de `FINE_STEPS`, si algún píxel la pide.
    fine: OnceLock<Box<Ramp>>,
}

impl Ramp {
    /// La tabla de un sombreado axial o radial; `None` en los demás o si el
    /// dominio de `t` es un punto.
    pub(crate) fn new(shade: &Shading, batch: &BatchFunction) -> Option<Self> {
        let (domain, function) = match &shade.kind {
            ShadingKind::Axial {
                domain, function, ..
            }
            | ShadingKind::Radial {
                domain, function, ..
            } => (*domain, function),
            ShadingKind::FunctionBased { .. } | ShadingKind::LatticeMesh { .. } => return None,
        };
        let (low, high) = (domain[0].min(domain[1]), domain[0].max(domain[1]));
        if high <= low || !(high - low).is_finite() {
            return None;
        }
        // Con más cortes que tramos la tabla no serviría.
        let cuts = function.cuts(low, high, FINE_STEPS)?;
        let at = |steps: usize| {
            let mut ramp = Self::sample(batch, low, high, steps);
            ramp.probe(batch, &cuts.at);
            ramp
        };
        let mut ramp = at(STEPS);
        let rough = ramp.smooth.iter().filter(|&&smooth| !smooth).count();
        if rough > STEPS / 8 {
            ramp = at(FINE_STEPS);
        }
        ramp.opaque = cuts.opaque.then(|| Opaque {
            cuts: cuts.at,
            fine: OnceLock::new(),
        });
        Some(ramp)
    }

    /// Prueba la función a los dos lados de cada corte: una franja más
    /// estrecha que medio tramo no toca ningún nodo ni punto medio.
    fn probe(&mut self, batch: &BatchFunction, cuts: &[f64]) {
        let before = 1e-9 / self.scale;
        let ts: Vec<f64> = cuts.iter().flat_map(|&c| [c - before, c]).collect();
        let mut colors = vec![None; ts.len()];
        batch.eval_flat(&ts, &mut colors);
        for (&t, color) in ts.iter().zip(colors) {
            let x = ((t - self.low) * self.scale).max(0.0);
            let i = (x as usize).min(self.smooth.len() - 1);
            let f = (x - i as f64) as f32;
            let (a, b) = (self.nodes[i], self.nodes[i + 1]);
            let straight = color.is_some_and(|c| {
                (0..3).all(|k| (a[k] + (b[k] - a[k]) * f - c[k]).abs() <= TOLERANCE)
            });
            self.smooth[i] &= straight;
        }
    }

    /// La tabla que vale donde un píxel abarca al menos `step` en `t`, si
    /// hay alguna. De una función opaca no se sabe qué hay entre muestras, así
    /// que un tramo no puede medir más de un píxel. Solo depende de `step`: el
    /// dibujo no cambia con el orden de las bandas.
    pub(crate) fn select(&self, batch: &BatchFunction, step: f64) -> Option<&Self> {
        let Some(opaque) = &self.opaque else {
            return Some(self);
        };
        if step * self.scale >= 1.0 {
            return Some(self);
        }
        let steps = self.smooth.len();
        let resolved = step * self.scale * (FINE_STEPS / steps) as f64 >= 1.0;
        (steps < FINE_STEPS && resolved).then(|| {
            &**opaque.fine.get_or_init(|| {
                let high = self.low + steps as f64 / self.scale;
                let mut fine = Self::sample(batch, self.low, high, FINE_STEPS);
                fine.probe(batch, &opaque.cuts);
                Box::new(fine)
            })
        })
    }

    fn sample(batch: &BatchFunction, low: f64, high: f64, steps: usize) -> Self {
        // Los pares son los nodos y los impares, los puntos medios.
        let ts: Vec<f64> = (0..=2 * steps)
            .map(|i| low + (high - low) * (i as f64 / (2 * steps) as f64))
            .collect();
        let mut colors = vec![None; ts.len()];
        batch.eval_flat(&ts, &mut colors);
        let nodes = colors
            .iter()
            .step_by(2)
            .map(|c| c.unwrap_or_default())
            .collect();
        let smooth = (0..steps)
            .map(|i| match colors[2 * i..2 * i + 3] {
                [Some(a), Some(m), Some(b)] => {
                    (0..3).all(|k| ((a[k] + b[k]) * 0.5 - m[k]).abs() <= TOLERANCE)
                }
                _ => false,
            })
            .collect();
        Self {
            low,
            scale: steps as f64 / (high - low),
            nodes,
            smooth,
            opaque: None,
        }
    }

    /// El color interpolado en `t`, o `None` donde hay que evaluar la función.
    #[inline]
    fn at(&self, t: f64) -> Option<[f32; 3]> {
        let x = (t - self.low) * self.scale;
        if !(0.0..=self.smooth.len() as f64).contains(&x) {
            return None;
        }
        let i = (x as usize).min(self.smooth.len() - 1);
        if !self.smooth[i] {
            return None;
        }
        let f = (x - i as f64) as f32;
        let (a, b) = (self.nodes[i], self.nodes[i + 1]);
        Some([
            a[0] + (b[0] - a[0]) * f,
            a[1] + (b[1] - a[1]) * f,
            a[2] + (b[2] - a[2]) * f,
        ])
    }
}

impl Ramp {
    /// El color medio de un píxel a partir de `t` en sus cuatro esquinas y su
    /// centro, o `None` si hay que tomar todas las muestras. Vale cuando `t`
    /// es casi lineal en el píxel y el color casi lineal en `t`.
    fn average(&self, t: [f64; 5]) -> Option<[f32; 3]> {
        let [a, b, c, d, center] = t;
        let low = t.into_iter().fold(f64::INFINITY, f64::min);
        let high = t.into_iter().fold(f64::NEG_INFINITY, f64::max);
        let corners = (a + b + c + d) * 0.25;
        // En el vértice de un radial `t` se dobla y las esquinas no bastan.
        if (corners - center).abs() * self.scale > 0.5 {
            return None;
        }
        let end = self.smooth.len() - 1;
        let index = |v: f64| (((v - self.low) * self.scale) as usize).min(end);
        let (first, last) = (index(low).saturating_sub(1), (index(high) + 1).min(end));
        let span = (self.smooth.len() as f64 * SPAN) as usize;
        if last - first > span || !self.smooth[first..=last].iter().all(|&s| s) {
            return None;
        }
        let (from, to) = (self.nodes[first], self.nodes[last + 1]);
        let per_node = 1.0 / (last + 1 - first) as f32;
        let straight = self.nodes[first..=last + 1]
            .iter()
            .enumerate()
            .all(|(i, node)| {
                let f = i as f32 * per_node;
                (0..3).all(|k| (from[k] + (to[k] - from[k]) * f - node[k]).abs() <= TOLERANCE)
            });
        if !straight {
            return None;
        }
        self.at((corners + 2.0 * center) / 3.0)
    }
}

impl Shading {
    /// Cuánto cambia `t` como poco de un píxel al siguiente en la dirección
    /// en que más cambia, con `inverse` del dispositivo al sombreado.
    pub(crate) fn pixel_step(&self, inverse: &Matrix) -> f64 {
        let Matrix { a, b, c, d, .. } = *inverse;
        match &self.kind {
            ShadingKind::Axial { coords, domain, .. } => {
                let (dx, dy) = (coords[2] - coords[0], coords[3] - coords[1]);
                let gradient = (a * dx + b * dy).hypot(c * dx + d * dy);
                gradient / (dx * dx + dy * dy) * (domain[1] - domain[0]).abs()
            }
            ShadingKind::Radial { coords, domain, .. } => {
                let reach = (coords[3] - coords[0]).hypot(coords[4] - coords[1])
                    + (coords[5] - coords[2]).abs();
                // Cota inferior del menor estiramiento de la matriz.
                let pixel = (a * d - b * c).abs() / (a * a + b * b + c * c + d * d).sqrt();
                pixel / reach * (domain[1] - domain[0]).abs()
            }
            ShadingKind::FunctionBased { .. } | ShadingKind::LatticeMesh { .. } => 0.0,
        }
    }

    /// El color del píxel de esquinas y centro `points`, si basta uno.
    pub(crate) fn ramp_pixel(&self, ramp: &Ramp, points: [Point; 5]) -> Option<[f32; 3]> {
        let mut t = [0.0; 5];
        for (slot, p) in t.iter_mut().zip(points) {
            *slot = self.parameter(p)?;
        }
        ramp.average(t)
    }

    /// Como `colors_at` en un sombreado axial o radial, con su tabla.
    pub(crate) fn ramp_colors_at(
        &self,
        ramp: &Ramp,
        batch: &BatchFunction,
        points: &[Point],
        out: &mut [Option<[f32; 3]>],
    ) {
        let (mut rest, mut indices) = (Vec::new(), Vec::new());
        for (i, (p, slot)) in points.iter().zip(out.iter_mut()).enumerate() {
            *slot = None;
            let Some(t) = self.parameter(*p) else {
                continue;
            };
            match ramp.at(t) {
                Some(color) => *slot = Some(color),
                None => {
                    rest.push(t);
                    indices.push(i);
                }
            }
        }
        if rest.is_empty() {
            return;
        }
        let mut colors = vec![None; rest.len()];
        batch.eval_flat(&rest, &mut colors);
        for (i, color) in indices.into_iter().zip(colors) {
            out[i] = color;
        }
    }
}
