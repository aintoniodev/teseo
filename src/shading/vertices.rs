//! Almacén de los vértices de una malla de tipo 5.
//!
//! El caso habitual (16 bits por coordenada, 8 por componente, RGB) guarda el
//! flujo inflado tal cual, 7 bytes por vértice, y convierte con tablas al
//! leer: ocupa menos que los vértices convertidos y no hace falta recorrerlo
//! al montar la escena. Las tablas dan exactamente los mismos valores que la
//! conversión directa, así que `get` devuelve el mismo vértice en los dos
//! almacenes.

use super::compact::CompactVertices;
use super::{MeshVertex, byte_color, decode_value};
use crate::geom::Rect;
use std::sync::Arc;

/// Bytes de un vértice empaquetado: x e y en 16 bits big-endian y RGB.
pub const PACKED_VERTEX_BYTES: usize = 7;

/// Vértices de una malla, convertidos o empaquetados.
#[derive(Debug, Clone)]
pub enum MeshVertices {
    /// Vértices ya convertidos.
    Decoded(Vec<MeshVertex>),
    /// Flujo de 16 + 16 + 8·3 bits con sus tablas de conversión.
    Packed(PackedVertices),
    /// Flujo empaquetado con compresión delta por bloques sin pérdida.
    Compact(CompactVertices),
}

impl Default for MeshVertices {
    fn default() -> Self {
        Self::Decoded(Vec::new())
    }
}

impl From<Vec<MeshVertex>> for MeshVertices {
    fn from(vertices: Vec<MeshVertex>) -> Self {
        Self::Decoded(vertices)
    }
}

impl MeshVertices {
    pub fn len(&self) -> usize {
        match self {
            Self::Decoded(v) => v.len(),
            Self::Packed(p) => p.len(),
            Self::Compact(c) => c.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Vértice `index`. Entra en pánico fuera de rango, como un índice.
    #[inline]
    pub fn get(&self, index: usize) -> MeshVertex {
        match self {
            Self::Decoded(v) => v[index],
            Self::Packed(p) => p.get(index),
            Self::Compact(c) => c.get(index),
        }
    }

    /// Todos los vértices en orden.
    pub fn iter(&self) -> impl Iterator<Item = MeshVertex> + '_ {
        (0..self.len()).map(move |i| self.get(i))
    }

    /// Copia convertida de todos los vértices.
    pub fn to_vec(&self) -> Vec<MeshVertex> {
        self.iter().collect()
    }

    /// Caja de las posiciones, o `None` si no hay vértices.
    pub fn bounds(&self) -> Option<Rect> {
        let [x0, y0, x1, y1] = match self {
            Self::Decoded(v) => bounds_of(v.iter().map(|v| (v.x, v.y)))?,
            Self::Packed(p) => p.bounds()?,
            Self::Compact(c) => c.bounds()?,
        };
        Some(Rect::new(
            f64::from(x0),
            f64::from(y0),
            f64::from(x1),
            f64::from(y1),
        ))
    }
}

fn bounds_of(points: impl Iterator<Item = (f32, f32)>) -> Option<[f32; 4]> {
    let mut out: Option<[f32; 4]> = None;
    for (x, y) in points {
        let b = out.get_or_insert([x, y, x, y]);
        b[0] = b[0].min(x);
        b[1] = b[1].min(y);
        b[2] = b[2].max(x);
        b[3] = b[3].max(y);
    }
    out
}

/// Tabla de una coordenada: un valor por cada valor crudo de 16 bits, así que
/// indexar con un `u16` no necesita comprobar el rango.
pub type CoordTable = Box<[f32; 65536]>;

/// Tabla con un valor por cada `u16`, calculada con `f`.
pub fn coord_table(f: impl Fn(u16) -> f32) -> CoordTable {
    let values: Vec<f32> = (0..=u16::MAX).map(f).collect();
    values
        .into_boxed_slice()
        .try_into()
        .expect("tabla de 65536 valores")
}

/// Tablas de conversión de los valores crudos de una malla empaquetada.
#[derive(Debug)]
pub struct VertexTables {
    pub x: CoordTable,
    pub y: CoordTable,
    pub r: [u8; 256],
    pub g: [u8; 256],
    pub b: [u8; 256],
}

impl VertexTables {
    /// Tablas para `Decode` de cinco pares (x, y, r, g, b).
    pub(crate) fn new(dec: &[(f64, f64)]) -> Self {
        let coord = |range| coord_table(|raw| decode_value(u64::from(raw), 16, range) as f32);
        let comp =
            |range| std::array::from_fn(|raw| byte_color(decode_value(raw as u64, 8, range)));
        Self {
            x: coord(dec[0]),
            y: coord(dec[1]),
            r: comp(dec[2]),
            g: comp(dec[3]),
            b: comp(dec[4]),
        }
    }

