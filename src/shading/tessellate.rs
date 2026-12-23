//! División de triángulos y parches en triángulos de Gouraud.
//!
//! La división se hace al leer el sombreado, sin conocer la escala de la
//! página: la tolerancia geométrica es una fracción del tamaño de la malla.

use super::{MeshVertex, ShadingKind, byte_color};
use crate::color::Space;
use crate::error::Error;
use crate::function::Function;
use crate::geom::Point;
use std::sync::Arc;

/// Error geométrico admitido: la extensión de la malla dividida por esto.
const FLATNESS: f64 = 4000.0;
/// Máximo de divisiones de un lado.
const MAX_DIVISIONS: usize = 64;
/// Triángulos que puede producir una malla.
const TRIANGLE_BUDGET: usize = 1 << 20;

/// Componentes de color que admite un vértice sin función.
pub(super) const COLORS: usize = 4;
/// Divisiones mínimas cuando el paso a RGB no es lineal.
const CONVERTED_DIVISIONS: usize = 8;

/// Vértice antes de dividir. Con función, `color[0]` es el parámetro `t`.
#[derive(Debug, Clone, Copy)]
pub(super) struct Vertex {
    pub point: Point,
    pub color: [f64; COLORS],
}

/// Parche tensor: rejilla de control `[i][j]` y colores en `[u][v]`.
#[derive(Debug, Clone, Copy)]
pub(super) struct Patch {
    pub grid: [[Point; 4]; 4],
    pub corners: [[[f64; COLORS]; 2]; 2],
}

/// Acumula tiras de triángulos en una retícula de dos columnas.
///
/// La retícula une cada fila con la siguiente mediante dos triángulos. Para
/// saltar de una tira a otra se repiten vértices, y todos los triángulos del
/// salto tienen área cero: no pintan nada.
pub(super) struct Strips<F> {
    vertices: Vec<MeshVertex>,
    space: Space,
    function: Option<F>,
    /// Anchura del intervalo de `t` en `Decode`.
    parameter_span: f64,
}

impl Strips<Arc<Function>> {
    pub(super) fn new(
        space: &Space,
        function: Option<Arc<Function>>,
        decode: &[(f64, f64)],
    ) -> Self {
        let parameter_span = decode.get(2).map_or(1.0, |&(lo, hi)| (hi - lo).abs());
        Strips {
            vertices: Vec::new(),
            space: space.clone(),
            function,
            parameter_span,
        }
    }

    fn shade(&self, v: Vertex) -> Result<MeshVertex, Error> {
        let rgb = match &self.function {
            Some(function) => {
                let mut out = [0.0; 3];
                function.eval(&[v.color[0]], &mut out)?;
                out
            }
            None => self.direct(v.color)?,
        };
        Ok(MeshVertex {
            x: v.point.x as f32,
            y: v.point.y as f32,
            color: rgb.map(byte_color),
        })
    }

    /// Color RGB de unas componentes del espacio de la malla.
    fn direct(&self, color: [f64; COLORS]) -> Result<[f64; 3], Error> {
        // Gris y RGB sin pasar por `f32`, que puede mover un nivel.
        match self.space {
            Space::Gray => return Ok([color[0].clamp(0.0, 1.0); 3]),
            Space::Rgb => return Ok([0, 1, 2].map(|i| color[i].clamp(0.0, 1.0))),
            _ => {}
        }
        let n = self.space.components().min(COLORS);
        let rgb = self.space.to_rgb(&color[..n])?;
        Ok(rgb.map_or([1.0; 3], |rgb| rgb.map(f64::from)))
    }

    /// Divisiones que pide el paso a RGB: con gris, RGB o función, ninguna.
    fn space_divisions(&self) -> usize {
        match (&self.function, &self.space) {
            (None, Space::Gray | Space::Rgb) | (Some(_), _) => 1,
            _ => CONVERTED_DIVISIONS,
        }
    }

    /// Divisiones para que la función se siga de cerca entre los colores dados.
    fn function_divisions(&self, colors: &[[f64; COLORS]]) -> usize {
        if self.function.is_none() || self.parameter_span <= 0.0 {
            return 1;
        }
        let (lo, hi) = colors.iter().fold((f64::MAX, f64::MIN), |(lo, hi), c| {
            (lo.min(c[0]), hi.max(c[0]))
        });
        divisions((hi - lo) / self.parameter_span * MAX_DIVISIONS as f64)
    }

