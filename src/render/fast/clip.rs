//! Recortes del camino rápido: cadenas resueltas una vez por banda y
//! cobertura exacta cuando el borde no cae en píxeles enteros.

use super::band::BandWorker;
use super::canvas::intersect;
use super::flatten::{self, Line, Region};
use crate::error::Error;
use crate::geom::{Matrix, Point, Rect};
use crate::scene::{Clip, ClipId, FillRule, PathId, Scene, State};
use std::sync::Arc;

/// Sin recorte.
pub(super) const CLIP_NONE: u32 = u32::MAX;
/// Cadena de recorte vacía: no se dibuja nada.
pub(super) const CLIP_EMPTY: u32 = u32::MAX - 1;

/// Forma de un recorte ya llevada al espacio de píxeles.
#[derive(Debug, Clone, Copy)]
pub(super) enum ClipSource {
    Path(PathId),
    Rect(Rect),
}

/// Un eslabón de recorte con su matriz al dispositivo.
#[derive(Debug, Clone, Copy)]
pub(super) struct ResolvedClip {
    pub source: ClipSource,
    pub to_device: Matrix,
    pub rule: FillRule,
}

/// Eslabón dentro del plan, encadenado hacia el padre.
#[derive(Debug, Clone, Copy)]
pub(super) struct ClipLink {
    pub parent: u32,
    pub clip: ResolvedClip,
    pub bounds: Rect,
}

/// Máscara de recorte de una banda.
#[derive(Clone)]
pub(super) enum ClipMask {
    Full,
    Empty,
    /// Rectángulo alineado con los ejes en píxeles enteros.
    Rect(Region),
    /// Cobertura por píxel de la banda completa, con sus límites.
    Mask {
        bounds: Region,
        cov: Arc<Vec<f32>>,
    },
}

impl ClipMask {
    pub fn is_empty(&self) -> bool {
        match self {
            ClipMask::Empty => true,
            ClipMask::Rect(r) => r.is_empty(),
            _ => false,
        }
    }

    pub fn bounds(&self, band: Region) -> Option<Region> {
        let r = match self {
            ClipMask::Full => band,
            ClipMask::Empty => return None,
            ClipMask::Rect(r) => intersect(*r, band),
            ClipMask::Mask { bounds, .. } => intersect(*bounds, band),
        };
        if r.is_empty() { None } else { Some(r) }
    }

    #[inline]
    pub fn alpha_at(&self, x: i32, row_abs: i32, band_top: i32, width: usize) -> f32 {
        match self {
            ClipMask::Full => 1.0,
            ClipMask::Empty => 0.0,
            ClipMask::Rect(r) => {
                if x >= r.x0 && x < r.x1 && row_abs >= r.y0 && row_abs < r.y1 {
                    1.0
                } else {
                    0.0
                }
            }
            ClipMask::Mask { bounds, cov } => {
                if x < bounds.x0 || x >= bounds.x1 || row_abs < bounds.y0 || row_abs >= bounds.y1 {
                    return 0.0;
                }
                let col = x as usize;
                let row = (row_abs - band_top) as usize;
                cov[row * width + col]
            }
        }
    }
}

/// Traza las aristas de un rectángulo transformado y las recorta a `region`.
pub(super) fn flatten_rect_edges(rect: &Rect, m: &Matrix, region: &Region, out: &mut Vec<Line>) {
    out.clear();
    let corners = [
        Point::new(rect.x0(), rect.y0()),
        Point::new(rect.x1(), rect.y0()),
        Point::new(rect.x1(), rect.y1()),
        Point::new(rect.x0(), rect.y1()),
    ];
    let p: Vec<Point> = corners.iter().map(|&c| m.apply(c)).collect();
    for i in 0..4 {
        flatten::emit_clipped(p[i], p[(i + 1) % 4], region, out);
    }
}

fn matrix_axis_aligned(m: &Matrix) -> bool {
    (m.b == 0.0 && m.c == 0.0) || (m.a == 0.0 && m.d == 0.0)
}

