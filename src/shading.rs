//! Sombreados PDF de tipos 1, 3 y 5 ya leídos.
//!
//! Solo firmas. La implementación llegará en otra tarea.

use crate::document::Document;
use crate::error::Error;
use crate::function::Function;
use crate::geom::{Matrix, Rect};
use crate::syntax::Obj;
use std::sync::Arc;

/// Vértice de una malla de sombreado: posición y color RGB.
///
/// Cada vértice ocupa 12 bytes con el relleno de alineación de `f32`; una malla
/// de nueve millones de vértices ocupa unos 108 MB.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MeshVertex {
    pub x: f32,
    pub y: f32,
    pub color: [u8; 3],
}

/// Forma de un sombreado.
#[derive(Debug, Clone)]
pub enum ShadingKind {
    /// Sombreado tipo 1: función sobre el dominio.
    FunctionBased {
        domain: [f64; 4],
        matrix: Matrix,
        function: Arc<Function>,
    },
    /// Sombreado tipo 3: radial, con coordenadas de los dos círculos.
    Radial {
        coords: [f64; 6],
        domain: [f64; 2],
        function: Arc<Function>,
        extend: [bool; 2],
    },
    /// Sombreado tipo 5: malla de vértices en rejilla, por filas.
    LatticeMesh {
        columns: u32,
        rows: u32,
        vertices: Vec<MeshVertex>,
    },
}

/// Sombreado ya analizado.
#[derive(Debug, Clone)]
pub struct Shading {
    pub kind: ShadingKind,
    pub background: Option<[f32; 3]>,
    pub bbox: Option<Rect>,
}

impl Shading {
    /// Analiza un diccionario de sombreado.
    pub fn parse(_doc: &Document, _obj: &Obj) -> Result<Shading, Error> {
        Err(Error::Unsupported("shading sin implementar".into()))
    }
}
