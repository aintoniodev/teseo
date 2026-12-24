//! Caché de glifos aplanados por glifo y parte lineal de la matriz.
//!
//! Las aristas se guardan relativas al origen del glifo en `f32`; cada uso solo
//! suma la traslación en `f64`, recorta a su región y emite los tramos.

use super::flatten::{self, Line, Region};
use super::font_glyphs::{FONT_GLYPH_BASE, FontStore};
use crate::error::Error;
use crate::font;
use crate::geom::{Matrix, Point, Rect};
use crate::scene::{GlyphId, PathData, PathStore, RunGlyph, Scene};
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::OnceLock;

/// Reparto del área de tinta de un glifo en una rejilla de 8×8 celdas sobre
/// su caja, en unidades de em, y sus agregados 4×4 y 2×2.
pub(super) struct GlyphAreaInfo {
    pub bbox: Rect,
    pub area_em: f32,
    pub cells8: [f32; 64],
    pub cells4: [f32; 16],
    pub cells2: [f32; 4],
}

/// Caja y área de cada glifo usado en la escena.
pub(super) const TINY_GLYPH_MAX: f64 = 1.2;

/// Hueco entre tintas, en píxeles, desde el que un rótulo se parte: repartir
/// por encima de él pintaría donde no hay nada. Es el lado de una subcelda.
const LABEL_GAP_PX: f64 = 0.25;

/// Trozo de un rótulo diminuto sin huecos visibles: la caja de su tinta, en em,
/// y el área que tiene dentro.
#[derive(Clone, Copy)]
pub(super) struct LabelPiece {
    pub(super) min_x: f64,
    pub(super) max_x: f64,
    pub(super) min_y: f64,
    pub(super) max_y: f64,
    pub(super) area_em: f64,
}

impl LabelPiece {
    const EMPTY: Self = Self {
        min_x: f64::INFINITY,
        max_x: f64::NEG_INFINITY,
        min_y: f64::INFINITY,
        max_y: f64::NEG_INFINITY,
        area_em: 0.0,
    };

    pub(super) fn is_empty(&self) -> bool {
        self.area_em <= 0.0 || self.max_x <= self.min_x || self.max_y <= self.min_y
    }
}

impl GlyphBBoxes {
    /// Parte la serie en trozos, en su orden, y pasa cada uno a `paint`.
    pub(super) fn label_pieces(
        &self,
        items: &[RunGlyph],
        px_per_em: f64,
        mut paint: impl FnMut(&LabelPiece),
    ) {
        let gap = LABEL_GAP_PX / px_per_em;
        let mut piece = LabelPiece::EMPTY;
        for &item in items {
            let Some(info) = self.area(item.glyph) else {
                continue;
            };
            let area = f64::from(info.area_em);
            if area <= 0.0 {
                continue;
            }
            let b = info.bbox;
            let x = f64::from(item.x);
            let (x0, x1) = (x + b.x0(), x + b.x1());
            if x0 - piece.max_x > gap || piece.min_x - x1 > gap {
                if !piece.is_empty() {
                    paint(&piece);
                }
                if piece.area_em > 0.0 {
                    piece = LabelPiece::EMPTY;
                }
            }
            piece.area_em += area;
            piece.min_x = piece.min_x.min(x0);
            piece.max_x = piece.max_x.max(x1);
            piece.min_y = piece.min_y.min(b.y0());
            piece.max_y = piece.max_y.max(b.y1());
        }
        if !piece.is_empty() {
            paint(&piece);
        }
    }
}

/// Calcula las tablas de la fuente incluida.
pub(super) fn warm_up() {
    GlyphBBoxes::winansi();
}

pub(super) struct GlyphBBoxes {
    dense: Vec<Option<Rect>>,
    sparse: Option<HashMap<GlyphId, Option<Rect>>>,
    dense_areas: Vec<Option<GlyphAreaInfo>>,
    sparse_areas: HashMap<GlyphId, GlyphAreaInfo>,
    has_areas: bool,
    /// Tablas de la fuente incluida cuando estas son las de una página en
    /// flujo con fuentes del PDF.
    base: Option<&'static GlyphBBoxes>,
    fonts: Option<Arc<FontStore>>,
}

impl GlyphBBoxes {
    /// Las tablas de la fuente incluida más los glifos de `fonts`.
    pub(super) fn with_fonts(base: &'static Self, fonts: Arc<FontStore>) -> Self {
        Self {
            dense: Vec::new(),
            sparse: None,
            dense_areas: Vec::new(),
            sparse_areas: HashMap::new(),
            has_areas: base.has_areas,
            base: Some(base),
            fonts: Some(fonts),
        }
    }

