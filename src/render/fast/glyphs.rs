//! Caché de glifos aplanados por glifo y parte lineal de la matriz.
//!
//! Las aristas se guardan relativas al origen del glifo en `f32`; cada uso solo
//! suma la traslación en `f64`, recorta a su región y emite los tramos.

use super::flatten::{self, Line, Region};
use crate::error::Error;
use crate::font;
use crate::geom::{Matrix, Point, Rect};
use crate::scene::{GlyphId, PathStore, Scene};
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

/// Caja envolvente de cada glifo usado en la escena.
pub(super) struct GlyphBBoxes {
    dense: Vec<Option<Rect>>,
    sparse: Option<HashMap<GlyphId, Option<Rect>>>,
}

impl GlyphBBoxes {
    pub fn from_scene(scene: &Scene) -> Result<Self, Error> {
        let max_id = scene
            .glyphs
            .iter()
            .map(|g| g.glyph.0 as usize)
            .max()
            .unwrap_or(0);
        if max_id <= 200_000 {
            let mut dense: Vec<Option<Rect>> = vec![None; max_id + 1];
            let mut seen = vec![false; max_id + 1];
            for item in &scene.glyphs {
                let idx = item.glyph.0 as usize;
                if !seen[idx] {
                    seen[idx] = true;
                    let path = font::outline(item.glyph)?;
                    dense[idx] = path.bbox();
                }
            }
            Ok(Self {
                dense,
                sparse: None,
            })
        } else {
            let mut sparse: HashMap<GlyphId, Option<Rect>> = HashMap::new();
            for item in &scene.glyphs {
                if let std::collections::hash_map::Entry::Vacant(entry) = sparse.entry(item.glyph) {
                    let path = font::outline(item.glyph)?;
                    entry.insert(path.bbox());
                }
            }
            Ok(Self {
                dense: Vec::new(),
                sparse: Some(sparse),
            })
        }
    }

    pub fn get(&self, glyph: GlyphId) -> Option<Rect> {
        match &self.sparse {
            Some(map) => map.get(&glyph).copied().flatten(),
            None => self.dense.get(glyph.0 as usize).copied().flatten(),
        }
    }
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

#[derive(Default)]
pub(super) struct GlyphCache {
    map: HashMap<GlyphKey, Arc<GlyphEdges>>,
    order: VecDeque<GlyphKey>,
    bytes: usize,
    cap: usize,
}

/// Tope de memoria por hilo para la caché de glifos.
const GLYPH_CACHE_BYTES: usize = 8 * 1024 * 1024;

impl GlyphCache {
    pub fn new() -> Self {
        Self {
            map: HashMap::new(),
            order: VecDeque::new(),
            bytes: 0,
            cap: GLYPH_CACHE_BYTES,
        }
    }

    pub fn get(&mut self, key: GlyphKey) -> Result<Arc<GlyphEdges>, Error> {
        if let Some(edges) = self.map.get(&key) {
            return Ok(edges.clone());
        }
        let built = build_glyph_edges(key)?;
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

fn build_glyph_edges(key: GlyphKey) -> Result<GlyphEdges, Error> {
    let path = font::outline(key.glyph)?;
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