    /// Empieza una tira, con el salto desde la anterior.
    fn start(&mut self, row: [MeshVertex; 2]) {
        if let Some(&last) = self.vertices.last() {
            self.vertices.extend([last, last, row[0], row[0]]);
        }
        self.vertices.extend(row);
    }

    pub(super) fn triangles(&mut self, triangles: &[[Vertex; 3]]) -> Result<(), Error> {
        let limit = budget_divisions(triangles.len(), 1);
        for triangle in triangles {
            let colors = triangle.map(|v| v.color);
            let divisions = self
                .function_divisions(&colors)
                .max(self.space_divisions())
                .min(limit);
            self.triangle(*triangle, divisions)?;
        }
        Ok(())
    }

    /// Divide el triángulo en `n²` iguales, en `n` tiras paralelas a `ab`.
    fn triangle(&mut self, [a, b, c]: [Vertex; 3], n: usize) -> Result<(), Error> {
        let at = |i: usize, j: usize| {
            let (s, t) = (i as f64 / n as f64, j as f64 / n as f64);
            let mix = |p: f64, q: f64, r: f64| p * (1.0 - s - t) + q * s + r * t;
            Vertex {
                point: Point::new(
                    mix(a.point.x, b.point.x, c.point.x),
                    mix(a.point.y, b.point.y, c.point.y),
                ),
                color: std::array::from_fn(|k| mix(a.color[k], b.color[k], c.color[k])),
            }
        };
        for j in 0..n {
            for i in 0..=n - j {
                let above = at(i.min(n - j - 1), j + 1);
                let row = [self.shade(at(i, j))?, self.shade(above)?];
                if i == 0 {
                    self.start(row);
                } else {
                    self.vertices.extend(row);
                }
            }
        }
        Ok(())
    }

    /// Divide todos los parches con las mismas divisiones: así los lados
    /// compartidos coinciden y no quedan rendijas.
    pub(super) fn patches(&mut self, patches: &[Patch]) -> Result<(), Error> {
        let tolerance = extent(patches) / FLATNESS;
        let mut n = self.space_divisions();
        for patch in patches {
            let colors = [
                patch.corners[0][0],
                patch.corners[0][1],
                patch.corners[1][0],
                patch.corners[1][1],
            ];
            n = n
                .max(patch.geometry_divisions(tolerance))
                .max(self.function_divisions(&colors))
                .max(patch.color_divisions());
        }
        let n = n.min(budget_divisions(patches.len(), 2));
        for patch in patches {
            self.patch(patch, n)?;
        }
        Ok(())
    }

    /// Tiras de `v` creciente, cada una con `u` creciente: si el parche se
    /// pliega, gana lo de `v` mayor y, a igual `v`, lo de `u` mayor.
    fn patch(&mut self, patch: &Patch, n: usize) -> Result<(), Error> {
        for j in 0..n {
            for i in 0..=n {
                let u = i as f64 / n as f64;
                let low = patch.at(u, j as f64 / n as f64);
                let high = patch.at(u, (j + 1) as f64 / n as f64);
                let row = [self.shade(low)?, self.shade(high)?];
                if i == 0 {
                    self.start(row);
                } else {
                    self.vertices.extend(row);
                }
            }
        }
        Ok(())
    }

    pub(super) fn into_mesh(mut self) -> Result<ShadingKind, Error> {
        if self.vertices.is_empty() {
            return Err(Error::Invalid("malla de sombreado sin datos".into()));
        }
        self.vertices.shrink_to_fit();
        let rows = u32::try_from(self.vertices.len() / 2)
            .map_err(|_| Error::Unsupported("malla demasiado grande".into()))?;
        Ok(ShadingKind::LatticeMesh {
            columns: 2,
            rows,
            vertices: self.vertices.into(),
        })
    }
}