    pub fn from_scene(scene: &Scene, want_areas: bool) -> Result<Self, Error> {
        if scene.glyphs.len() >= 50_000
            && let Some((bits, max_id)) = scan_used_parallel(&scene.glyphs)
        {
            return Self::from_bits(bits, max_id, want_areas);
        }
        Self::from_scene_sequential(scene, want_areas)
    }

    /// Tablas de todos los glifos WinAnsi de la fuente incluida, para el
    /// camino en flujo, que no conserva la escena para saber cuáles se usaron.
    /// Se calculan una vez.
    pub(super) fn winansi() -> Option<&'static Self> {
        static TABLES: OnceLock<Option<GlyphBBoxes>> = OnceLock::new();
        TABLES.get_or_init(|| Self::all_winansi(true).ok()).as_ref()
    }

    pub(super) fn all_winansi(want_areas: bool) -> Result<Self, Error> {
        let win_ansi = crate::content::text::code_tables(false);
        let standard = crate::content::text::code_tables(true);
        let mut bits = vec![0u64; 1024];
        let mut max_id = 0u32;
        for &id in win_ansi.glyphs.iter().chain(&standard.glyphs) {
            if id >= 65_536 {
                continue;
            }
            bits[(id >> 6) as usize] |= 1u64 << (id & 63);
            if id > max_id {
                max_id = id;
            }
        }
        Self::from_bits(bits, max_id, want_areas)
    }

    fn from_bits(bits: Vec<u64>, max_id: u32, want_areas: bool) -> Result<Self, Error> {
        let use_dense_areas = max_id <= 4096;
        let mut dense_areas: Vec<Option<GlyphAreaInfo>> = if use_dense_areas {
            (0..max_id as usize + 1).map(|_| None).collect()
        } else {
            Vec::new()
        };
        let mut dense: Vec<Option<Rect>> = vec![None; max_id as usize + 1];
        let mut sparse_areas: HashMap<GlyphId, GlyphAreaInfo> = HashMap::new();
        let has_areas = want_areas;
        for (word_index, &word) in bits.iter().enumerate() {
            let mut w = word;
            while w != 0 {
                let bit = w.trailing_zeros() as usize;
                let id = word_index * 64 + bit;
                let glyph = GlyphId(id as u32);
                let path = font::outline(glyph)?;
                let bbox = path.bbox();
                dense[id] = bbox;
                if want_areas && let Some(b) = bbox {
                    let info = compute_area_info(&path, b);
                    if use_dense_areas {
                        dense_areas[id] = Some(info);
                    } else {
                        sparse_areas.insert(glyph, info);
                    }
                }
                w &= w - 1;
            }
        }
        Ok(Self {
            dense,
            sparse: None,
            dense_areas,
            sparse_areas,
            has_areas,
            base: None,
            fonts: None,
        })
    }

    fn from_scene_sequential(scene: &Scene, want_areas: bool) -> Result<Self, Error> {
        let max_id = scene
            .glyphs
            .iter()
            .map(|g| g.glyph.0 as usize)
            .max()
            .unwrap_or(0);
        if max_id <= 200_000 {
            let mut dense: Vec<Option<Rect>> = vec![None; max_id + 1];
            let mut seen = vec![false; max_id + 1];
            let mut dense_areas: Vec<Option<GlyphAreaInfo>> = if max_id <= 4096 {
                (0..max_id + 1).map(|_| None).collect()
            } else {
                Vec::new()
            };
            let mut sparse_areas: HashMap<GlyphId, GlyphAreaInfo> = HashMap::new();
            for item in &scene.glyphs {
                let idx = item.glyph.0 as usize;
                if !seen[idx] {
                    seen[idx] = true;
                    let path = font::outline(item.glyph)?;
                    let bbox = path.bbox();
                    dense[idx] = bbox;
                    if want_areas && let Some(b) = bbox {
                        let info = compute_area_info(&path, b);
                        if let Some(slot) = dense_areas.get_mut(idx) {
                            *slot = Some(info);
                        } else {
                            sparse_areas.insert(item.glyph, info);
                        }
                    }
                }
            }
            Ok(Self {
                dense,
                sparse: None,
                dense_areas,
                sparse_areas,
                has_areas: want_areas,
                base: None,
                fonts: None,
            })
        } else {
            let mut sparse: HashMap<GlyphId, Option<Rect>> = HashMap::new();
            let mut sparse_areas: HashMap<GlyphId, GlyphAreaInfo> = HashMap::new();
            for item in &scene.glyphs {
                if let std::collections::hash_map::Entry::Vacant(entry) = sparse.entry(item.glyph) {
                    let path = font::outline(item.glyph)?;
                    let bbox = path.bbox();
                    if want_areas && let Some(b) = bbox {
                        sparse_areas.insert(item.glyph, compute_area_info(&path, b));
                    }
                    entry.insert(bbox);
                }
            }
            Ok(Self {
                dense: Vec::new(),
                sparse: Some(sparse),
                dense_areas: Vec::new(),
                sparse_areas,
                has_areas: want_areas,
                base: None,
                fonts: None,
            })
        }
    }

    pub fn get(&self, glyph: GlyphId) -> Option<Rect> {
        if glyph.0 >= FONT_GLYPH_BASE {
            return self.fonts.as_ref()?.get(glyph).map(|g| g.bbox);
        }
        if let Some(base) = self.base {
            return base.get(glyph);
        }
        match &self.sparse {
            Some(map) => map.get(&glyph).copied().flatten(),
            None => self.dense.get(glyph.0 as usize).copied().flatten(),
        }
    }

    /// Tabla densa de cajas, si la escena no usa identificadores enormes.
    #[inline]
    pub fn dense(&self) -> Option<&[Option<Rect>]> {
        if let Some(base) = self.base {
            return base.dense();
        }
        if self.sparse.is_none() && !self.dense.is_empty() {
            Some(&self.dense)
        } else {
            None
        }
    }

    /// Indica si se prepararon las tablas de área.
    #[inline]
    pub fn has_areas(&self) -> bool {
        self.has_areas
    }

    /// Tabla de área del glifo, si tiene tinta.
    #[inline(always)]
    pub fn area(&self, glyph: GlyphId) -> Option<&GlyphAreaInfo> {
        if !self.has_areas {
            return None;
        }
        if glyph.0 >= FONT_GLYPH_BASE {
            return self.fonts.as_ref()?.get(glyph).map(|g| &g.area);
        }
        // La tabla de base no tiene otra debajo.
        let tables = self.base.unwrap_or(self);
        if let Some(slot) = tables.dense_areas.get(glyph.0 as usize) {
            return slot.as_ref();
        }
        tables.sparse_areas.get(&glyph)
    }
}

