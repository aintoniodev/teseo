//! Texto de una página con su posición, y búsqueda (ISO 32000, 9.10).
//!
//! `page_text` recorre el contenido siguiendo solo el texto: no dibuja, no
//! decodifica imágenes ni evalúa sombreados. Cada carácter sale con su caja en
//! puntos, en el espacio de `View`: origen arriba a la izquierda, `y` hacia
//! abajo, con `/Rotate` y `/UserUnit` aplicados. Para pasar a píxeles de una
//! imagen de lado `side`, multiplica por `side / max(ancho, alto)`.
//!
//! El orden es el del contenido; los espacios y saltos de línea que el PDF no
//! escribe se deducen de las posiciones (`TextChar::synthetic`).

mod font;
mod search;
pub(crate) mod tounicode;
pub mod unicode;
mod walk;

#[cfg(test)]
mod tests;

use crate::document::Document;
use crate::error::Error;
use crate::geom::{Matrix, Point, Rect};
use crate::pages::PageInfo;
use crate::view::{View, page_size_pt};
use walk::{Placed, Walker};

pub use search::search;

/// Un carácter de la página.
#[derive(Debug, Clone, PartialEq)]
pub struct TextChar {
    pub ch: char,
    /// Caja en puntos; para texto girado, la que envuelve al glifo.
    pub rect: Rect,
    /// Espacio o salto de línea deducido de las posiciones, no escrito.
    pub synthetic: bool,
}

/// Texto de una página, en orden de lectura.
#[derive(Debug, Clone, PartialEq)]
pub struct PageText {
    pub chars: Vec<TextChar>,
    /// Tamaño de la página en puntos.
    pub width: f64,
    pub height: f64,
}

impl PageText {
    /// El texto sin las cajas; los saltos de línea salen como `\n`.
    pub fn text(&self) -> String {
        self.chars.iter().map(|c| c.ch).collect()
    }
}

/// Una coincidencia de `search`.
#[derive(Debug, Clone, PartialEq)]
pub struct Match {
    /// Primer carácter y el siguiente al último, como índices de `chars`.
    pub start: usize,
    pub end: usize,
    /// Una caja por línea cubierta.
    pub rects: Vec<Rect>,
}

/// Extrae el texto de `page` con la posición de cada carácter.
pub fn page_text(doc: &Document, page: &PageInfo) -> Result<PageText, Error> {
    let (width, height) = page_size_pt(page);
    let side = 1000;
    let max_pt = width.max(height);
    let scale = if max_pt > 0.0 {
        max_pt / f64::from(side)
    } else {
        1.0
    };
    let to_page = View::new(page, side)
        .page_to_pixel
        .then(Matrix::scale(scale, scale));
    let mut walker = Walker::new(doc, to_page, (width, height));
    walker.run_page(page)?;
    Ok(PageText {
        chars: assemble(&walker.glyphs),
        width,
        height,
    })
}

fn bbox(points: &[Point]) -> Rect {
    let min = |f: fn(&Point) -> f64| points.iter().map(f).fold(f64::MAX, f64::min);
    let max = |f: fn(&Point) -> f64| points.iter().map(f).fold(f64::MIN, f64::max);
    Rect::new(min(|p| p.x), min(|p| p.y), max(|p| p.x), max(|p| p.y))
}

fn plus(a: Point, b: Point) -> Point {
    Point::new(a.x + b.x, a.y + b.y)
}

/// Caja del tramo `t0..t1` del avance del glifo.
fn slice_rect(g: &Placed, t0: f64, t1: f64) -> Rect {
    let at = |t: f64| {
        Point::new(
            g.origin.x + (g.end.x - g.origin.x) * t,
            g.origin.y + (g.end.y - g.origin.y) * t,
        )
    };
    let (a, b) = (at(t0), at(t1));
    let corners = [
        plus(a, g.bottom),
        plus(a, g.top),
        plus(b, g.bottom),
        plus(b, g.top),
    ];
    bbox(&corners)
}

#[derive(PartialEq)]
enum Gap {
    None,
    Space,
    Line,
}

/// Qué separa a `prev` de `next` según dónde cae el origen del segundo.
fn gap(prev: &Placed, next: &Placed) -> Gap {
    let (dx, dy) = (next.origin.x - prev.end.x, next.origin.y - prev.end.y);
    let along = dx * prev.dir.x + dy * prev.dir.y;
    let across = -dx * prev.dir.y + dy * prev.dir.x;
    let em = prev.em.max(1e-6);
    let same_direction = prev.dir.x * next.dir.x + prev.dir.y * next.dir.y > 0.9;
    if !same_direction || across.abs() > 0.6 * em || along < -em {
        Gap::Line
    } else if along > 0.2 * em {
        Gap::Space
    } else {
        Gap::None
    }
}

fn assemble(glyphs: &[Placed]) -> Vec<TextChar> {
    let mut out: Vec<TextChar> = Vec::with_capacity(glyphs.len() + glyphs.len() / 4);
    let mut previous: Option<&Placed> = None;
    for g in glyphs {
        if g.chars.is_empty() {
            continue;
        }
        if let Some(prev) = previous {
            let blank =
                out.last().is_some_and(|c| c.ch.is_whitespace()) || g.chars[0].is_whitespace();
            match gap(prev, g) {
                Gap::Line => out.push(TextChar {
                    ch: '\n',
                    rect: slice_rect(prev, 1.0, 1.0),
                    synthetic: true,
                }),
                Gap::Space if !blank => {
                    let corners = [
                        plus(prev.end, prev.bottom),
                        plus(prev.end, prev.top),
                        plus(g.origin, g.bottom),
                        plus(g.origin, g.top),
                    ];
                    out.push(TextChar {
                        ch: ' ',
                        rect: bbox(&corners),
                        synthetic: true,
                    });
                }
                _ => {}
            }
        }
        let n = g.chars.len() as f64;
        for (i, &ch) in g.chars.iter().enumerate() {
            let rect = slice_rect(g, i as f64 / n, (i + 1) as f64 / n);
            out.push(TextChar {
                ch,
                rect,
                synthetic: false,
            });
        }
        previous = Some(g);
    }
    out
}
