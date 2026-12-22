//! Almacén compacto sin pérdida y de acceso O(1) para mallas empaquetadas
//! (16+16+8·3 bits).
//!
//! Cada fila de la rejilla se divide en tramos de [`SPAN`] intervalos (con
//! extremos compartidos en `0, 8, 16, …`) más un pequeño resto final de hasta
//! 7 vértices guardados tal cual. Los vértices interiores `k ∈ 1..8` se guardan
//! como residuo de 16 bits respecto a la interpolación lineal entre los dos
//! extremos del tramo: 5 bits con signo para `x`, 5 para `y` y 2 para cada canal
//! RGB. Si algún vértice interior se sale de rango, los 7 vértices interiores
//! del tramo se guardan en bruto en una tabla aparte marcada por un bit.
//!
//! Las filas se agrupan en losas de [`SLAB_ROWS`] filas para escribir
//! directamente en la memoria definitiva durante el inflado paralelo, sin
//! duplicar la malla al terminar.

use super::MeshVertex;
use super::vertices::{PACKED_VERTEX_BYTES, VertexTables};
use std::sync::{Arc, Mutex};

/// Longitud de cada tramo lineal (potencia de dos).
pub const SPAN: usize = 8;
const SHIFT: u32 = 3;
/// Vértices interiores por tramo.
const INTERIOR: usize = SPAN - 1;
/// Bytes de un tramo completo incluyendo su extremo final.
const SPAN_BYTES: usize = (SPAN + 1) * PACKED_VERTEX_BYTES;
/// Bytes en bruto de los vértices interiores de un tramo con desbordamiento.
const RAW_INTERIOR_BYTES: usize = INTERIOR * PACKED_VERTEX_BYTES;
/// Tramos de cada grupo con caja propia.
const GROUP_SPANS: usize = 4;
/// Celdas seguidas de una fila que cubre un grupo.
pub const GROUP_CELLS: usize = GROUP_SPANS * SPAN;
/// Caja cruda vacía: `[x mínima, y mínima, x máxima, y máxima]`.
const NO_EXTENT: [u16; 4] = [u16::MAX, u16::MAX, 0, 0];
/// Filas por losa (potencia de dos para indexar con desplazamiento y máscara).
const SLAB_SHIFT: u32 = 6;
const SLAB_ROWS: usize = 1 << SLAB_SHIFT;
const SLAB_MASK: usize = SLAB_ROWS - 1;

struct Slab {
    endpoints: Vec<u8>,
    residuals: Vec<u16>,
    overflow_bits: Vec<u64>,
    overflows: Vec<(u32, [u8; RAW_INTERIOR_BYTES])>,
    /// Caja cruda de cada grupo de tramos, por filas.
    extents: Vec<[u16; 4]>,
}

impl std::fmt::Debug for Slab {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Slab")
            .field("endpoints_len", &self.endpoints.len())
            .field("residuals_len", &self.residuals.len())
            .field("overflows_len", &self.overflows.len())
            .finish()
    }
}

impl Slab {
    fn new(spans_per_row: usize, endpoints_per_row: usize) -> Self {
        let total_spans = SLAB_ROWS * spans_per_row;
        Self {
            endpoints: vec![0u8; SLAB_ROWS * endpoints_per_row * PACKED_VERTEX_BYTES],
            residuals: vec![0u16; total_spans * INTERIOR],
            overflow_bits: vec![0u64; total_spans.div_ceil(64)],
            overflows: Vec::new(),
            extents: vec![NO_EXTENT; SLAB_ROWS * spans_per_row.div_ceil(GROUP_SPANS)],
        }
    }