impl Patch {
    fn at(&self, u: f64, v: f64) -> Vertex {
        let (bu, bv) = (bernstein(u), bernstein(v));
        let mut point = Point::new(0.0, 0.0);
        for (i, wu) in bu.iter().enumerate() {
            for (j, wv) in bv.iter().enumerate() {
                point.x += wu * wv * self.grid[i][j].x;
                point.y += wu * wv * self.grid[i][j].y;
            }
        }
        let [[c00, c01], [c10, c11]] = self.corners;
        let color = std::array::from_fn(|k| {
            let low = c00[k] * (1.0 - v) + c01[k] * v;
            let high = c10[k] * (1.0 - v) + c11[k] * v;
            low * (1.0 - u) + high * u
        });
        Vertex { point, color }
    }

    /// Divisiones según las segundas diferencias y el alabeo de la rejilla.
    fn geometry_divisions(&self, tolerance: f64) -> usize {
        let g = &self.grid;
        let norm = |x: f64, y: f64| x.hypot(y);
        let bend =
            |a: Point, b: Point, c: Point| norm(a.x - 2.0 * b.x + c.x, a.y - 2.0 * b.y + c.y);
        let mut worst = 0.0f64;
        for i in 0..4 {
            for j in 0..2 {
                worst = worst.max(bend(g[i][j], g[i][j + 1], g[i][j + 2]));
                worst = worst.max(bend(g[j][i], g[j + 1][i], g[j + 2][i]));
            }
        }
        for i in 0..3 {
            for j in 0..3 {
                let (a, b, c, d) = (g[i][j], g[i + 1][j], g[i][j + 1], g[i + 1][j + 1]);
                worst = worst.max(norm(a.x - b.x - c.x + d.x, a.y - b.y - c.y + d.y));
            }
        }
        if tolerance > 0.0 {
            divisions((0.75 * worst / tolerance).sqrt())
        } else {
            1
        }
    }

    /// Divisiones para que el color bilineal no se desvíe más de medio nivel.
    /// Con función lo decide `function_divisions`, que es más exigente.
    fn color_divisions(&self) -> usize {
        let [[c00, c01], [c10, c11]] = self.corners;
        let twist = (0..COLORS)
            .map(|k| (c00[k] - c01[k] - c10[k] + c11[k]).abs())
            .fold(0.0, f64::max);
        divisions((twist.min(2.0) * 127.5).sqrt())
    }
}

/// Puntos interiores de un parche de Coons visto como tensor (ISO 32000, 8.7.4.5.7).
pub(super) fn fill_coons_interior(g: &mut [[Point; 4]; 4]) {
    for (i, j) in [(1, 1), (1, 2), (2, 1), (2, 2)] {
        // Se numera desde la esquina más cercana al punto interior.
        let row = |k: usize| if i == 1 { k } else { 3 - k };
        let col = |k: usize| if j == 1 { k } else { 3 - k };
        let p = |a: usize, b: usize| g[row(a)][col(b)];
        let value = |f: fn(Point) -> f64| {
            (-4.0 * f(p(0, 0)) + 6.0 * (f(p(0, 1)) + f(p(1, 0))) - 2.0 * (f(p(0, 3)) + f(p(3, 0)))
                + 3.0 * (f(p(3, 1)) + f(p(1, 3)))
                - f(p(3, 3)))
                / 9.0
        };
        g[i][j] = Point::new(value(|q| q.x), value(|q| q.y));
    }
}

fn bernstein(t: f64) -> [f64; 4] {
    let s = 1.0 - t;
    [s * s * s, 3.0 * s * s * t, 3.0 * s * t * t, t * t * t]
}

/// Redondea hacia arriba a un número de divisiones válido.
fn divisions(wanted: f64) -> usize {
    (wanted.ceil() as usize).clamp(1, MAX_DIVISIONS)
}

/// Divisiones que caben en el presupuesto: cada pieza da `per_square · n²`.
fn budget_divisions(pieces: usize, per_square: usize) -> usize {
    (TRIANGLE_BUDGET / (pieces.max(1) * per_square))
        .isqrt()
        .max(1)
}

/// Lado mayor de la caja de todos los puntos de control.
fn extent(patches: &[Patch]) -> f64 {
    let mut lo = [f64::MAX; 2];
    let mut hi = [f64::MIN; 2];
    for p in patches.iter().flat_map(|p| p.grid.iter().flatten()) {
        lo = [lo[0].min(p.x), lo[1].min(p.y)];
        hi = [hi[0].max(p.x), hi[1].max(p.y)];
    }
    (hi[0] - lo[0]).max(hi[1] - lo[1]).max(0.0)
}
