//! Mallas de triángulos libres (tipo 4) y de parches (tipos 6 y 7).
//!
//! Se leen del flujo binario y se dividen en triángulos de Gouraud. Los
//! triángulos se guardan como una malla reticular de dos columnas (ver
//! [`Strips`]), así que los dibujan los mismos rasterizadores que el tipo 5.
//! Si el flujo está cortado o una bandera no tiene sentido, se pinta lo leído
//! hasta ahí; si no queda nada entero, es un error.

use super::color::parse_function;
use super::tessellate::{self, COLORS, Patch, Strips, Vertex};
use super::{BitReader, ShadingKind, decode_value, field_int, optional, parse_decode};
use crate::color::{Indexed, Space};
use crate::document::Document;
use crate::error::Error;
use crate::function::Function;
use crate::geom::Point;
use crate::syntax::{Dict, Obj};
use std::sync::Arc;

/// Tope de triángulos de una malla de tipo 4.
const MAX_TRIANGLES: usize = 1 << 20;
/// Tope de parches de una malla de tipo 6 o 7.
const MAX_PATCHES: usize = 1 << 17;

/// Casilla `(i, j)` de la rejilla de control de cada punto, en el orden del flujo.
const STREAM_CELLS: [(usize, usize); 16] = [
    (0, 0),
    (0, 1),
    (0, 2),
    (0, 3),
    (1, 3),
    (2, 3),
    (3, 3),
    (3, 2),
    (3, 1),
    (3, 0),
    (2, 0),
    (1, 0),
    (1, 1),
    (1, 2),
    (2, 2),
    (2, 1),
];

/// Lector de los registros empaquetados de la malla.
struct Records<'a> {
    bits: BitReader<'a>,
    bits_flag: u32,
    bits_coordinate: u32,
    bits_component: u32,
    components: usize,
    /// Pares (mínimo, máximo) para x, y y cada componente.
    decode: Vec<(f64, f64)>,
    /// Paleta de una malla `Indexed`: los colores se interpolan en su base.
    palette: Option<Box<Indexed>>,
}

impl Records<'_> {
    fn flag(&mut self) -> Option<u64> {
        self.bits.read(self.bits_flag).ok()
    }

    fn point(&mut self) -> Option<Point> {
        let bits = self.bits_coordinate;
        let x = self.bits.read(bits).ok()?;
        let y = self.bits.read(bits).ok()?;
        let p = Point::new(
            decode_value(x, bits, self.decode[0]),
            decode_value(y, bits, self.decode[1]),
        );
        ((p.x as f32).is_finite() && (p.y as f32).is_finite()).then_some(p)
    }

    fn color(&mut self) -> Option<[f64; COLORS]> {
        let mut out = [0.0; COLORS];
        for (i, slot) in out.iter_mut().enumerate().take(self.components) {
            let raw = self.bits.read(self.bits_component).ok()?;
            *slot = decode_value(raw, self.bits_component, self.decode[2 + i]);
        }
        if let Some(palette) = &self.palette {
            out = palette_color(palette, out[0].round().max(0.0) as usize)?;
        }
        Some(out)
    }

    /// Cada vértice y cada parche ocupan un número entero de bytes.
    fn align(&mut self) {
        self.bits.bit_pos = self.bits.bit_pos.next_multiple_of(8);
    }

    /// Bandera y vértice de una malla de tipo 4.
    fn vertex(&mut self) -> Option<(u64, Vertex)> {
        let flag = self.flag()?;
        let point = self.point()?;
        let color = self.color()?;
        self.align();
        Some((flag, Vertex { point, color }))
    }

    /// Siguiente triángulo según la bandera (ISO 32000, 8.7.4.5.5).
    fn triangle(&mut self, previous: Option<[Vertex; 3]>) -> Option<[Vertex; 3]> {
        let (flag, v) = self.vertex()?;
        match (flag, previous) {
            (0, _) => Some([v, self.vertex()?.1, self.vertex()?.1]),
            (1, Some([_, b, c])) => Some([b, c, v]),
            (2, Some([a, _, c])) => Some([a, c, v]),
            _ => None,
        }
    }

    /// Siguiente parche; con bandera 1, 2 o 3 hereda un lado del anterior
    /// (ISO 32000, tablas 85 y 86).
    fn patch(&mut self, points: usize, previous: Option<&StreamPatch>) -> Option<StreamPatch> {
        let flag = self.flag()?;
        let mut out = StreamPatch::default();
        let (first_point, first_color) = match (flag, previous) {
            (0, _) => (0, 0),
            (1..=3, Some(prev)) => {
                let side = flag as usize;
                for k in 0..4 {
                    out.points[k] = prev.points[(3 * side + k) % 12];
                }
                out.colors[0] = prev.colors[side];
                out.colors[1] = prev.colors[(side + 1) % 4];
                (4, 2)
            }
            _ => return None,
        };
        for slot in &mut out.points[first_point..points] {
            *slot = self.point()?;
        }
        for slot in &mut out.colors[first_color..] {
            *slot = self.color()?;
        }
        self.align();
        Some(out)
    }
}