fn rect_of_path(scene: &Scene, path_id: PathId) -> Option<Rect> {
    let path = scene.paths.get(path_id)?;
    let mut points = Vec::with_capacity(5);
    let mut moves = 0usize;
    for seg in path.segments() {
        match seg {
            crate::scene::Segment::Move(p) => {
                moves += 1;
                points.push(p);
            }
            crate::scene::Segment::Line(p) => points.push(p),
            crate::scene::Segment::Close => {}
            crate::scene::Segment::Cubic(..) => return None,
        }
    }
    if moves != 1 || points.len() != 4 {
        return None;
    }
    let mut xs = [points[0].x; 4];
    let mut ys = [points[0].y; 4];
    for (i, p) in points.iter().enumerate() {
        xs[i] = p.x;
        ys[i] = p.y;
    }
    let min_x = xs.iter().copied().fold(f64::INFINITY, f64::min);
    let max_x = xs.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let min_y = ys.iter().copied().fold(f64::INFINITY, f64::min);
    let max_y = ys.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    if !(min_x < max_x && min_y < max_y) {
        return None;
    }
    for i in 0..4 {
        let a = points[i];
        let b = points[(i + 1) % 4];
        if a.x != b.x && a.y != b.y {
            return None;
        }
    }
    for (x, y) in [
        (min_x, min_y),
        (max_x, min_y),
        (max_x, max_y),
        (min_x, max_y),
    ] {
        if !points.iter().any(|p| p.x == x && p.y == y) {
            return None;
        }
    }
    Some(Rect::new(min_x, min_y, max_x, max_y))
}

/// Rectángulo de dispositivo alineado con los ejes en píxeles enteros.
fn integer_rect(rc: &ResolvedClip, scene: &Scene, width: u32, height: u32) -> Option<Region> {
    if !matrix_axis_aligned(&rc.to_device) {
        return None;
    }
    let rect = match rc.source {
        ClipSource::Rect(r) => r,
        ClipSource::Path(p) => rect_of_path(scene, p)?,
    };
    let dev = rect.transform_bbox(&rc.to_device);
    let coords = [dev.x0(), dev.y0(), dev.x1(), dev.y1()];
    if coords
        .iter()
        .any(|v| !v.is_finite() || v.fract() != 0.0 || v.abs() > 1.0e9)
    {
        return None;
    }
    let x0 = dev.x0().clamp(0.0, width as f64) as i32;
    let y0 = dev.y0().clamp(0.0, height as f64) as i32;
    let x1 = dev.x1().clamp(0.0, width as f64) as i32;
    let y1 = dev.y1().clamp(0.0, height as f64) as i32;
    Some(Region { x0, y0, x1, y1 })
}

/// Añade los recortes del estado a `out`; falso si la cadena queda vacía.
pub(super) fn append_state_clips(
    scene: &Scene,
    state: &State,
    node_to_device: &Matrix,
    out: &mut Vec<ResolvedClip>,
) -> bool {
    let mut current = state.clip;
    let mut chain: Vec<ClipId> = Vec::new();
    while let Some(cid) = current {
        let Some(clip) = scene.clips.get(cid.index()) else {
            return false;
        };
        chain.push(cid);
        current = clip.parent;
    }
    chain.reverse();
    for cid in chain {
        let Clip {
            path,
            to_node,
            rule,
            ..
        } = scene.clips[cid.index()];
        if to_node.invert().is_none() {
            return false;
        }
        out.push(ResolvedClip {
            source: ClipSource::Path(path),
            to_device: to_node.then(*node_to_device),
            rule,
        });
    }
    true
}