    /// Guarda un tramo interior completo: residuos o bytes en bruto, y su
    /// parte en la caja del grupo.
    #[inline(always)]
    fn store_span(&mut self, span_in_slab: usize, group_in_slab: usize, span_bytes: &[u8]) {
        let [mut x0, mut y0, mut x1, mut y1] = self.extents[group_in_slab];
        for v in span_bytes.chunks_exact(PACKED_VERTEX_BYTES) {
            let x = u16::from_be_bytes([v[0], v[1]]);
            let y = u16::from_be_bytes([v[2], v[3]]);
            (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
        }
        self.extents[group_in_slab] = [x0, y0, x1, y1];
        let mut res = [0u16; INTERIOR];
        if try_encode_span(span_bytes, &mut res) {
            self.residuals[span_in_slab * INTERIOR..span_in_slab * INTERIOR + INTERIOR]
                .copy_from_slice(&res);
        } else {
            let raw: [u8; RAW_INTERIOR_BYTES] = span_bytes
                [PACKED_VERTEX_BYTES..SPAN * PACKED_VERTEX_BYTES]
                .try_into()
                .expect("raw");
            self.set_overflow(span_in_slab, raw);
        }
    }

    #[inline(always)]
    fn is_overflow(&self, span_in_slab: usize) -> bool {
        let word = self.overflow_bits[span_in_slab >> 6];
        (word >> (span_in_slab & 63)) & 1 != 0
    }

    #[inline(never)]
    fn lookup_overflow(&self, span_in_slab: usize) -> &[u8; RAW_INTERIOR_BYTES] {
        let key = span_in_slab as u32;
        let idx = self
            .overflows
            .binary_search_by_key(&key, |(k, _)| *k)
            .expect("tramo con desbordamiento presente");
        &self.overflows[idx].1
    }

    #[inline(always)]
    fn set_overflow(&mut self, span_in_slab: usize, raw: [u8; RAW_INTERIOR_BYTES]) {
        self.overflow_bits[span_in_slab >> 6] |= 1u64 << (span_in_slab & 63);
        self.overflows.push((span_in_slab as u32, raw));
    }
}

/// Vértices de una malla empaquetada con interpolación lineal por tramos.
#[derive(Debug, Clone)]
pub struct CompactVertices {
    inner: Arc<CompactInner>,
    tables: Arc<VertexTables>,
}

#[derive(Debug)]
struct CompactInner {
    cols: usize,
    rows: usize,
    spans_per_row: usize,
    endpoints_per_row: usize,
    slabs: Vec<Slab>,
}

#[inline(always)]
fn unpack_raw(v: &[u8]) -> [i32; 5] {
    [
        i32::from(u16::from_be_bytes([v[0], v[1]])),
        i32::from(u16::from_be_bytes([v[2], v[3]])),
        i32::from(v[4]),
        i32::from(v[5]),
        i32::from(v[6]),
    ]
}

#[inline(always)]
fn unpack_xy(v: &[u8]) -> (i32, i32) {
    (
        i32::from(u16::from_be_bytes([v[0], v[1]])),
        i32::from(u16::from_be_bytes([v[2], v[3]])),
    )
}

#[inline(always)]
fn try_encode_span(src: &[u8], out: &mut [u16; INTERIOR]) -> bool {
    let v0 = unpack_raw(&src[..PACKED_VERTEX_BYTES]);
    let v1 = unpack_raw(&src[SPAN * PACKED_VERTEX_BYTES..(SPAN + 1) * PACKED_VERTEX_BYTES]);
    let dx = v1[0] - v0[0];
    let dy = v1[1] - v0[1];
    let dr = v1[2] - v0[2];
    let dg = v1[3] - v0[3];
    let db = v1[4] - v0[4];
    let (mut ax, mut ay, mut ar, mut ag, mut ab) = (dx, dy, dr, dg, db);
    for (idx, slot) in out.iter_mut().enumerate() {
        let base = (idx + 1) * PACKED_VERTEX_BYTES;
        let vk = unpack_raw(&src[base..base + PACKED_VERTEX_BYTES]);
        let ex = vk[0] - (v0[0] + (ax >> SHIFT));
        let ey = vk[1] - (v0[1] + (ay >> SHIFT));
        let er = vk[2] - (v0[2] + (ar >> SHIFT));
        let eg = vk[3] - (v0[3] + (ag >> SHIFT));
        let eb = vk[4] - (v0[4] + (ab >> SHIFT));
        if ((ex + 16) | (ey + 16)) as u32 > 31
            || ((er + 2) | (eg + 2) | (eb + 2)) as u32 > 3
            || (ex + 16) < 0
            || (ey + 16) < 0
            || (er + 2) < 0
            || (eg + 2) < 0
            || (eb + 2) < 0
        {
            return false;
        }
        *slot = ((ex + 16) as u16)
            | (((ey + 16) as u16) << 5)
            | (((er + 2) as u16) << 10)
            | (((eg + 2) as u16) << 12)
            | (((eb + 2) as u16) << 14);
        ax += dx;
        ay += dy;
        ar += dr;
        ag += dg;
        ab += db;
    }
    true
}

impl CompactVertices {
    #[inline(always)]
    pub fn cols(&self) -> usize {
        self.inner.cols
    }

    #[inline(always)]
    pub fn len(&self) -> usize {
        self.inner.cols * self.inner.rows
    }

    #[inline(always)]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline(always)]
    pub fn tables(&self) -> &VertexTables {
        &self.tables
    }