/// El color de una entrada de la paleta, en el espacio de [`vertex_space`].
fn palette_color(palette: &Indexed, index: usize) -> Option<[f64; COLORS]> {
    let mut out = [0.0; COLORS];
    let n = palette.base.components();
    if n <= COLORS {
        out[..n].copy_from_slice(&palette.base_values(index)[..n]);
    } else {
        let rgb = palette.lookup(index).ok()?.unwrap_or([1.0; 3]);
        out[..3].copy_from_slice(&rgb.map(f64::from));
    }
    Some(out)
}

/// Espacio en el que se interpolan los vértices y, si hace falta, su paleta:
/// un índice no se puede interpolar (ISO 32000, 8.7.4).
fn vertex_space(space: &Space, has_function: bool) -> (Space, Option<Box<Indexed>>) {
    match space {
        Space::Indexed(palette) if !has_function => {
            let base = if palette.base.components() <= COLORS {
                palette.base.clone()
            } else {
                Space::Rgb
            };
            (base, Some(palette.clone()))
        }
        _ => (space.clone(), None),
    }
}

/// Parche tal como viene en el flujo.
#[derive(Clone, Copy)]
struct StreamPatch {
    points: [Point; 16],
    colors: [[f64; COLORS]; 4],
}

impl Default for StreamPatch {
    fn default() -> Self {
        StreamPatch {
            points: [Point::new(0.0, 0.0); 16],
            colors: [[0.0; COLORS]; 4],
        }
    }
}

impl StreamPatch {
    /// Ordena los puntos en la rejilla 4×4; a un parche de Coons le calcula
    /// los cuatro interiores.
    fn to_patch(self, points: usize) -> Patch {
        let mut grid = [[Point::new(0.0, 0.0); 4]; 4];
        for (&(i, j), &p) in STREAM_CELLS.iter().zip(&self.points).take(points) {
            grid[i][j] = p;
        }
        if points == 12 {
            tessellate::fill_coons_interior(&mut grid);
        }
        let [c1, c2, c3, c4] = self.colors;
        Patch {
            grid,
            corners: [[c1, c2], [c4, c3]],
        }
    }
}

/// Lee una malla de tipo 4, 6 o 7 y la divide en triángulos.
pub(super) fn parse(
    doc: &Document,
    resolved: &Obj,
    dict: &Dict,
    shading_type: i64,
    space: &Space,
) -> Result<ShadingKind, Error> {
    let stream = resolved
        .as_stream()
        .ok_or_else(|| Error::Invalid("sombreado de malla sin flujo".into()))?;
    let function = match optional(doc, dict, b"Function")? {
        Some(obj) => Some(parse_function(doc, &obj, 1, space)?),
        None => None,
    };
    let data = doc.stream_data_vec(stream)?;
    let components = components_of(space, function.is_some())?;
    let mut records = open_records(doc, dict, &data, components)?;
    let (space, palette) = vertex_space(space, function.is_some());
    records.palette = palette;
    let strips = Strips::new(&space, function, &records.decode);
    let strips = if shading_type == 4 {
        read_triangles(records, strips)?
    } else {
        let points = if shading_type == 6 { 12 } else { 16 };
        read_patches(records, points, strips)?
    };
    strips.into_mesh()
}

/// Componentes de color de cada vértice: con función, solo su parámetro.
fn components_of(space: &Space, has_function: bool) -> Result<usize, Error> {
    let components = if has_function { 1 } else { space.components() };
    if components > COLORS {
        return Err(Error::Unsupported(
            "malla sin función con más de cuatro componentes".into(),
        ));
    }
    Ok(components)
}

fn bits(doc: &Document, dict: &Dict, what: &'static str, max: i64) -> Result<u32, Error> {
    let value = field_int(doc, dict, what.as_bytes(), what)?;
    if !(1..=max).contains(&value) {
        return Err(Error::Invalid(format!("{what} fuera de 1 a {max}")));
    }
    Ok(value as u32)
}

