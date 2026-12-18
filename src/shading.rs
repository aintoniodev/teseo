//! Sombreados PDF de tipos 1, 3 y 5 ya leídos.
//!
//! El tipo 5 se decodifica de un flujo binario. Cada vértice debe ocupar un número
//! entero de bytes (por ejemplo 12 + 12 + 8·3); si los bits por vértice no son
//! múltiplo de 8 se devuelve `Error::Unsupported`. Hay un camino rápido para 16 bits
//! por coordenada, 8 por componente y RGB; el general da exactamente el mismo resultado.
//! El tipo 1 usa `Domain` `[0 1 0 1]` cuando falta.
//!
//! `Shading::color_at` recibe, en el tipo 1, coordenadas del DOMINIO: no aplica
//! `Matrix` (el dibujante lleva la serie con la inversa de `Matrix` antes de
//! llamarla). En el tipo 3 recibe coordenadas del espacio del sombreado y el
//! parámetro de los círculos es `s` en [0,1]; la función se evalúa en
//! `t = t0 + s (t1 - t0)` y se aplica `Extend` fuera de ese intervalo. Gana la
//! mayor `s` válida con radio no negativo; si no hay ninguna raíz válida,
//! devuelve `None` (el llamador usará el fondo).

use crate::document::Document;
use crate::error::Error;
use crate::function::{BatchFunction, Function};
use crate::geom::{Matrix, Point, Rect};
use crate::syntax::{Dict, Obj};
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
    pub fn parse(doc: &Document, obj: &Obj) -> Result<Shading, Error> {
        let resolved = doc.deref(obj)?;
        let dict = resolved
            .as_dict()
            .ok_or_else(|| Error::Invalid("sombreado sin diccionario".into()))?;
        let type_obj = required(doc, dict, b"ShadingType", "ShadingType")?;
        let shading_type = type_obj
            .as_i64()
            .ok_or_else(|| Error::Invalid("ShadingType no es entero".into()))?;
        if !matches!(shading_type, 1 | 3 | 5) {
            return Err(Error::Unsupported(format!("ShadingType {shading_type}")));
        }
        let cs = parse_color_space(doc, dict)?;
        let background = parse_background(doc, dict, cs)?;
        let bbox = parse_bbox(doc, dict)?;
        let kind = match shading_type {
            1 => {
                let domain = parse_domain4(doc, dict)?;
                let matrix = parse_matrix(doc, dict)?;
                let f_obj = required(doc, dict, b"Function", "Function")?;
                let function = parse_shading_function(doc, &f_obj, 2, cs)?;
                ShadingKind::FunctionBased {
                    domain,
                    matrix,
                    function,
                }
            }
            3 => {
                let domain = parse_domain2(doc, dict)?;
                let coords = parse_coords(doc, dict)?;
                let f_obj = required(doc, dict, b"Function", "Function")?;
                let function = parse_shading_function(doc, &f_obj, 1, cs)?;
                let extend = parse_extend(doc, dict)?;
                ShadingKind::Radial {
                    coords,
                    domain,
                    function,
                    extend,
                }
            }
            5 => {
                if dict.get(b"Function").is_some() {
                    return Err(Error::Unsupported("ShadingType 5 con /Function".into()));
                }
                let stream = resolved
                    .as_stream()
                    .ok_or_else(|| Error::Invalid("sombreado tipo 5 sin flujo".into()))?;
                let bits_coord = field_int(doc, dict, b"BitsPerCoordinate", "BitsPerCoordinate")?;
                if !(1..=32).contains(&bits_coord) {
                    return Err(Error::Invalid("BitsPerCoordinate fuera de 1 a 32".into()));
                }
                let bits_comp = field_int(doc, dict, b"BitsPerComponent", "BitsPerComponent")?;
                if !(1..=16).contains(&bits_comp) {
                    return Err(Error::Invalid("BitsPerComponent fuera de 1 a 16".into()));
                }
                let vpr = field_int(doc, dict, b"VerticesPerRow", "VerticesPerRow")?;
                if vpr <= 0 || vpr > u32::MAX as i64 {
                    return Err(Error::Invalid("VerticesPerRow no válido".into()));
                }
                let decode = parse_decode(doc, dict, cs.components())?;
                let params = MeshParams {
                    bits_per_coordinate: bits_coord as u32,
                    bits_per_component: bits_comp as u32,
                    components: cs.components(),
                    decode,
                    vertices_per_row: vpr as u32,
                };
                let mesh = match decode_flate_stream(doc, stream, &params)? {
                    Some(mesh) => mesh,
                    None => {
                        let data = doc.stream_data_vec(stream)?;
                        LatticeMesh::decode(&data, &params)?
                    }
                };
                ShadingKind::LatticeMesh {
                    columns: mesh.columns,
                    rows: mesh.rows,
                    vertices: mesh.vertices,
                }
            }
            _ => unreachable!(),
        };
        Ok(Shading {
            kind,
            background,
            bbox,
        })
    }

    /// Color en un punto para los tipos 1 y 3, o `None` si no se pinta.
    ///
    /// En el tipo 1 el punto está en coordenadas del dominio y se evalúa contra
    /// `Domain`; `Matrix` no se aplica aquí. En el tipo 3 el punto está en
    /// coordenadas del espacio del sombreado. Fuera del dominio o de la
    /// extensión devuelve `None`.
    pub fn color_at(&self, p: Point) -> Option<[f32; 3]> {
        match &self.kind {
            ShadingKind::FunctionBased {
                domain, function, ..
            } => {
                if p.x < domain[0] || p.x > domain[1] || p.y < domain[2] || p.y > domain[3] {
                    return None;
                }
                let mut tmp = [0.0f64; 3];
                function.eval(&[p.x, p.y], &mut tmp).ok()?;
                Some([tmp[0] as f32, tmp[1] as f32, tmp[2] as f32])
            }
            ShadingKind::Radial {
                coords,
                domain,
                function,
                extend,
            } => {
                let t = radial_parameter(p, *coords, *domain, *extend)?;
                let mut tmp = [0.0f64; 3];
                function.eval(&[t], &mut tmp).ok()?;
                Some([tmp[0] as f32, tmp[1] as f32, tmp[2] as f32])
            }
            ShadingKind::LatticeMesh { .. } => None,
        }
    }

    /// Lo mismo que `color_at` en cada punto.
    pub fn colors_at(&self, batch: &BatchFunction, points: &[Point], out: &mut [Option<[f32; 3]>]) {
        assert_eq!(
            points.len(),
            out.len(),
            "colors_at necesita un resultado por punto"
        );
        match &self.kind {
            ShadingKind::FunctionBased { domain, .. } => {
                let all_inside = points.iter().all(|p| {
                    p.x >= domain[0] && p.x <= domain[1] && p.y >= domain[2] && p.y <= domain[3]
                });
                if all_inside {
                    let mut coords = Vec::with_capacity(points.len() * 2);
                    for p in points {
                        coords.push(p.x);
                        coords.push(p.y);
                    }
                    batch.eval_flat(&coords, out);
                    return;
                }
                let mut coords = Vec::with_capacity(points.len() * 2);
                let mut indices = Vec::with_capacity(points.len());
                for (i, p) in points.iter().enumerate() {
                    out[i] = None;
                    if p.x < domain[0] || p.x > domain[1] || p.y < domain[2] || p.y > domain[3] {
                        continue;
                    }
                    indices.push(i);
                    coords.push(p.x);
                    coords.push(p.y);
                }
                if indices.is_empty() {
                    return;
                }
                let mut tmp = vec![None; indices.len()];
                batch.eval_flat(&coords, &mut tmp);
                for (k, &i) in indices.iter().enumerate() {
                    out[i] = tmp[k];
                }
            }
            ShadingKind::Radial {
                coords,
                domain,
                extend,
                ..
            } => {
                let mut values = Vec::with_capacity(points.len());
                let mut indices = Vec::with_capacity(points.len());
                for (i, p) in points.iter().enumerate() {
                    out[i] = None;
                    if let Some(t) = radial_parameter(*p, *coords, *domain, *extend) {
                        indices.push(i);
                        values.push(t);
                    }
                }
                if indices.is_empty() {
                    return;
                }
                let mut tmp = vec![None; indices.len()];
                batch.eval_flat(&values, &mut tmp);
                for (k, &i) in indices.iter().enumerate() {
                    out[i] = tmp[k];
                }
            }
            ShadingKind::LatticeMesh { .. } => {
                for slot in out.iter_mut() {
                    *slot = None;
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Tipo 5: malla de vértices
// ---------------------------------------------------------------------------

/// Parámetros de decodificación de una malla de tipo 5.
#[derive(Debug, Clone)]
pub(crate) struct MeshParams {
    pub bits_per_coordinate: u32,
    pub bits_per_component: u32,
    pub components: usize,
    /// Pares (mínimo, máximo) para x, y y cada componente de color.
    pub decode: Vec<(f64, f64)>,
    pub vertices_per_row: u32,
}

/// Malla de tipo 5 decodificada.
#[derive(Debug, Clone)]
pub(crate) struct LatticeMesh {
    pub columns: u32,
    pub rows: u32,
    pub vertices: Vec<MeshVertex>,
}

impl LatticeMesh {
    pub(crate) fn decode(bytes: &[u8], params: &MeshParams) -> Result<Self, Error> {
        let fast = params.bits_per_coordinate == 16
            && params.bits_per_component == 8
            && params.components == 3;
        decode_mesh(bytes, params, !fast)
    }
}

fn decode_mesh(bytes: &[u8], params: &MeshParams, general: bool) -> Result<LatticeMesh, Error> {
    if !(1..=32).contains(&params.bits_per_coordinate) {
        return Err(Error::Invalid("BitsPerCoordinate fuera de 1 a 32".into()));
    }
    if !(1..=16).contains(&params.bits_per_component) {
        return Err(Error::Invalid("BitsPerComponent fuera de 1 a 16".into()));
    }
    if params.components != 1 && params.components != 3 {
        return Err(Error::Invalid("componentes de color no válidos".into()));
    }
    if params.decode.len() != 2 + params.components {
        return Err(Error::Invalid("Decode de malla no válido".into()));
    }
    for &(lo, hi) in &params.decode {
        if !lo.is_finite() || !hi.is_finite() {
            return Err(Error::Invalid("Decode no finito".into()));
        }
    }
    let vpr = params.vertices_per_row;
    if vpr < 2 {
        return Err(Error::Invalid("VerticesPerRow debe ser al menos 2".into()));
    }
    let vertex_bits = params.bits_per_coordinate as usize * 2
        + params.bits_per_component as usize * params.components;
    if !vertex_bits.is_multiple_of(8) {
        return Err(Error::Unsupported(format!(
            "malla tipo 5 con {vertex_bits} bits por vértice; solo se admiten múltiplos de 8"
        )));
    }
    let total_bits = bytes
        .len()
        .checked_mul(8)
        .ok_or_else(|| Error::Invalid("flujo de malla demasiado grande".into()))?;
    let total = total_bits / vertex_bits;
    if total == 0 {
        return Err(Error::Invalid("malla tipo 5 vacía".into()));
    }
    let vpr_usize = vpr as usize;
    if !total.is_multiple_of(vpr_usize) {
        return Err(Error::Invalid("filas incompletas en malla tipo 5".into()));
    }
    let rows = total / vpr_usize;
    if rows > u32::MAX as usize {
        return Err(Error::Invalid("demasiadas filas en malla tipo 5".into()));
    }
    let mut vertices = vec![MeshVertex::zero(); total];
    let bpc = params.bits_per_coordinate;
    let bpc_comp = params.bits_per_component;
    let dec = &params.decode;
    if !general && bpc == 16 && bpc_comp == 8 && params.components == 3 {
        decode_fast_parallel(&mut vertices, bytes, rows, vpr as usize, dec)?;
    } else {
        let mut reader = BitReader::new(bytes);
        for vertex in vertices.iter_mut() {
            let xr = reader.read(bpc)?;
            let yr = reader.read(bpc)?;
            let x = decode_value(xr, bpc, dec[0]) as f32;
            let y = decode_value(yr, bpc, dec[1]) as f32;
            let color = if params.components == 1 {
                let g = reader.read(bpc_comp)?;
                let g = byte_color(decode_value(g, bpc_comp, dec[2]));
                [g, g, g]
            } else {
                let r = reader.read(bpc_comp)?;
                let g = reader.read(bpc_comp)?;
                let b = reader.read(bpc_comp)?;
                [
                    byte_color(decode_value(r, bpc_comp, dec[2])),
                    byte_color(decode_value(g, bpc_comp, dec[3])),
                    byte_color(decode_value(b, bpc_comp, dec[4])),
                ]
            };
            *vertex = MeshVertex { x, y, color };
        }
    }
    Ok(LatticeMesh {
        columns: vpr,
        rows: rows as u32,
        vertices,
    })
}

/// Comprueba que el flujo lleva solo el filtro Flate y sin predictor.
fn plain_flate(doc: &Document, dict: &Dict) -> bool {
    let Some(raw) = dict.get(b"Filter") else {
        return false;
    };
    let Ok(obj) = doc.deref(raw) else {
        return false;
    };
    let is_flate = match &obj {
        Obj::Name(name) => name.as_ref() == b"FlateDecode",
        Obj::Array(items) if items.len() == 1 => match doc.deref(&items[0]) {
            Ok(Obj::Name(name)) => name.as_ref() == b"FlateDecode",
            _ => false,
        },
        _ => false,
    };
    if !is_flate {
        return false;
    }
    match dict.get(b"DecodeParms") {
        None => true,
        Some(raw) => matches!(doc.deref(raw), Ok(Obj::Null)),
    }
}

struct FastTables {
    x: Vec<f32>,
    y: Vec<f32>,
    r: Vec<u8>,
    g: Vec<u8>,
    b: Vec<u8>,
}

impl FastTables {
    fn new(dec: &[(f64, f64)]) -> Self {
        let x = (0..65536u64)
            .map(|raw| decode_value(raw, 16, dec[0]) as f32)
            .collect();
        let y = (0..65536u64)
            .map(|raw| decode_value(raw, 16, dec[1]) as f32)
            .collect();
        let r = (0..256u64)
            .map(|raw| byte_color(decode_value(raw, 8, dec[2])))
            .collect();
        let g = (0..256u64)
            .map(|raw| byte_color(decode_value(raw, 8, dec[3])))
            .collect();
        let b = (0..256u64)
            .map(|raw| byte_color(decode_value(raw, 8, dec[4])))
            .collect();
        Self { x, y, r, g, b }
    }
}

#[inline(always)]
fn decode_table_vertex(bytes: &[u8], tables: &FastTables) -> MeshVertex {
    let xr = ((bytes[0] as usize) << 8) | bytes[1] as usize;
    let yr = ((bytes[2] as usize) << 8) | bytes[3] as usize;
    MeshVertex {
        x: tables.x[xr],
        y: tables.y[yr],
        color: [
            tables.r[bytes[4] as usize],
            tables.g[bytes[5] as usize],
            tables.b[bytes[6] as usize],
        ],
    }
}

fn decode_fast_chunk(out: &mut [MeshVertex], bytes: &[u8], tables: &FastTables) {
    for (vertex, chunk) in out.iter_mut().zip(bytes.as_chunks::<7>().0) {
        *vertex = decode_table_vertex(chunk, tables);
    }
}

/// Decodifica una malla del camino rápido con Flate en paralelo y conversión
/// en paralelo. Devuelve `None` si no es aplicable y hay que seguir el camino
/// general.
fn decode_flate_stream(
    doc: &Document,
    stream: &crate::syntax::Stream,
    params: &MeshParams,
) -> Result<Option<LatticeMesh>, Error> {
    let fast = params.bits_per_coordinate == 16
        && params.bits_per_component == 8
        && params.components == 3;
    if !fast
        || params.vertices_per_row < 2
        || params.decode.len() != 5
        || params
            .decode
            .iter()
            .any(|(lo, hi)| !lo.is_finite() || !hi.is_finite())
        || !plain_flate(doc, &stream.dict)
    {
        return Ok(None);
    }
    let raw = doc.raw_stream(stream)?;
    let estimate = raw.len().saturating_mul(13) / 10;
    let vpr = params.vertices_per_row as usize;
    let cap_vertices = estimate / 7 + 1;
    let sink = DecodeSink {
        out: crate::sys::ScatterVec::with_capacity(cap_vertices),
        tables: FastTables::new(&params.decode),
        overflow: std::sync::atomic::AtomicBool::new(false),
        pending: std::sync::Mutex::new(std::collections::HashMap::new()),
    };
    let total = crate::flate::inflate_chunks(raw, |pos, bytes| {
        sink.feed(pos, bytes);
    })?;
    let source = doc.source();
    let _ = source.advise(crate::sys::Advice::DontNeed, 0..source.len());
    if sink.overflow.load(std::sync::atomic::Ordering::Relaxed) {
        return decode_flate_slow(raw, params);
    }
    let total = total as usize;
    if total == 0 {
        return Err(Error::Invalid("malla tipo 5 vacía".into()));
    }
    let total_vertices = total / 7;
    if !total_vertices.is_multiple_of(vpr) {
        return Err(Error::Invalid("filas incompletas en malla tipo 5".into()));
    }
    let rows = total_vertices / vpr;
    if rows > u32::MAX as usize {
        return Err(Error::Invalid("demasiadas filas en malla tipo 5".into()));
    }
    if total_vertices > sink.out.capacity() {
        return decode_flate_slow(raw, params);
    }
    let integrated = sink.out.finish(total_vertices);
    Ok(Some(LatticeMesh {
        columns: params.vertices_per_row,
        rows: rows as u32,
        vertices: integrated,
    }))
}

/// Camino de reserva cuando la estimación de salida se queda corta.
fn decode_flate_slow(raw: &[u8], params: &MeshParams) -> Result<Option<LatticeMesh>, Error> {
    let estimate = raw.len().saturating_mul(13) / 10;
    let bytes = crate::flate::inflate_parallel(raw, Some(estimate))?;
    let total = bytes.len();
    if total == 0 {
        return Err(Error::Invalid("malla tipo 5 vacía".into()));
    }
    let vpr = params.vertices_per_row as usize;
    let total_vertices = total / 7;
    if !total_vertices.is_multiple_of(vpr) {
        return Err(Error::Invalid("filas incompletas en malla tipo 5".into()));
    }
    let rows = total_vertices / vpr;
    if rows > u32::MAX as usize {
        return Err(Error::Invalid("demasiadas filas en malla tipo 5".into()));
    }
    let mut vertices = vec![MeshVertex::zero(); total_vertices];
    decode_fast_parallel(&mut vertices, &bytes, rows, vpr, &params.decode)?;
    Ok(Some(LatticeMesh {
        columns: params.vertices_per_row,
        rows: rows as u32,
        vertices,
    }))
}

/// Convierte cada trozo del inflado y lo escribe en su posición final del
/// vector de vértices; los vértices partidos entre dos trozos esperan en
/// `pending` hasta completar los siete bytes.
struct DecodeSink {
    out: crate::sys::ScatterVec<MeshVertex>,
    tables: FastTables,
    overflow: std::sync::atomic::AtomicBool,
    pending: std::sync::Mutex<std::collections::HashMap<usize, ([u8; 7], u8)>>,
}

impl DecodeSink {
    fn write(&self, index: usize, vertex: MeshVertex) {
        if index < self.out.capacity() {
            self.out.write(index, vertex);
        } else {
            self.overflow
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    fn feed(&self, pos: u64, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let pos = pos as usize;
        let end_byte = pos + bytes.len();
        let v0 = pos.div_ceil(7);
        let v1 = end_byte / 7;
        if v0 < v1 {
            let byte_start = v0 * 7 - pos;
            let full = &bytes[byte_start..byte_start + (v1 - v0) * 7];
            let mut buffer = [MeshVertex::zero(); 64];
            for (block_index, block) in full.as_chunks::<7>().0.chunks(64).enumerate() {
                let mut count = 0usize;
                for chunk in block {
                    buffer[count] = decode_table_vertex(chunk, &self.tables);
                    count += 1;
                }
                let start_index = v0 + block_index * 64;
                if start_index + count <= self.out.capacity() {
                    self.out.write_run(start_index, &buffer[..count]);
                } else {
                    self.overflow
                        .store(true, std::sync::atomic::Ordering::Relaxed);
                    return;
                }
            }
        }
        if pos.is_multiple_of(7) && end_byte.is_multiple_of(7) {
            return;
        }
        let mut partial = [usize::MAX; 2];
        let mut count = 0usize;
        if !pos.is_multiple_of(7) {
            partial[count] = pos / 7;
            count += 1;
        }
        if !end_byte.is_multiple_of(7) {
            let last = end_byte / 7;
            if count == 0 || partial[0] != last {
                partial[count] = last;
                count += 1;
            }
        }
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        for &vi in &partial[..count] {
            let vb = vi * 7;
            let lo = pos.max(vb);
            let hi = end_byte.min(vb + 7);
            if lo >= hi {
                continue;
            }
            let entry = pending.entry(vi).or_insert(([0u8; 7], 0u8));
            let n = hi - lo;
            entry.0[(lo - vb)..(hi - vb)].copy_from_slice(&bytes[(lo - pos)..(hi - pos)]);
            let bits = if n >= 8 {
                0xffu8
            } else {
                ((1u8 << n) - 1) << (lo - vb)
            };
            entry.1 |= bits;
            if entry.1 == 0x7f {
                let slot = entry.0;
                pending.remove(&vi);
                drop(pending);
                self.write(vi, decode_table_vertex(&slot, &self.tables));
                pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            }
        }
    }
}

fn decode_fast_parallel(
    vertices: &mut [MeshVertex],
    bytes: &[u8],
    rows: usize,
    vpr: usize,
    dec: &[(f64, f64)],
) -> Result<(), Error> {
    let total = vertices.len();
    let tables = FastTables::new(dec);
    let threads = crate::pool::thread_count().min(rows.max(1)).max(1);
    let chunk_rows = rows.div_ceil(threads).max(1);
    let chunk_vertices = chunk_rows * vpr;
    let chunk_bytes = chunk_vertices * 7;
    if threads <= 1 || chunk_rows >= rows {
        decode_fast_chunk(vertices, &bytes[..total * 7], &tables);
        return Ok(());
    }
    let byte_len = total * 7;
    if bytes.len() < byte_len {
        return Err(Error::Invalid("malla truncada".into()));
    }
    let tables_ref = &tables;
    std::thread::scope(|scope| {
        for (out, input) in vertices
            .chunks_mut(chunk_vertices)
            .zip(bytes[..byte_len].chunks(chunk_bytes))
        {
            scope.spawn(move || decode_fast_chunk(out, input, tables_ref));
        }
    });
    Ok(())
}

impl MeshVertex {
    fn zero() -> Self {
        Self {
            x: 0.0,
            y: 0.0,
            color: [0; 3],
        }
    }
}

fn decode_value(raw: u64, bits: u32, range: (f64, f64)) -> f64 {
    let max = ((1u64 << bits) - 1) as f64;
    let (lo, hi) = range;
    lo + (raw as f64) * (hi - lo) / max
}

fn byte_color(v: f64) -> u8 {
    let c = v.clamp(0.0, 1.0);
    (c * 255.0 + 0.5).floor() as u8
}

struct BitReader<'a> {
    bytes: &'a [u8],
    bit_pos: usize,
    total_bits: usize,
}

impl<'a> BitReader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            bit_pos: 0,
            total_bits: bytes.len() * 8,
        }
    }

    fn read(&mut self, bits: u32) -> Result<u64, Error> {
        if bits == 0 || bits > 32 {
            return Err(Error::Invalid("lectura de bits no válida".into()));
        }
        let mut remaining = bits as usize;
        if self.bit_pos + remaining > self.total_bits {
            return Err(Error::Invalid("malla truncada".into()));
        }
        let mut v = 0u64;
        while remaining > 0 {
            let byte_idx = self.bit_pos >> 3;
            let bit_off = self.bit_pos & 7;
            let take = (8 - bit_off).min(remaining);
            let byte = self.bytes[byte_idx] as u64;
            let shift = 8 - bit_off - take;
            let mask = if take == 8 { 0xff } else { (1u64 << take) - 1 };
            v = (v << take) | ((byte >> shift) & mask);
            self.bit_pos += take;
            remaining -= take;
        }
        Ok(v)
    }
}

// ---------------------------------------------------------------------------
// Geometría del tipo 3
// ---------------------------------------------------------------------------

fn radial_parameter(
    p: Point,
    coords: [f64; 6],
    domain: [f64; 2],
    extend: [bool; 2],
) -> Option<f64> {
    let [x0, y0, r0, x1, y1, r1] = coords;
    let (t0, t1) = (domain[0], domain[1]);
    let dx = x1 - x0;
    let dy = y1 - y0;
    let dr = r1 - r0;
    let ux = p.x - x0;
    let uy = p.y - y0;
    let a = dx * dx + dy * dy - dr * dr;
    let b = -2.0 * (ux * dx + uy * dy + r0 * dr);
    let c = ux * ux + uy * uy - r0 * r0;

    let valid_s = |s: f64| -> bool {
        if !s.is_finite() {
            return false;
        }
        let radius = r0 + s * dr;
        if !radius.is_finite() || radius < 0.0 {
            return false;
        }
        if s < 0.0 {
            extend[0]
        } else if s > 1.0 {
            extend[1]
        } else {
            true
        }
    };

    let mut best_s: Option<f64> = None;
    let mut consider = |s: f64| {
        if valid_s(s) && best_s.is_none_or(|best| s > best) {
            best_s = Some(s);
        }
    };

    if a == 0.0 {
        if b != 0.0 {
            consider(-c / b);
        }
    } else {
        let mut disc = b * b - 4.0 * a * c;
        if disc < 0.0 {
            let scale = b * b + (4.0 * a * c).abs();
            if disc >= -1e-12 * scale {
                disc = 0.0;
            }
        }
        if disc >= 0.0 {
            let sd = disc.sqrt();
            let q = -0.5 * (b + if b >= 0.0 { sd } else { -sd });
            if q == 0.0 {
                consider(-b / (2.0 * a));
            } else {
                consider(q / a);
                consider(c / q);
            }
        }
    }

    let s = best_s?;
    if s < 0.0 {
        Some(t0)
    } else if s > 1.0 {
        Some(t1)
    } else {
        Some(t0 + s * (t1 - t0))
    }
}

// ---------------------------------------------------------------------------
// Lectura del diccionario de sombreado
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum ColorSpace {
    Rgb,
    Gray,
}

impl ColorSpace {
    fn components(self) -> usize {
        match self {
            ColorSpace::Rgb => 3,
            ColorSpace::Gray => 1,
        }
    }
}

fn required(doc: &Document, dict: &Dict, key: &[u8], what: &'static str) -> Result<Obj, Error> {
    let v = dict.get(key).ok_or(Error::Missing(what))?;
    let obj = doc.deref(v)?;
    if matches!(obj, Obj::Null) {
        return Err(Error::Missing(what));
    }
    Ok(obj)
}

fn optional(doc: &Document, dict: &Dict, key: &[u8]) -> Result<Option<Obj>, Error> {
    match dict.get(key) {
        Some(v) => {
            let obj = doc.deref(v)?;
            if matches!(obj, Obj::Null) {
                Ok(None)
            } else {
                Ok(Some(obj))
            }
        }
        None => Ok(None),
    }
}

fn number(obj: &Obj, what: &'static str) -> Result<f64, Error> {
    let v = obj
        .as_f64()
        .ok_or_else(|| Error::Invalid(format!("{what} no es número")))?;
    if !v.is_finite() {
        return Err(Error::Invalid(format!("{what} no finito")));
    }
    Ok(v)
}

fn parse_numbers(doc: &Document, obj: &Obj, what: &'static str) -> Result<Vec<f64>, Error> {
    let arr = obj
        .as_array()
        .ok_or_else(|| Error::Invalid(format!("{what} no es un array")))?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let v = doc.deref(item)?;
        out.push(number(&v, what)?);
    }
    Ok(out)
}

fn parse_color_space(doc: &Document, dict: &Dict) -> Result<ColorSpace, Error> {
    let obj = required(doc, dict, b"ColorSpace", "ColorSpace")?;
    let name = match &obj {
        Obj::Array(arr) => {
            let first = arr
                .first()
                .ok_or_else(|| Error::Invalid("ColorSpace vacío".into()))?;
            let f = doc.deref(first)?;
            f.as_name()
                .ok_or_else(|| Error::Invalid("ColorSpace no válido".into()))?
                .to_vec()
        }
        _ => obj
            .as_name()
            .ok_or_else(|| Error::Invalid("ColorSpace no válido".into()))?
            .to_vec(),
    };
    match name.as_slice() {
        b"DeviceRGB" => Ok(ColorSpace::Rgb),
        b"DeviceGray" => Ok(ColorSpace::Gray),
        other => Err(Error::Unsupported(format!(
            "ColorSpace /{}",
            String::from_utf8_lossy(other)
        ))),
    }
}

fn parse_background(
    doc: &Document,
    dict: &Dict,
    cs: ColorSpace,
) -> Result<Option<[f32; 3]>, Error> {
    let Some(obj) = optional(doc, dict, b"Background")? else {
        return Ok(None);
    };
    let vals = parse_numbers(doc, &obj, "Background")?;
    match cs {
        ColorSpace::Gray => {
            if vals.len() != 1 {
                return Err(Error::Invalid("Background gris debe tener un valor".into()));
            }
            let g = vals[0] as f32;
            Ok(Some([g, g, g]))
        }
        ColorSpace::Rgb => {
            if vals.len() != 3 {
                return Err(Error::Invalid(
                    "Background RGB debe tener tres valores".into(),
                ));
            }
            Ok(Some([vals[0] as f32, vals[1] as f32, vals[2] as f32]))
        }
    }
}

fn parse_bbox(doc: &Document, dict: &Dict) -> Result<Option<Rect>, Error> {
    let Some(obj) = optional(doc, dict, b"BBox")? else {
        return Ok(None);
    };
    let vals = parse_numbers(doc, &obj, "BBox")?;
    if vals.len() != 4 {
        return Err(Error::Invalid("BBox debe tener cuatro valores".into()));
    }
    Ok(Some(Rect::new(vals[0], vals[1], vals[2], vals[3])))
}

fn parse_domain4(doc: &Document, dict: &Dict) -> Result<[f64; 4], Error> {
    let Some(obj) = optional(doc, dict, b"Domain")? else {
        return Ok([0.0, 1.0, 0.0, 1.0]);
    };
    let vals = parse_numbers(doc, &obj, "Domain")?;
    if vals.len() != 4 {
        return Err(Error::Invalid("Domain debe tener cuatro valores".into()));
    }
    if vals[0] > vals[1] || vals[2] > vals[3] {
        return Err(Error::Invalid("Domain desordenado".into()));
    }
    Ok([vals[0], vals[1], vals[2], vals[3]])
}

fn parse_domain2(doc: &Document, dict: &Dict) -> Result<[f64; 2], Error> {
    let Some(obj) = optional(doc, dict, b"Domain")? else {
        return Ok([0.0, 1.0]);
    };
    let vals = parse_numbers(doc, &obj, "Domain")?;
    if vals.len() != 2 {
        return Err(Error::Invalid("Domain debe tener dos valores".into()));
    }
    if vals[0] > vals[1] {
        return Err(Error::Invalid("Domain desordenado".into()));
    }
    Ok([vals[0], vals[1]])
}

fn parse_matrix(doc: &Document, dict: &Dict) -> Result<Matrix, Error> {
    let Some(obj) = optional(doc, dict, b"Matrix")? else {
        return Ok(Matrix::identity());
    };
    let vals = parse_numbers(doc, &obj, "Matrix")?;
    if vals.len() != 6 {
        return Err(Error::Invalid("Matrix debe tener seis valores".into()));
    }
    Ok(Matrix::new(
        vals[0], vals[1], vals[2], vals[3], vals[4], vals[5],
    ))
}

fn parse_coords(doc: &Document, dict: &Dict) -> Result<[f64; 6], Error> {
    let obj = required(doc, dict, b"Coords", "Coords")?;
    let vals = parse_numbers(doc, &obj, "Coords")?;
    if vals.len() != 6 {
        return Err(Error::Invalid("Coords debe tener seis valores".into()));
    }
    if vals[2] < 0.0 || vals[5] < 0.0 {
        return Err(Error::Invalid("radio negativo en Coords".into()));
    }
    Ok([vals[0], vals[1], vals[2], vals[3], vals[4], vals[5]])
}

fn parse_extend(doc: &Document, dict: &Dict) -> Result<[bool; 2], Error> {
    let Some(obj) = optional(doc, dict, b"Extend")? else {
        return Ok([false, false]);
    };
    let arr = obj
        .as_array()
        .ok_or_else(|| Error::Invalid("Extend no es un array".into()))?;
    if arr.len() != 2 {
        return Err(Error::Invalid("Extend debe tener dos valores".into()));
    }
    let a = doc.deref(&arr[0])?;
    let b = doc.deref(&arr[1])?;
    let ea = a
        .as_bool()
        .ok_or_else(|| Error::Invalid("Extend no es booleano".into()))?;
    let eb = b
        .as_bool()
        .ok_or_else(|| Error::Invalid("Extend no es booleano".into()))?;
    Ok([ea, eb])
}

fn parse_decode(doc: &Document, dict: &Dict, components: usize) -> Result<Vec<(f64, f64)>, Error> {
    let obj = required(doc, dict, b"Decode", "Decode")?;
    let vals = parse_numbers(doc, &obj, "Decode")?;
    let expected = 2 * (2 + components);
    if vals.len() != expected {
        return Err(Error::Invalid(
            "Decode no coincide con las componentes".into(),
        ));
    }
    let mut out = Vec::with_capacity(2 + components);
    for pair in vals.as_chunks::<2>().0 {
        out.push((pair[0], pair[1]));
    }
    Ok(out)
}

fn field_int(doc: &Document, dict: &Dict, key: &[u8], what: &'static str) -> Result<i64, Error> {
    let obj = required(doc, dict, key, what)?;
    obj.as_i64()
        .ok_or_else(|| Error::Invalid(format!("{what} no es entero")))
}

fn parse_shading_function(
    doc: &Document,
    obj: &Obj,
    inputs: usize,
    cs: ColorSpace,
) -> Result<Arc<Function>, Error> {
    let resolved = doc.deref(obj)?;
    let func = match &resolved {
        Obj::Array(arr) => {
            let mut funcs = Vec::with_capacity(arr.len());
            for item in arr.iter() {
                let f = Function::parse(doc, item)?;
                if f.outputs() != 1 {
                    return Err(Error::Invalid(
                        "cada función del array debe tener una salida".into(),
                    ));
                }
                funcs.push(f);
            }
            Function::array(funcs)?
        }
        _ => Function::parse(doc, obj)?,
    };
    if func.inputs() != inputs {
        return Err(Error::Invalid(
            "número de entradas de la función no coincide".into(),
        ));
    }
    let needed = cs.components();
    if func.outputs() != needed {
        return Err(Error::Invalid(
            "número de salidas no coincide con el espacio de color".into(),
        ));
    }
    let func = if cs == ColorSpace::Gray {
        func.gray_to_rgb()?
    } else {
        func
    };
    Ok(Arc::new(func))
}

#[cfg(test)]
mod tests;