    #[inline(always)]
    fn endpoint_slice<'a>(
        &'a self,
        slab: &'a Slab,
        local_row: usize,
        slot: usize,
    ) -> &'a [u8; PACKED_VERTEX_BYTES] {
        let idx = (local_row * self.inner.endpoints_per_row + slot) * PACKED_VERTEX_BYTES;
        slab.endpoints[idx..idx + PACKED_VERTEX_BYTES]
            .try_into()
            .expect("extremo completo")
    }

    /// Coordenadas crudas `(x, y)` del vértice `index` en tiempo O(1).
    #[inline(always)]
    pub fn raw_xy_at(&self, index: usize) -> (u16, u16) {
        let cols = self.inner.cols;
        self.raw_xy_rc(index / cols, index % cols)
    }

    /// Coordenadas crudas `(x, y)` en `(row, col)` en tiempo O(1).
    #[inline(always)]
    pub fn raw_xy_rc(&self, row: usize, col: usize) -> (u16, u16) {
        let slab = &self.inner.slabs[row >> SLAB_SHIFT];
        let local_row = row & SLAB_MASK;
        let spans = self.inner.spans_per_row;
        let full_end = spans * SPAN;
        if col >= full_end {
            let e = self.endpoint_slice(slab, local_row, spans + (col - full_end));
            return (
                u16::from_be_bytes([e[0], e[1]]),
                u16::from_be_bytes([e[2], e[3]]),
            );
        }
        let k = col & (SPAN - 1);
        let span_in_row = col >> SHIFT;
        if k == 0 {
            let e = self.endpoint_slice(slab, local_row, span_in_row);
            return (
                u16::from_be_bytes([e[0], e[1]]),
                u16::from_be_bytes([e[2], e[3]]),
            );
        }
        let span_in_slab = local_row * spans + span_in_row;
        if slab.is_overflow(span_in_slab) {
            let raw = slab.lookup_overflow(span_in_slab);
            let base = (k - 1) * PACKED_VERTEX_BYTES;
            return (
                u16::from_be_bytes([raw[base], raw[base + 1]]),
                u16::from_be_bytes([raw[base + 2], raw[base + 3]]),
            );
        }
        let (x0, y0) = unpack_xy(self.endpoint_slice(slab, local_row, span_in_row));
        let (x1, y1) = unpack_xy(self.endpoint_slice(slab, local_row, span_in_row + 1));
        let p = slab.residuals[span_in_slab * INTERIOR + (k - 1)];
        let ki = k as i32;
        let x = x0 + ((ki * (x1 - x0)) >> SHIFT) + (i32::from(p & 0x1f) - 16);
        let y = y0 + ((ki * (y1 - y0)) >> SHIFT) + (i32::from((p >> 5) & 0x1f) - 16);
        (x as u16, y as u16)
    }

    /// Caja cruda de las celdas `group * GROUP_CELLS..` de una fila de
    /// vértices, hasta `GROUP_CELLS` celdas o el último tramo completo.
    #[inline]
    pub fn group_extent(&self, row: usize, group: usize) -> [u16; 4] {
        let slab = &self.inner.slabs[row >> SLAB_SHIFT];
        let groups = self.inner.spans_per_row.div_ceil(GROUP_SPANS);
        slab.extents[(row & SLAB_MASK) * groups + group]
    }

    /// Decodifica en `out` los `SPAN + 1` pares crudos `(x, y)` de un tramo
    /// completo `(row, span_in_row)`.
    #[inline(always)]
    pub fn decode_span_xy(&self, row: usize, span_in_row: usize, out: &mut [(u16, u16); SPAN + 1]) {
        let slab = &self.inner.slabs[row >> SLAB_SHIFT];
        let local_row = row & SLAB_MASK;
        let spans = self.inner.spans_per_row;
        let e0 = self.endpoint_slice(slab, local_row, span_in_row);
        let e1 = self.endpoint_slice(slab, local_row, span_in_row + 1);
        let (x0, y0) = unpack_xy(e0);
        let (x1, y1) = unpack_xy(e1);
        out[0] = (x0 as u16, y0 as u16);
        out[SPAN] = (x1 as u16, y1 as u16);
        let span_in_slab = local_row * spans + span_in_row;
        if slab.is_overflow(span_in_slab) {
            let raw = slab.lookup_overflow(span_in_slab);
            for (i, dst) in out.iter_mut().enumerate().take(SPAN).skip(1) {
                let base = (i - 1) * PACKED_VERTEX_BYTES;
                *dst = (
                    u16::from_be_bytes([raw[base], raw[base + 1]]),
                    u16::from_be_bytes([raw[base + 2], raw[base + 3]]),
                );
            }
            return;
        }
        let dx = x1 - x0;
        let dy = y1 - y0;
        let res = &slab.residuals[span_in_slab * INTERIOR..span_in_slab * INTERIOR + INTERIOR];
        for k in 0..INTERIOR {
            let ki = (k + 1) as i32;
            let p = res[k];
            let x = x0 + ((ki * dx) >> SHIFT) + (i32::from(p & 0x1f) - 16);
            let y = y0 + ((ki * dy) >> SHIFT) + (i32::from((p >> 5) & 0x1f) - 16);
            out[k + 1] = (x as u16, y as u16);
        }
    }

    /// Decodifica un rango contiguo de vértices de `row` (`col0..col0 + out.len()`)
    /// directamente a posiciones de dispositivo usando las tablas `xt` e `yt`.
    pub fn decode_row_xy_f32(
        &self,
        row: usize,
        mut col0: usize,
        xt: &[f32; 65536],
        yt: &[f32; 65536],
        out: &mut [[f32; 2]],
    ) {
        let slab = &self.inner.slabs[row >> SLAB_SHIFT];
        let local_row = row & SLAB_MASK;
        let spans = self.inner.spans_per_row;
        let full_end = spans * SPAN;
        let mut dst = 0usize;
        let end_col = col0 + out.len();
        while col0 < end_col && col0 < full_end {
            let sp = col0 >> SHIFT;
            let k0 = col0 & (SPAN - 1);
            let k_end = (SPAN + 1).min(k0 + (end_col - col0));
            let e0 = self.endpoint_slice(slab, local_row, sp);
            let e1 = self.endpoint_slice(slab, local_row, sp + 1);
            let (x0, y0) = unpack_xy(e0);
            let (x1, y1) = unpack_xy(e1);
            let span_in_slab = local_row * spans + sp;
            if slab.is_overflow(span_in_slab) {
                let raw = slab.lookup_overflow(span_in_slab);
                for k in k0..k_end {
                    let (xr, yr) = if k == 0 {
                        (x0 as u16, y0 as u16)
                    } else if k == SPAN {
                        (x1 as u16, y1 as u16)
                    } else {
                        let base = (k - 1) * PACKED_VERTEX_BYTES;
                        (
                            u16::from_be_bytes([raw[base], raw[base + 1]]),
                            u16::from_be_bytes([raw[base + 2], raw[base + 3]]),
                        )
                    };
                    out[dst] = [xt[usize::from(xr)], yt[usize::from(yr)]];
                    dst += 1;
                }
            } else {
                let dx = x1 - x0;
                let dy = y1 - y0;
                let res =
                    &slab.residuals[span_in_slab * INTERIOR..span_in_slab * INTERIOR + INTERIOR];
                let mut k = k0;
                if k == 0 {
                    out[dst] = [xt[x0 as usize], yt[y0 as usize]];
                    dst += 1;
                    k = 1;
                }
                let mid_end = k_end.min(SPAN);
                let mut ax = dx * (k as i32);
                let mut ay = dy * (k as i32);
                for &p in &res[k - 1..mid_end - 1] {
                    let xr = (x0 + (ax >> SHIFT) + (i32::from(p & 0x1f) - 16)) as u16;
                    let yr = (y0 + (ay >> SHIFT) + (i32::from((p >> 5) & 0x1f) - 16)) as u16;
                    out[dst] = [xt[usize::from(xr)], yt[usize::from(yr)]];
                    dst += 1;
                    ax += dx;
                    ay += dy;
                }
                if k_end > SPAN {
                    out[dst] = [xt[x1 as usize], yt[y1 as usize]];
                    dst += 1;
                }
            }
            col0 = (sp << SHIFT) + k_end;
        }
        while col0 < end_col {
            let e = self.endpoint_slice(slab, local_row, spans + (col0 - full_end));
            let xr = u16::from_be_bytes([e[0], e[1]]);
            let yr = u16::from_be_bytes([e[2], e[3]]);
            out[dst] = [xt[usize::from(xr)], yt[usize::from(yr)]];
            dst += 1;
            col0 += 1;
        }
    }

    /// Vértice completo en `(row, col)` sin división por columnas.
    #[inline(always)]
    pub fn get_rc(&self, row: usize, col: usize) -> MeshVertex {
        let slab = &self.inner.slabs[row >> SLAB_SHIFT];
        let local_row = row & SLAB_MASK;
        let spans = self.inner.spans_per_row;
        let full_end = spans * SPAN;
        if col >= full_end {
            let slot = spans + (col - full_end);
            return self
                .tables
                .vertex(self.endpoint_slice(slab, local_row, slot));
        }
        let k = col & (SPAN - 1);
        let span_in_row = col >> SHIFT;
        if k == 0 {
            return self
                .tables
                .vertex(self.endpoint_slice(slab, local_row, span_in_row));
        }
        let span_in_slab = local_row * spans + span_in_row;
        if slab.is_overflow(span_in_slab) {
            let raw = slab.lookup_overflow(span_in_slab);
            let base = (k - 1) * PACKED_VERTEX_BYTES;
            let bytes: [u8; PACKED_VERTEX_BYTES] = raw[base..base + PACKED_VERTEX_BYTES]
                .try_into()
                .expect("vértice en bruto");
            return self.tables.vertex(&bytes);
        }
        let v0 = unpack_raw(self.endpoint_slice(slab, local_row, span_in_row));
        let v1 = unpack_raw(self.endpoint_slice(slab, local_row, span_in_row + 1));
        let p = slab.residuals[span_in_slab * INTERIOR + (k - 1)];
        self.decode_residual_vertex(v0, v1, k, p)
    }

    /// Par de vértices adyacentes `(row, col)` y `(row, col + 1)` compartiendo
    /// la lectura de extremos cuando caen en el mismo tramo.
    #[inline(always)]
    pub fn get_pair_rc(&self, row: usize, col: usize) -> (MeshVertex, MeshVertex) {
        let spans = self.inner.spans_per_row;
        let full_end = spans * SPAN;
        if col >= full_end {
            let slab = &self.inner.slabs[row >> SLAB_SHIFT];
            let local_row = row & SLAB_MASK;
            let slot = spans + (col - full_end);
            return (
                self.tables
                    .vertex(self.endpoint_slice(slab, local_row, slot)),
                self.tables
                    .vertex(self.endpoint_slice(slab, local_row, slot + 1)),
            );
        }
        let slab = &self.inner.slabs[row >> SLAB_SHIFT];
        let local_row = row & SLAB_MASK;
        let span_in_row = col >> SHIFT;
        let k = col & (SPAN - 1);
        let span_in_slab = local_row * spans + span_in_row;
        if slab.is_overflow(span_in_slab) {
            return (self.get_rc(row, col), self.get_rc(row, col + 1));
        }
        let e0 = self.endpoint_slice(slab, local_row, span_in_row);
        let e1 = self.endpoint_slice(slab, local_row, span_in_row + 1);
        if k == 0 {
            let v0 = unpack_raw(e0);
            let v1 = unpack_raw(e1);
            let p = slab.residuals[span_in_slab * INTERIOR];
            return (
                self.tables.vertex(e0),
                self.decode_residual_vertex(v0, v1, 1, p),
            );
        }
        if k == SPAN - 1 {
            let v0 = unpack_raw(e0);
            let v1 = unpack_raw(e1);
            let p = slab.residuals[span_in_slab * INTERIOR + (SPAN - 2)];
            return (
                self.decode_residual_vertex(v0, v1, SPAN - 1, p),
                self.tables.vertex(e1),
            );
        }
        let v0 = unpack_raw(e0);
        let v1 = unpack_raw(e1);
        let base = span_in_slab * INTERIOR + (k - 1);
        let p0 = slab.residuals[base];
        let p1 = slab.residuals[base + 1];
        (
            self.decode_residual_vertex(v0, v1, k, p0),
            self.decode_residual_vertex(v0, v1, k + 1, p1),
        )
    }

    #[inline(always)]
    fn decode_residual_vertex(&self, v0: [i32; 5], v1: [i32; 5], k: usize, p: u16) -> MeshVertex {
        let ki = k as i32;
        let x = v0[0] + ((ki * (v1[0] - v0[0])) >> SHIFT) + (i32::from(p & 0x1f) - 16);
        let y = v0[1] + ((ki * (v1[1] - v0[1])) >> SHIFT) + (i32::from((p >> 5) & 0x1f) - 16);
        let r = v0[2] + ((ki * (v1[2] - v0[2])) >> SHIFT) + (i32::from((p >> 10) & 0x3) - 2);
        let g = v0[3] + ((ki * (v1[3] - v0[3])) >> SHIFT) + (i32::from((p >> 12) & 0x3) - 2);
        let b = v0[4] + ((ki * (v1[4] - v0[4])) >> SHIFT) + (i32::from((p >> 14) & 0x3) - 2);
        self.tables
            .from_raw(x as u16, y as u16, r as u8, g as u8, b as u8)
    }

    /// Vértice completo en `index` en tiempo O(1).
    #[inline(always)]
    pub fn get(&self, index: usize) -> MeshVertex {
        let cols = self.inner.cols;
        self.get_rc(index / cols, index % cols)
    }

    /// Calcula la caja de posiciones sin materializar los vértices.
    pub(crate) fn bounds(&self) -> Option<[f32; 4]> {
        if self.is_empty() {
            return None;
        }
        let mut used_x = vec![false; 65536];
        let mut used_y = vec![false; 65536];
        for row in 0..self.inner.rows {
            for col in 0..self.inner.cols {
                let (xr, yr) = self.raw_xy_rc(row, col);
                used_x[usize::from(xr)] = true;
                used_y[usize::from(yr)] = true;
            }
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

    #[cfg(test)]
    pub(crate) fn heap_bytes(&self) -> usize {
        self.inner
            .slabs
            .iter()
            .map(|s| {
                s.endpoints.len()
                    + s.residuals.len() * 2
                    + s.overflow_bits.len() * 8
                    + s.overflows.len() * (4 + RAW_INTERIOR_BYTES)
                    + s.extents.len() * 8
            })
            .sum()
    }
}

impl VertexTables {
    #[inline(always)]
    pub fn from_raw(&self, x: u16, y: u16, r: u8, g: u8, b: u8) -> MeshVertex {
        MeshVertex {
            x: self.x[usize::from(x)],
            y: self.y[usize::from(y)],
            color: [self.r[r as usize], self.g[g as usize], self.b[b as usize]],
        }
    }
}

/// Construye un [`CompactVertices`] escribiendo directamente en losas de
/// [`SLAB_ROWS`] filas mientras llegan los trozos del inflado paralelo.
pub(crate) struct CompactBuilder {
    cols: usize,
    row_bytes: usize,
    spans_per_row: usize,
    endpoints_per_row: usize,
    slabs: Mutex<Vec<Option<Arc<Mutex<Slab>>>>>,
    boundaries: Mutex<Vec<(u64, Vec<u8>)>>,
}

impl CompactBuilder {
    pub(crate) fn new(cols: usize) -> Self {
        let spans_per_row = cols.saturating_sub(1) / SPAN;
        let tail = cols.saturating_sub(1) % SPAN;
        let endpoints_per_row = spans_per_row + 1 + tail;
        Self {
            cols,
            row_bytes: cols * PACKED_VERTEX_BYTES,
            spans_per_row,
            endpoints_per_row,
            slabs: Mutex::new(Vec::new()),
            boundaries: Mutex::new(Vec::new()),
        }
    }

    fn group_in_slab(&self, local_row: usize, span_in_row: usize) -> usize {
        local_row * self.spans_per_row.div_ceil(GROUP_SPANS) + span_in_row / GROUP_SPANS
    }

    /// Recibe un trozo arbitrario del flujo inflado en cualquier orden.
    pub(crate) fn push_chunk(&self, offset: u64, bytes: &[u8]) {
        if bytes.is_empty() || self.spans_per_row == 0 {
            return;
        }
        let end = offset + bytes.len() as u64;
        let rb = self.row_bytes as u64;
        let first_row = (offset / rb) as usize;
        let last_row = ((end - 1) / rb) as usize;
        let mut local_bounds = Vec::new();
        let mut row = first_row;
        while row <= last_row {
            let slab_idx = row >> SLAB_SHIFT;
            let slab_end_row = ((slab_idx + 1) << SLAB_SHIFT).min(last_row + 1);
            let slab_handle = {
                let mut slabs = self.slabs.lock().unwrap();
                if slabs.len() <= slab_idx {
                    slabs.resize_with(slab_idx + 1, || None);
                }
                Arc::clone(slabs[slab_idx].get_or_insert_with(|| {
                    Arc::new(Mutex::new(Slab::new(
                        self.spans_per_row,
                        self.endpoints_per_row,
                    )))
                }))
            };
            let mut slab = slab_handle.lock().unwrap();
            while row < slab_end_row {
                let row_start = row as u64 * rb;
                let lo = offset.max(row_start);
                let hi = end.min(row_start + rb);
                self.encode_row_into_slab(
                    &mut slab,
                    row & SLAB_MASK,
                    row_start,
                    offset,
                    bytes,
                    lo,
                    hi,
                    &mut local_bounds,
                );
                row += 1;
            }
        }
        if !local_bounds.is_empty() {
            self.boundaries.lock().unwrap().extend(local_bounds);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn encode_row_into_slab(
        &self,
        slab: &mut Slab,
        local_row: usize,
        row_start: u64,
        chunk_off: u64,
        chunk: &[u8],
        lo: u64,
        hi: u64,
        bounds: &mut Vec<(u64, Vec<u8>)>,
    ) {
        let rel_lo = (lo - row_start) as usize;
        let rel_hi = (hi - row_start) as usize;
        let mut first_full = rel_lo.div_ceil(SPAN * PACKED_VERTEX_BYTES) * SPAN;
        if first_full > self.spans_per_row * SPAN {
            first_full = self.spans_per_row * SPAN;
        }
        let prefix_end = (first_full + 1) * PACKED_VERTEX_BYTES;
        if rel_lo < prefix_end.min(rel_hi) {
            let s = (row_start + rel_lo as u64 - chunk_off) as usize;
            let e = (row_start + prefix_end.min(rel_hi) as u64 - chunk_off) as usize;
            bounds.push((row_start + rel_lo as u64, chunk[s..e].to_vec()));
        }
        let ep_row_base = local_row * self.endpoints_per_row * PACKED_VERTEX_BYTES;
        let mut col = first_full;
        while col < self.spans_per_row * SPAN {
            let start_b = col * PACKED_VERTEX_BYTES;
            let end_b = start_b + SPAN_BYTES;
            if end_b > rel_hi {
                break;
            }
            let s = (row_start + start_b as u64 - chunk_off) as usize;
            let span_bytes = &chunk[s..s + SPAN_BYTES];
            let span_in_row = col >> SHIFT;
            let ep0 = ep_row_base + span_in_row * PACKED_VERTEX_BYTES;
            slab.endpoints[ep0..ep0 + PACKED_VERTEX_BYTES]
                .copy_from_slice(&span_bytes[..PACKED_VERTEX_BYTES]);
            let ep1 = ep0 + PACKED_VERTEX_BYTES;
            slab.endpoints[ep1..ep1 + PACKED_VERTEX_BYTES]
                .copy_from_slice(&span_bytes[SPAN * PACKED_VERTEX_BYTES..]);
            let span_in_slab = local_row * self.spans_per_row + span_in_row;
            slab.store_span(
                span_in_slab,
                self.group_in_slab(local_row, span_in_row),
                span_bytes,
            );
            col += SPAN;
        }
        let tail_start = col * PACKED_VERTEX_BYTES;
        let save_from = tail_start.max(rel_lo);
        if save_from < rel_hi {
            let s = (row_start + save_from as u64 - chunk_off) as usize;
            let e = (row_start + rel_hi as u64 - chunk_off) as usize;
            bounds.push((row_start + save_from as u64, chunk[s..e].to_vec()));
        }
    }

    /// Termina el montaje sin copiar las losas ya codificadas.
    pub(crate) fn finish(
        self,
        total_bytes: usize,
        rows: usize,
        tables: VertexTables,
    ) -> Result<Option<CompactVertices>, crate::error::Error> {
        if self.spans_per_row == 0 || rows == 0 {
            return Ok(None);
        }
        let needed_slabs = rows.div_ceil(SLAB_ROWS);
        let mut raw_slabs = std::mem::take(&mut *self.slabs.lock().unwrap());
        raw_slabs.truncate(needed_slabs);
        while raw_slabs.len() < needed_slabs {
            raw_slabs.push(None);
        }
        let mut slabs: Vec<Slab> = raw_slabs
            .into_iter()
            .map(|s| match s {
                Some(arc) => Arc::try_unwrap(arc)
                    .expect("sin referencias activas")
                    .into_inner()
                    .unwrap(),
                None => Slab::new(self.spans_per_row, self.endpoints_per_row),
            })
            .collect();
        let mut boundaries = std::mem::take(&mut *self.boundaries.lock().unwrap());
        boundaries.sort_by_key(|(off, _)| *off);
        self.apply_boundaries(boundaries, total_bytes, rows, &mut slabs);
        let total_spans = rows * self.spans_per_row;
        let mut overflow_count = 0usize;
        for slab in &mut slabs {
            slab.overflows.sort_by_key(|(k, _)| *k);
            slab.overflows.dedup_by_key(|(k, _)| *k);
            overflow_count += slab.overflows.len();
        }
        if overflow_count * 10 > total_spans {
            return Ok(None);
        }
        Ok(Some(CompactVertices {
            inner: Arc::new(CompactInner {
                cols: self.cols,
                rows,
                spans_per_row: self.spans_per_row,
                endpoints_per_row: self.endpoints_per_row,
                slabs,
            }),
            tables: Arc::new(tables),
        }))
    }

    fn apply_boundaries(
        &self,
        boundaries: Vec<(u64, Vec<u8>)>,
        total_bytes: usize,
        rows: usize,
        slabs: &mut [Slab],
    ) {
        let merged = merge_boundaries(boundaries);
        let rb = self.row_bytes as u64;
        for (off, buf) in merged {
            let end = (off + buf.len() as u64).min(total_bytes as u64);
            if off >= end {
                continue;
            }
            let mut row = (off / rb) as usize;
            let last_row = ((end - 1) / rb) as usize;
            while row < rows && row <= last_row {
                let row_start = row as u64 * rb;
                let lo = off.max(row_start);
                let hi = end.min(row_start + rb);
                let rel_lo = (lo - row_start) as usize;
                let rel_hi = (hi - row_start) as usize;
                let base_s = (lo - off) as usize;
                let row_slice = &buf[base_s..base_s + (rel_hi - rel_lo)];
                self.apply_row_boundary(
                    &mut slabs[row >> SLAB_SHIFT],
                    row & SLAB_MASK,
                    row_slice,
                    rel_lo,
                    rel_hi,
                );
                row += 1;
            }
        }
    }

    fn apply_row_boundary(
        &self,
        slab: &mut Slab,
        local_row: usize,
        row_slice: &[u8],
        rel_lo: usize,
        rel_hi: usize,
    ) {
        let ep_row_base = local_row * self.endpoints_per_row * PACKED_VERTEX_BYTES;
        for s in 0..self.spans_per_row {
            let sb = s * SPAN * PACKED_VERTEX_BYTES;
            let eb = sb + SPAN_BYTES;
            if sb < rel_lo || eb > rel_hi {
                continue;
            }
            let span_bytes = &row_slice[sb - rel_lo..eb - rel_lo];
            let ep0 = ep_row_base + s * PACKED_VERTEX_BYTES;
            slab.endpoints[ep0..ep0 + PACKED_VERTEX_BYTES]
                .copy_from_slice(&span_bytes[..PACKED_VERTEX_BYTES]);
            let ep1 = ep0 + PACKED_VERTEX_BYTES;
            slab.endpoints[ep1..ep1 + PACKED_VERTEX_BYTES]
                .copy_from_slice(&span_bytes[SPAN * PACKED_VERTEX_BYTES..]);
            let span_in_slab = local_row * self.spans_per_row + s;
            slab.store_span(span_in_slab, self.group_in_slab(local_row, s), span_bytes);
        }
        let full_end_col = self.spans_per_row * SPAN;
        for col in (full_end_col + 1)..self.cols {
            let cb = col * PACKED_VERTEX_BYTES;
            if cb >= rel_lo && cb + PACKED_VERTEX_BYTES <= rel_hi {
                let slot = self.spans_per_row + (col - full_end_col);
                let dst = ep_row_base + slot * PACKED_VERTEX_BYTES;
                let src = cb - rel_lo;
                slab.endpoints[dst..dst + PACKED_VERTEX_BYTES]
                    .copy_from_slice(&row_slice[src..src + PACKED_VERTEX_BYTES]);
            }
        }
    }
}

fn merge_boundaries(boundaries: Vec<(u64, Vec<u8>)>) -> Vec<(u64, Vec<u8>)> {
    let mut merged: Vec<(u64, Vec<u8>)> = Vec::new();
    for (off, buf) in boundaries {
        if let Some((last_off, last_buf)) = merged.last_mut()
            && *last_off + last_buf.len() as u64 == off
        {
            last_buf.extend_from_slice(&buf);
        } else if let Some((last_off, last_buf)) = merged.last_mut()
            && off < *last_off + last_buf.len() as u64
        {
            let skip = (*last_off + last_buf.len() as u64 - off) as usize;
            if skip < buf.len() {
                last_buf.extend_from_slice(&buf[skip..]);
            }
        } else {
            merged.push((off, buf));
        }
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shading::PackedVertices;

    fn make_smooth_bytes(cols: usize, rows: usize, spike: Option<(usize, usize)>) -> Vec<u8> {
        let mut out = Vec::with_capacity(cols * rows * PACKED_VERTEX_BYTES);
        for r in 0..rows {
            for c in 0..cols {
                let mut x = (1000 + c * 40 + r * 5) as u16;
                let y = (2000 + r * 30 + ((c * c) / 32)) as u16;
                let cr = ((c * 2 + r) % 256) as u8;
                let cg = ((c + r * 2) % 256) as u8;
                let cb = ((r * 3) % 256) as u8;
                if spike == Some((r, c)) {
                    x = x.wrapping_add(2000);
                }
                out.extend_from_slice(&x.to_be_bytes());
                out.extend_from_slice(&y.to_be_bytes());
                out.extend_from_slice(&[cr, cg, cb]);
            }
        }
        out
    }

    fn default_decode() -> Vec<(f64, f64)> {
        vec![
            (0.0, 100.0),
            (0.0, 100.0),
            (0.0, 1.0),
            (0.0, 1.0),
            (0.0, 1.0),
        ]
    }

    #[test]
    fn roundtrip_with_tail_and_overflow_and_unordered_chunks() {
        // Dos losas llenas: el relleno de una losa a medias no mide la compresión.
        let (cols, rows) = (21, 128);
        let bytes = make_smooth_bytes(cols, rows, Some((3, 5)));
        let tables_p = VertexTables::new(&default_decode());
        let packed = PackedVertices::new(bytes.clone(), tables_p);
        let builder = CompactBuilder::new(cols);
        // Entregar trozos pequeños fuera de orden que parten tramos y filas.
        let step = 37usize;
        let mut ranges: Vec<(usize, usize)> = Vec::new();
        let mut pos = 0;
        while pos < bytes.len() {
            let end = (pos + step).min(bytes.len());
            ranges.push((pos, end));
            pos = end;
        }
        for &(s, e) in ranges.iter().rev() {
            builder.push_chunk(s as u64, &bytes[s..e]);
        }
        let compact = builder
            .finish(bytes.len(), rows, VertexTables::new(&default_decode()))
            .unwrap()
            .expect("compacto");
        assert_eq!(compact.len(), packed.len());
        assert_eq!(compact.bounds(), packed.bounds());
        let mut span_buf = [(0u16, 0u16); SPAN + 1];
        for i in 0..packed.len() {
            assert_eq!(compact.get(i), packed.get(i), "vértice {i}");
        }
        for r in 0..rows {
            for s in 0..((cols - 1) / SPAN) {
                compact.decode_span_xy(r, s, &mut span_buf);
                for (k, &xy) in span_buf.iter().enumerate() {
                    let c = s * SPAN + k;
                    assert_eq!(xy, compact.raw_xy_rc(r, c), "fila {r} col {c}");
                }
            }
        }
        assert!(compact.heap_bytes() < bytes.len());
    }

    #[test]
    fn falls_back_when_too_many_overflows() {
        let (cols, rows) = (16, 4);
        let mut bytes = Vec::with_capacity(cols * rows * PACKED_VERTEX_BYTES);
        for i in 0..(cols * rows) {
            let x = ((i * 19_877) % 65_535) as u16;
            let y = ((i * 31_337) % 65_535) as u16;
            bytes.extend_from_slice(&x.to_be_bytes());
            bytes.extend_from_slice(&y.to_be_bytes());
            bytes.extend_from_slice(&[(i * 73) as u8, (i * 151) as u8, (i * 211) as u8]);
        }
        let builder = CompactBuilder::new(cols);
        builder.push_chunk(0, &bytes);
        let compact = builder
            .finish(bytes.len(), rows, VertexTables::new(&default_decode()))
            .unwrap();
        assert!(compact.is_none());
    }
}