fn open_records<'a>(
    doc: &Document,
    dict: &Dict,
    data: &'a [u8],
    components: usize,
) -> Result<Records<'a>, Error> {
    Ok(Records {
        bits: BitReader::new(data),
        bits_flag: bits(doc, dict, "BitsPerFlag", 8)?,
        bits_coordinate: bits(doc, dict, "BitsPerCoordinate", 32)?,
        bits_component: bits(doc, dict, "BitsPerComponent", 16)?,
        components,
        decode: parse_decode(doc, dict, components)?,
        palette: None,
    })
}

/// Retícula de tipo 5 con función o en un espacio que hay que convertir: se
/// parte en triángulos, que se colorean en su espacio y se pasan a RGB.
pub(super) fn parse_lattice(
    doc: &Document,
    resolved: &Obj,
    dict: &Dict,
    space: &Space,
) -> Result<ShadingKind, Error> {
    let stream = resolved
        .as_stream()
        .ok_or_else(|| Error::Invalid("sombreado tipo 5 sin flujo".into()))?;
    let function = match optional(doc, dict, b"Function")? {
        Some(obj) => Some(parse_function(doc, &obj, 1, space)?),
        None => None,
    };
    let columns = field_int(doc, dict, b"VerticesPerRow", "VerticesPerRow")?;
    let columns = usize::try_from(columns)
        .ok()
        .filter(|&c| c >= 2)
        .ok_or_else(|| Error::Invalid("VerticesPerRow no válido".into()))?;
    let data = doc.stream_data_vec(stream)?;
    let components = components_of(space, function.is_some())?;
    let mut records = Records {
        bits: BitReader::new(&data),
        bits_flag: 0,
        bits_coordinate: bits(doc, dict, "BitsPerCoordinate", 32)?,
        bits_component: bits(doc, dict, "BitsPerComponent", 16)?,
        components,
        decode: parse_decode(doc, dict, components)?,
        palette: None,
    };
    let (space, palette) = vertex_space(space, function.is_some());
    records.palette = palette;
    let mut strips = Strips::new(&space, function, &records.decode);
    let triangles = lattice_triangles(&mut records, columns)?;
    strips.triangles(&triangles)?;
    strips.into_mesh()
}

/// Dos triángulos por casilla (ISO 32000, 8.7.4.5.6).
fn lattice_triangles(records: &mut Records<'_>, columns: usize) -> Result<Vec<[Vertex; 3]>, Error> {
    let mut read = || {
        let point = records.point()?;
        let color = records.color()?;
        records.align();
        Some(Vertex { point, color })
    };
    let mut previous: Vec<Vertex> = Vec::new();
    let mut triangles = Vec::new();
    loop {
        let mut row = Vec::new();
        while row.len() < columns {
            match read() {
                Some(vertex) if row.len() < 2 * MAX_TRIANGLES => row.push(vertex),
                _ => return Ok(triangles),
            }
        }
        for (above, below) in previous.windows(2).zip(row.windows(2)) {
            if triangles.len() >= MAX_TRIANGLES {
                return Err(Error::Unsupported("malla con demasiados triángulos".into()));
            }
            triangles.push([above[0], above[1], below[0]]);
            triangles.push([above[1], below[1], below[0]]);
        }
        previous = row;
    }
}

fn read_triangles(
    mut records: Records<'_>,
    mut strips: Strips<Arc<Function>>,
) -> Result<Strips<Arc<Function>>, Error> {
    let mut triangles = Vec::new();
    let mut previous = None;
    while let Some(triangle) = records.triangle(previous) {
        if triangles.len() == MAX_TRIANGLES {
            return Err(Error::Unsupported("malla con demasiados triángulos".into()));
        }
        triangles.push(triangle);
        previous = Some(triangle);
    }
    strips.triangles(&triangles)?;
    Ok(strips)
}

fn read_patches(
    mut records: Records<'_>,
    points: usize,
    mut strips: Strips<Arc<Function>>,
) -> Result<Strips<Arc<Function>>, Error> {
    let mut patches = Vec::new();
    let mut previous = None;
    while let Some(patch) = records.patch(points, previous.as_ref()) {
        if patches.len() == MAX_PATCHES {
            return Err(Error::Unsupported("malla con demasiados parches".into()));
        }
        patches.push(patch.to_patch(points));
        previous = Some(patch);
    }
    strips.patches(&patches)?;
    Ok(strips)
}
