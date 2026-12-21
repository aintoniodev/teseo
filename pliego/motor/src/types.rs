//! Tipos geométricos y de imagen compartidos por los módulos.

pub type Rgb = [f64; 3];

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bounds {
    pub left: f64,
    pub top: f64,
    pub right: f64,
    pub bottom: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

/// Esquinas en el orden arriba-izquierda, arriba-derecha, abajo-derecha y
/// abajo-izquierda.
pub type Corners = [Point; 4];

#[derive(Clone, Copy, Debug)]
pub struct Line {
    pub m: f64,
    pub b: f64,
}

/// Imagen RGBA de 8 bits por canal, filas de arriba abajo. El motor original
/// trabaja con `ImageData`; se conserva el mismo reparto para que la
/// aritmética de índices sea idéntica.
#[derive(Clone, Debug)]
pub struct Img {
    pub w: usize,
    pub h: usize,
    pub data: Vec<u8>,
}

impl Img {
    pub fn new(w: usize, h: usize) -> Img {
        Img {
            w,
            h,
            data: vec![0; w * h * 4],
        }
    }

    pub fn from_rgb(w: usize, h: usize, rgb: &[u8]) -> Img {
        let mut data = Vec::with_capacity(w * h * 4);
        for px in rgb.as_chunks::<3>().0 {
            data.extend_from_slice(&[px[0], px[1], px[2], 255]);
        }
        Img { w, h, data }
    }

    pub fn to_rgb(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.w * self.h * 3);
        for px in self.data.as_chunks::<4>().0 {
            out.extend_from_slice(&px[..3]);
        }
        out
    }
}