/// Recorre los glifos usados en paralelo con un mapa de bits de 65 536
/// glifos; `None` si algún identificador se sale o no hay hilos suficientes.
fn scan_used_parallel(glyphs: &[crate::scene::RunGlyph]) -> Option<(Vec<u64>, u32)> {
    let threads = crate::pool::thread_count();
    if threads <= 1 {
        return None;
    }
    let chunks = (threads * 2).max(2).min(glyphs.len().div_ceil(4096).max(1));
    if chunks <= 1 {
        return None;
    }
    let chunk_len = glyphs.len().div_ceil(chunks);
    let parts: Vec<Option<(Vec<u64>, u32)>> = crate::pool::parallel_map(chunks, |ci| {
        let start = ci * chunk_len;
        if start >= glyphs.len() {
            return Some((vec![0u64; 1024], 0));
        }
        let end = (start + chunk_len).min(glyphs.len());
        let mut bits = vec![0u64; 1024];
        let mut max_id = 0u32;
        for item in &glyphs[start..end] {
            let id = item.glyph.0;
            if id >= 65_536 {
                return None;
            }
            bits[(id >> 6) as usize] |= 1u64 << (id & 63);
            if id > max_id {
                max_id = id;
            }
        }
        Some((bits, max_id))
    });
    let mut all = vec![0u64; 1024];
    let mut max_id = 0u32;
    for part in parts {
        let (bits, id) = part?;
        max_id = max_id.max(id);
        for (dst, src) in all.iter_mut().zip(bits.iter()) {
            *dst |= *src;
        }
    }
    Some((all, max_id))
}

