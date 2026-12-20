//! Lápiz común de los charstrings Type 1 y Type 2: punto actual, contornos y
//! paso del espacio de glifo al de texto.

use super::bytes::{MAX_GLYPH_POINTS, invalid};
use crate::error::Error;
use crate::geom::{Matrix, Point};
use crate::scene::{PathBuilder, PathData};

pub struct Pen {
    matrix: Matrix,
    pub x: f64,
    pub y: f64,
    builder: PathBuilder,
    open: bool,
}

impl Pen {
    pub fn new(matrix: Matrix) -> Self {
        Self {
            matrix,
            x: 0.0,
            y: 0.0,
            builder: PathBuilder::new(),
            open: false,
        }
    }

    fn mapped(&self, x: f64, y: f64) -> Point {
        self.matrix.apply(Point::new(x, y))
    }

    /// Mueve el punto actual. El contorno abierto se cierra.
    pub fn move_to(&mut self, x: f64, y: f64) {
        self.close();
        (self.x, self.y) = (x, y);
    }

    pub fn move_by(&mut self, dx: f64, dy: f64) {
        self.move_to(self.x + dx, self.y + dy);
    }

    pub fn close(&mut self) {
        if self.open {
            self.builder.close();
            self.open = false;
        }
    }

    /// Abre un contorno en el punto actual si no hay ninguno.
    pub fn begin(&mut self) -> Result<(), Error> {
        if self.builder.points.len() >= MAX_GLYPH_POINTS {
            return Err(invalid("demasiados puntos en el glifo"));
        }
        if !self.open {
            let from = self.mapped(self.x, self.y);
            self.builder.move_to(from);
            self.open = true;
        }
        Ok(())
    }

    pub fn line_by(&mut self, dx: f64, dy: f64) -> Result<(), Error> {
        self.begin()?;
        (self.x, self.y) = (self.x + dx, self.y + dy);
        let to = self.mapped(self.x, self.y);
        self.builder.line_to(to);
        Ok(())
    }

    /// Cúbica dada por tres desplazamientos sucesivos.
    pub fn curve_by(&mut self, d: [f64; 6]) -> Result<(), Error> {
        let (x1, y1) = (self.x + d[0], self.y + d[1]);
        let (x2, y2) = (x1 + d[2], y1 + d[3]);
        self.curve_to([x1, y1, x2, y2, x2 + d[4], y2 + d[5]])
    }

    /// Cúbica dada por sus controles y su final en coordenadas de glifo.
    pub fn curve_to(&mut self, p: [f64; 6]) -> Result<(), Error> {
        self.begin()?;
        let c1 = self.mapped(p[0], p[1]);
        let c2 = self.mapped(p[2], p[3]);
        let to = self.mapped(p[4], p[5]);
        self.builder.cubic_to(c1, c2, to);
        (self.x, self.y) = (p[4], p[5]);
        Ok(())
    }

    /// Añade otro glifo ya dibujado en el mismo espacio de texto (para `seac`).
    pub fn append(&mut self, path: &PathData) {
        self.close();
        self.builder.verbs.extend_from_slice(&path.verbs);
        self.builder.points.extend_from_slice(&path.points);
    }

    pub fn finish(mut self) -> PathData {
        self.close();
        self.builder.finish()
    }
}
