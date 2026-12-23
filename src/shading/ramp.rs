//! Tabla densa del color de un sombreado axial o radial frente al parámetro.
//!
//! Con 64 muestras por píxel, evaluar la función en cada una cuesta miles de
//! instrucciones. La tabla guarda `STEPS` tramos y solo interpola los que se
//! apartan de la función, en su punto medio, menos de `TOLERANCE`; en los demás
//! (saltos, picos, curvas cerradas) la función se evalúa de verdad.

use super::{Shading, ShadingKind};
use crate::function::BatchFunction;
use crate::geom::Point;

const STEPS: usize = 1024;
/// Medio nivel de 8 bits.
const TOLERANCE: f32 = 0.5 / 255.0;
/// Tramos que un píxel puede abarcar para resolverse con un color.
const SPAN: usize = 8;

pub(crate) struct Ramp {
    low: f64,
    /// Tramos por unidad del parámetro.
    scale: f64,
    nodes: Vec<[f32; 3]>,
    smooth: Vec<bool>,
}

impl Ramp {
    /// La tabla de un sombreado axial o radial; `None` en los demás o si el
    /// dominio de `t` es un punto.
    pub(crate) fn new(shade: &Shading, batch: &BatchFunction) -> Option<Self> {
        let domain = match &shade.kind {
            ShadingKind::Axial { domain, .. } | ShadingKind::Radial { domain, .. } => *domain,
            ShadingKind::FunctionBased { .. } | ShadingKind::LatticeMesh { .. } => return None,
        };
        let (low, high) = (domain[0].min(domain[1]), domain[0].max(domain[1]));
        let scale = STEPS as f64 / (high - low);
        if !(scale.is_finite() && scale > 0.0) {
            return None;
        }
        // Los pares son los nodos y los impares, los puntos medios.
        let ts: Vec<f64> = (0..=2 * STEPS)
            .map(|i| low + (high - low) * (i as f64 / (2 * STEPS) as f64))
            .collect();
        let mut colors = vec![None; ts.len()];
        batch.eval_flat(&ts, &mut colors);
        let nodes = colors
            .iter()
            .step_by(2)
            .map(|c| c.unwrap_or_default())
            .collect();
        let smooth = (0..STEPS)
            .map(|i| match colors[2 * i..2 * i + 3] {
                [Some(a), Some(m), Some(b)] => {
                    (0..3).all(|k| ((a[k] + b[k]) * 0.5 - m[k]).abs() <= TOLERANCE)
                }
                _ => false,
            })
            .collect();
        Some(Self {
            low,
            scale,
            nodes,
            smooth,
        })
    }

    /// El color interpolado en `t`, o `None` donde hay que evaluar la función.
    #[inline]
    fn at(&self, t: f64) -> Option<[f32; 3]> {
        let x = (t - self.low) * self.scale;
        if !(0.0..=STEPS as f64).contains(&x) {
            return None;
        }
        let i = (x as usize).min(STEPS - 1);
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
        let index = |v: f64| (((v - self.low) * self.scale) as usize).min(STEPS - 1);
        let (first, last) = (
            index(low).saturating_sub(1),
            (index(high) + 1).min(STEPS - 1),
        );
        if last - first > SPAN || !self.smooth[first..=last].iter().all(|&s| s) {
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