/// Calcula la rejilla de áreas de un glifo a partir de su contorno.
pub(super) fn compute_area_info(path: &crate::scene::PathData, bbox: Rect) -> GlyphAreaInfo {
    let mut info = GlyphAreaInfo {
        bbox,
        area_em: 0.0,
        cells8: [0.0; 64],
        cells4: [0.0; 16],
        cells2: [0.0; 4],
    };
    let width = bbox.width();
    let height = bbox.height();
    if !(width > 0.0 && height > 0.0) {
        return info;
    }
    const SCALE: f64 = 64.0;
    let matrix = Matrix::scale(SCALE, SCALE);
    let dev = bbox.transform_bbox(&matrix);
    let region = Region {
        x0: dev.x0().floor() as i32 - 1,
        y0: dev.y0().floor() as i32 - 1,
        x1: dev.x1().ceil() as i32 + 1,
        y1: dev.y1().ceil() as i32 + 1,
    };
    let mut store = PathStore::new();
    let pid = store.add(path.clone());
    let Some(path_ref) = store.get(pid) else {
        return info;
    };
    let mut lines = Vec::new();
    flatten::flatten(path_ref, &matrix, &region, &mut lines);
    if lines.is_empty() {
        return info;
    }
    let mut grid = super::tiny::AreaGrid::new(8, 8);
    let cw = width / 8.0;
    let ch = height / 8.0;
    let inv_x = 1.0 / (SCALE * cw);
    let inv_y = 1.0 / (SCALE * ch);
    let origin_x = region.x0 as f64 - bbox.x0() * SCALE;
    let origin_y = region.y0 as f64 - bbox.y0() * SCALE;
    for line in &lines {
        let x0 = (f64::from(line.x0) + origin_x) * inv_x;
        let y0 = (f64::from(line.y0) + origin_y) * inv_y;
        let x1 = (f64::from(line.x1) + origin_x) * inv_x;
        let y1 = (f64::from(line.y1) + origin_y) * inv_y;
        grid.add_edge(x0, y0, x1, y1);
    }
    let cells = grid.finish();
    let cell_area = cw * ch;
    let mut total = 0.0f64;
    for (i, &value) in cells.iter().enumerate() {
        let v = (value * cell_area).clamp(0.0, cell_area);
        info.cells8[i] = v as f32;
        total += v;
    }
    info.area_em = total as f32;
    for y in 0..4 {
        for x in 0..4 {
            let sum = info.cells8[(2 * y) * 8 + 2 * x]
                + info.cells8[(2 * y) * 8 + 2 * x + 1]
                + info.cells8[(2 * y + 1) * 8 + 2 * x]
                + info.cells8[(2 * y + 1) * 8 + 2 * x + 1];
            info.cells4[y * 4 + x] = sum;
        }
    }
    for y in 0..2 {
        for x in 0..2 {
            info.cells2[y * 2 + x] = info.cells4[(2 * y) * 4 + 2 * x]
                + info.cells4[(2 * y) * 4 + 2 * x + 1]
                + info.cells4[(2 * y + 1) * 4 + 2 * x]
                + info.cells4[(2 * y + 1) * 4 + 2 * x + 1];
        }
    }
    info
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct GlyphKey {
    pub glyph: GlyphId,
    pub a: u64,
    pub b: u64,
    pub c: u64,
    pub d: u64,
}

impl GlyphKey {
    pub fn new(glyph: GlyphId, linear: &Matrix) -> Self {
        Self {
            glyph,
            a: linear.a.to_bits(),
            b: linear.b.to_bits(),
            c: linear.c.to_bits(),
            d: linear.d.to_bits(),
        }
    }
}

pub(super) struct GlyphEdges {
    pub edges: Vec<Line>,
    /// Caja en el espacio lineal del glifo (sin traslación).
    pub bbox: Option<Rect>,
}

pub(super) struct GlyphCache {
    map: HashMap<GlyphKey, Arc<GlyphEdges>>,
    order: VecDeque<GlyphKey>,
    bytes: usize,
    cap: usize,
    /// Fuentes del PDF de la página en flujo.
    pub(super) fonts: Option<Arc<FontStore>>,
}

/// Tope de memoria por hilo para la caché de glifos.
const GLYPH_CACHE_BYTES: usize = 8 * 1024 * 1024;

/// Con tope: derivado, sería cero y no guardaría nada.
impl Default for GlyphCache {
    fn default() -> Self {
        Self::new()
    }
}

impl GlyphCache {
    pub fn new() -> Self {
        Self {
            map: HashMap::new(),
            order: VecDeque::new(),
            bytes: 0,
            cap: GLYPH_CACHE_BYTES,
            fonts: None,
        }
    }

    pub fn get(&mut self, key: GlyphKey) -> Result<Arc<GlyphEdges>, Error> {
        if let Some(edges) = self.map.get(&key) {
            return Ok(edges.clone());
        }
        let built = build_glyph_edges(key, self.fonts.as_deref())?;
        let bytes = built.edges.len() * std::mem::size_of::<Line>() + 64;
        let rc = Arc::new(built);
        if bytes > self.cap {
            return Ok(rc);
        }
        while self.bytes + bytes > self.cap {
            let Some(old) = self.order.pop_front() else {
                break;
            };
            if let Some(evicted) = self.map.remove(&old) {
                self.bytes = self
                    .bytes
                    .saturating_sub(evicted.edges.len() * std::mem::size_of::<Line>() + 64);
            }
        }
        self.map.insert(key, rc.clone());
        self.order.push_back(key);
        self.bytes += bytes;
        Ok(rc)
    }
}

fn build_glyph_edges(key: GlyphKey, fonts: Option<&FontStore>) -> Result<GlyphEdges, Error> {
    let path = if key.glyph.0 >= FONT_GLYPH_BASE {
        let glyph = fonts.and_then(|f| f.get(key.glyph));
        let glyph = glyph.ok_or_else(|| Error::Invalid("glifo de fuente sin registrar".into()))?;
        PathData::clone(&glyph.outline)
    } else {
        font::outline(key.glyph)?
    };
    let Some(bbox) = path.bbox() else {
        return Ok(GlyphEdges {
            edges: Vec::new(),
            bbox: None,
        });
    };
    let linear = Matrix::new(
        f64::from_bits(key.a),
        f64::from_bits(key.b),
        f64::from_bits(key.c),
        f64::from_bits(key.d),
        0.0,
        0.0,
    );
    let device_bbox = bbox.transform_bbox(&linear);
    if !device_bbox.x0().is_finite()
        || !device_bbox.y0().is_finite()
        || !device_bbox.x1().is_finite()
        || !device_bbox.y1().is_finite()
        || device_bbox.x0().abs() > 1.0e9
        || device_bbox.y0().abs() > 1.0e9
        || device_bbox.x1().abs() > 1.0e9
        || device_bbox.y1().abs() > 1.0e9
    {
        return Ok(GlyphEdges {
            edges: Vec::new(),
            bbox: Some(device_bbox),
        });
    }
    let region = Region {
        x0: device_bbox.x0().floor() as i32 - 1,
        y0: device_bbox.y0().floor() as i32 - 1,
        x1: device_bbox.x1().ceil() as i32 + 1,
        y1: device_bbox.y1().ceil() as i32 + 1,
    };
    let mut store = PathStore::new();
    let pid = store.add(path);
    let path_ref = store.get(pid).expect("trazado recién añadido");
    let mut raw = Vec::new();
    flatten::flatten(path_ref, &linear, &region, &mut raw);
    let ox = region.x0 as f32;
    let oy = region.y0 as f32;
    let edges: Vec<Line> = raw
        .into_iter()
        .map(|l| Line {
            x0: l.x0 + ox,
            y0: l.y0 + oy,
            x1: l.x1 + ox,
            y1: l.y1 + oy,
        })
        .collect();
    Ok(GlyphEdges {
        edges,
        bbox: Some(device_bbox),
    })
}

/// Emite las aristas de un glifo ya trasladado, recortadas a `region`.
pub(super) fn emit_translated(
    cached: &GlyphEdges,
    tx: f64,
    ty: f64,
    region: &Region,
    out: &mut Vec<Line>,
) {
    out.clear();
    emit_translated_into(cached, tx, ty, region, out);
}

pub(super) fn emit_translated_into(
    cached: &GlyphEdges,
    tx: f64,
    ty: f64,
    region: &Region,
    out: &mut Vec<Line>,
) {
    for edge in &cached.edges {
        let p0 = Point::new(f64::from(edge.x0) + tx, f64::from(edge.y0) + ty);
        let p1 = Point::new(f64::from(edge.x1) + tx, f64::from(edge.y1) + ty);
        flatten::emit_clipped(p0, p1, region, out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_glyph_cache_keeps_what_it_builds() {
        let id = crate::content::text::code_tables(false).glyphs[usize::from(b'g')];
        let key = GlyphKey::new(GlyphId(id), &Matrix::new(3.0, 1.0, -1.0, 3.0, 0.0, 0.0));
        let mut cache = GlyphCache::default();
        let first = cache.get(key).unwrap();
        assert!(!first.edges.is_empty());
        assert!(Arc::ptr_eq(&first, &cache.get(key).unwrap()));
    }
}