impl BandWorker<'_> {
    pub(super) fn clip_mask_plan(&mut self, clip_id: u32) -> Result<ClipMask, Error> {
        if clip_id == CLIP_NONE {
            return Ok(ClipMask::Full);
        }
        if clip_id == CLIP_EMPTY {
            return Ok(ClipMask::Empty);
        }
        if let Some((_, mask)) = self.st.clip_cache.iter().find(|(id, _)| *id == clip_id) {
            return Ok(mask.clone());
        }
        let mut clips = Vec::new();
        let mut current = clip_id;
        while current != CLIP_NONE && current != CLIP_EMPTY {
            let Some(link) = self.plan.clip_links.get(current as usize) else {
                break;
            };
            clips.push(link.clip);
            current = link.parent;
        }
        let mask = if current == CLIP_EMPTY {
            ClipMask::Empty
        } else {
            self.compute_clip_mask(&clips)?
        };
        if self.st.clip_cache.len() >= 8 {
            self.st.clip_cache.remove(0);
        }
        self.st.clip_cache.push((clip_id, mask.clone()));
        Ok(mask)
    }

    pub(super) fn clip_mask_direct(&mut self, clips: &[ResolvedClip]) -> Result<ClipMask, Error> {
        if clips.is_empty() {
            return Ok(ClipMask::Full);
        }
        self.compute_clip_mask(clips)
    }

    fn compute_clip_mask(&mut self, clips: &[ResolvedClip]) -> Result<ClipMask, Error> {
        let band = self.band_region;
        let width = self.width;
        let band_top = self.band_top;
        let band_h = self.band_h;
        let height = self.height;
        let mut region = band;
        let mut dense: Option<Arc<Vec<f32>>> = None;
        for rc in clips {
            if region.is_empty() {
                return Ok(ClipMask::Empty);
            }
            if let Some(rect) = integer_rect(rc, self.scene, self.width as u32, self.height as u32)
            {
                region = intersect(region, rect);
                continue;
            }
            match rc.source {
                ClipSource::Path(path) => {
                    let Some(data) = self.scene.paths.get(path) else {
                        return Err(Error::Invalid("trazado de recorte inexistente".into()));
                    };
                    flatten::flatten(data, &rc.to_device, &region, &mut self.st.lines);
                    self.st.rasterizer.fill(
                        &self.st.lines,
                        rc.rule,
                        &region,
                        &mut self.st.coverage,
                    );
                }
                ClipSource::Rect(rect) => {
                    flatten_rect_edges(&rect, &rc.to_device, &region, &mut self.st.lines);
                    self.st.rasterizer.fill(
                        &self.st.lines,
                        FillRule::NonZero,
                        &region,
                        &mut self.st.coverage,
                    );
                }
            }
            if self.st.coverage.is_empty() {
                return Ok(ClipMask::Empty);
            }
            let mut next = vec![0.0f32; width * band_h];
            let mut min_x = i32::MAX;
            let mut min_y = i32::MAX;
            let mut max_x = i32::MIN;
            let mut max_y = i32::MIN;
            for span in self.st.coverage.spans() {
                let row_abs = region.y0 + span.y as i32;
                if row_abs < band_top || row_abs >= band_top + band_h as i32 {
                    continue;
                }
                let row_rel = (row_abs - band_top) as usize;
                let col0 = region.x0 + span.x as i32;
                for i in 0..span.len {
                    let col = col0 + i as i32;
                    if col < 0 || col >= width as i32 {
                        continue;
                    }
                    let alpha = self.st.coverage.alpha_of(span, i) as f32 / 65535.0;
                    if alpha <= 0.0 {
                        continue;
                    }
                    let idx = row_rel * width + col as usize;
                    let value = match &dense {
                        Some(prev) => prev[idx] * alpha,
                        None => alpha,
                    };
                    if value > 0.0 {
                        next[idx] = value;
                        min_x = min_x.min(col);
                        max_x = max_x.max(col + 1);
                        min_y = min_y.min(row_abs);
                        max_y = max_y.max(row_abs + 1);
                    }
                }
            }
            if min_x > max_x || min_y > max_y {
                return Ok(ClipMask::Empty);
            }
            dense = Some(Arc::new(next));
            region = intersect(
                region,
                Region {
                    x0: min_x,
                    y0: min_y,
                    x1: max_x,
                    y1: max_y,
                },
            );
            let _ = height;
        }
        Ok(match dense {
            Some(cov) => ClipMask::Mask {
                bounds: region,
                cov,
            },
            None => {
                if region == band {
                    ClipMask::Full
                } else {
                    ClipMask::Rect(region)
                }
            }
        })
    }
}