    #[inline(always)]
    pub fn vertex(&self, raw: &[u8; PACKED_VERTEX_BYTES]) -> MeshVertex {
        let (xr, yr) = raw_xy(raw);
        MeshVertex {
            x: self.x[usize::from(xr)],
            y: self.y[usize::from(yr)],
            color: [
                self.r[raw[4] as usize],
                self.g[raw[5] as usize],
                self.b[raw[6] as usize],
            ],
        }
    }
}

/// Valores crudos de x e y de un vértice empaquetado.
#[inline(always)]
pub fn raw_xy(raw: &[u8; PACKED_VERTEX_BYTES]) -> (u16, u16) {
    (
        u16::from_be_bytes([raw[0], raw[1]]),
        u16::from_be_bytes([raw[2], raw[3]]),
    )
}

/// Vértices empaquetados: los bytes del flujo, recortados a vértices enteros.
#[derive(Debug, Clone)]
pub struct PackedVertices {
    bytes: Arc<Vec<u8>>,
    tables: Arc<VertexTables>,
}

impl PackedVertices {
    /// Envuelve `bytes`, que debe tener un múltiplo de 7 bytes.
    pub(crate) fn new(bytes: Vec<u8>, tables: VertexTables) -> Self {
        assert!(
            bytes.len().is_multiple_of(PACKED_VERTEX_BYTES),
            "malla empaquetada con vértices partidos"
        );
        Self {
            bytes: Arc::new(bytes),
            tables: Arc::new(tables),
        }
    }

    pub fn len(&self) -> usize {
        self.bytes.len() / PACKED_VERTEX_BYTES
    }

    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// Vértices crudos, uno por elemento.
    #[inline]
    pub fn raw(&self) -> &[[u8; PACKED_VERTEX_BYTES]] {
        self.bytes.as_chunks::<PACKED_VERTEX_BYTES>().0
    }

    pub fn tables(&self) -> &VertexTables {
        &self.tables
    }

    #[inline]
    pub fn get(&self, index: usize) -> MeshVertex {
        self.tables.vertex(&self.raw()[index])
    }

    pub(super) fn bounds(&self) -> Option<[f32; 4]> {
        let mut used_x = vec![false; 65536];
        let mut used_y = vec![false; 65536];
        for raw in self.raw() {
            let (xr, yr) = raw_xy(raw);
            used_x[usize::from(xr)] = true;
            used_y[usize::from(yr)] = true;
        }
        let range = |used: &[bool], table: &[f32]| {
            used.iter().zip(table).filter(|(u, _)| **u).fold(
                None,
                |acc: Option<(f32, f32)>, (_, &v)| match acc {
                    None => Some((v, v)),
                    Some((lo, hi)) => Some((lo.min(v), hi.max(v))),
                },
            )
        };
        let (x0, x1) = range(&used_x, &self.tables.x[..])?;
        let (y0, y1) = range(&used_y, &self.tables.y[..])?;
        Some([x0, y0, x1, y1])
    }
}

/// Fuente de vértices por índice: un slice de vértices convertidos o un
/// almacén [`MeshVertices`].
pub trait VertexSource: Sync {
    fn vertex_count(&self) -> usize;
    fn vertex(&self, index: usize) -> MeshVertex;
}

impl VertexSource for [MeshVertex] {
    fn vertex_count(&self) -> usize {
        self.len()
    }

    #[inline]
    fn vertex(&self, index: usize) -> MeshVertex {
        self[index]
    }
}

impl VertexSource for Vec<MeshVertex> {
    fn vertex_count(&self) -> usize {
        self.len()
    }

    #[inline]
    fn vertex(&self, index: usize) -> MeshVertex {
        self[index]
    }
}

impl VertexSource for MeshVertices {
    fn vertex_count(&self) -> usize {
        self.len()
    }

    #[inline]
    fn vertex(&self, index: usize) -> MeshVertex {
        self.get(index)
    }
}

impl<const N: usize> VertexSource for [MeshVertex; N] {
    fn vertex_count(&self) -> usize {
        N
    }

    #[inline]
    fn vertex(&self, index: usize) -> MeshVertex {
        self[index]
    }
}
