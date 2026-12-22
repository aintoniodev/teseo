//! Mallas de sombreado tipo 5: reparto de triángulos por banda y rasterizado
//! con 8×8 submuestras por píxel.

mod accel;
mod geometry;
mod program;
#[cfg(test)]
mod tests;
mod tiles;
mod vertex_cache;

use super::band::BandWorker;
use super::canvas::intersect;
use super::flatten::Region;
use super::mask::MaskData;
use super::plan::matrix_bits;
use crate::error::Error;
use crate::geom::{Matrix, Point, Rect};
use crate::pool;
use crate::scene::{Blend, Op, Scene, ShadingId, State};
use crate::shading::{MeshVertex, ShadingKind, VertexSource};
use std::sync::Arc;

use crate::image::Image;
use crate::view::View;

/// Si la página es solo de mallas, la dibuja con el búfer de visibilidad.
pub(super) fn try_render(scene: &Scene, view: &View) -> Result<Option<Image>, Error> {
    match accel::recognize(scene, view)? {
        Some(mesh) => mesh.render(scene, view).map(|(image, _)| Some(image)),
        None => Ok(None),
    }
}

/// Malla reconocida en un tramo de las operaciones de la raíz.
pub(super) struct Mesh(accel::MeshAccel);

/// Lo que hay bajo la malla, descrito sin mirar el dibujo: la página
/// transparente, un fondo opaco de un solo color, o cualquier dibujo (solo si
/// la malla es toda de mezcla normal).
#[derive(Clone, Copy)]
pub(super) enum Under<'a> {
    Clear,
    Solid([f32; 3]),
    /// Rectángulos opacos de un mismo color sobre la página transparente, ya
    /// dibujados en la imagen: la cobertura de cada píxel sale de ella.
    Tone([f32; 3], &'a Image),
    Over(&'a Image),
}

/// Menor distancia al blanco del canal que fija la cobertura de un tono.
const MIN_TONE_GAP: f32 = 64.0;

/// Holgura de la cobertura por el redondeo del tono a ocho bits (medio nivel
/// de `MIN_TONE_GAP`).
const EDGE_COVER: f32 = 0.5 / MIN_TONE_GAP + 1e-4;

/// Cobertura de cada píxel de `image`, dibujada con `tone` sobre blanco.
/// `None` si el tono es tan claro que no la distingue del papel.
fn tone_cover(tone: [f32; 3], image: &Image) -> Option<Vec<f32>> {
    let gaps = tone.map(|c| 255.0 - c * 255.0);
    let (channel, gap) = (0..3)
        .map(|ch| (ch, gaps[ch]))
        .max_by(|a, b| a.1.total_cmp(&b.1))?;
    (gap >= MIN_TONE_GAP).then(|| {
        let pixels = image.rgb.as_chunks::<3>().0;
        pixels
            .iter()
            .map(|p| ((255.0 - f32::from(p[channel])) / gap).clamp(0.0, 1.0))
            .collect()
    })
}

impl Mesh {
    /// Dibuja el tramo sobre lo de debajo; `None` si no se sabe componer y
    /// hay que seguir por el camino general.
    ///
    /// Sobre un fondo liso la malla se dibuja con él opaco. Sobre un dibujo
    /// cualquiera solo se compone si toda la mezcla es normal: entonces el
    /// resultado es afín en lo de debajo, y dos dibujos de la malla (sobre
    /// negro y sobre blanco) dan su color y su opacidad en cada píxel.
    pub(super) fn render(
        &mut self,
        scene: &Scene,
        view: &View,
        under: Under,
    ) -> Result<Option<Image>, Error> {
        let normal = self.0.is_normal();
        let affine = normal || self.0.single_shade();
        let mut draw = |color: Option<[f32; 3]>| {
            self.0.set_backdrop(color);
            self.0.render(scene, view).map(|(image, _)| image)
        };
        Ok(Some(match under {
            Under::Clear => draw(None)?,
            Under::Solid(color) => draw(Some(color))?,
            Under::Tone(color, image) => {
                let Some(cover) = tone_cover(color, image) else {
                    return Ok(None);
                };
                // Con un solo tono, el resultado es afín en la cobertura de lo
                // de debajo si se mezcla una sola vez (o siempre en modo
                // normal): se interpola entre el dibujo sin fondo y el dibujo
                // con el tono opaco. Con dos mezclas seguidas deja de serlo, y
                // solo valen los píxeles cubiertos del todo o nada.
                if !affine
                    && cover
                        .iter()
                        .any(|&t| t > EDGE_COVER && t < 1.0 - EDGE_COVER)
                {
                    return Ok(None);
                }
                let mut out = draw(None)?;
                let solid = draw(Some(color))?;
                let pixels = out.rgb.as_chunks_mut::<3>().0.iter_mut();
                for ((clear, full), t) in pixels.zip(solid.rgb.as_chunks::<3>().0).zip(cover) {
                    for ch in 0..3 {
                        let c = f32::from(clear[ch]);
                        clear[ch] = (c + (f32::from(full[ch]) - c) * t)
                            .round()
                            .clamp(0.0, 255.0) as u8;
                    }
                }
                out
            }
            Under::Over(image) => {
                if !normal {
                    return Ok(None);
                }
                let mut black = draw(Some([0.0; 3]))?;
                let white = draw(Some([1.0; 3]))?;
                let pixels = black.rgb.iter_mut().zip(&white.rgb).zip(&image.rgb);
                for ((out, &w), &behind) in pixels {
                    // negro = a·c; blanco = a·c + (1−a)·255.
                    let clear = f32::from(w) - f32::from(*out);
                    let mixed = f32::from(*out) + clear * f32::from(behind) / 255.0;
                    *out = mixed.round().clamp(0.0, 255.0) as u8;
                }
                black
            }
        }))
    }
}

/// Como `try_render`, pero solo reconoce; el dibujo va después.
pub(super) fn recognize_ops(scene: &Scene, ops: &[Op], view: &View) -> Result<Option<Mesh>, Error> {
    Ok(accel::recognize_ops(scene, ops, view)?.map(Mesh))
}

pub use accel::MeshTimings;

/// Igual que el camino rápido, y además devuelve los tiempos por fase.
/// Devuelve `None` si la escena no se reconoce como solo de mallas.
pub fn render_timed(
    scene: &Scene,
    view: &View,
    times: &mut MeshTimings,
) -> Result<Option<Image>, Error> {
    match accel::recognize(scene, view)? {
        Some(mesh) => {
            let (image, collected) = mesh.render(scene, view)?;
            *times = collected;
            Ok(Some(image))
        }
        None => Ok(None),
    }
}

/// Submuestras por lado de cada píxel de la malla.
const MESH_SS: i64 = 8;
const MESH_SAMPLES: usize = (MESH_SS * MESH_SS) as usize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct MeshKey {
    pub shading: ShadingId,
    pub device: [u64; 6],
}

pub(super) struct MeshPartition {
    /// Índices de triángulo por banda, en orden creciente.
    pub bands: Vec<Vec<u32>>,
    /// Posiciones de los vértices ya llevadas al dispositivo.
    pub device: Vec<[f32; 2]>,
}

/// Comprueba las mallas de la escena como hace el modo exacto al preparar.
pub(super) fn validate_scene(scene: &Scene) -> Result<(), Error> {
    for shade in &scene.shadings {
        if let ShadingKind::LatticeMesh {
            columns,
            rows,
            vertices,
        } = &shade.kind
        {
            if *columns < 2 || *rows < 2 {
                return Err(Error::Invalid(
                    "la malla necesita al menos dos filas y dos columnas".into(),
                ));
            }
            let cols = *columns as usize;
            let row_count = *rows as usize;
            let expected = cols
                .checked_mul(row_count)
                .ok_or_else(|| Error::Invalid("dimensiones de malla desbordadas".into()))?;
            if vertices.len() != expected {
                return Err(Error::Invalid(
                    "el número de vértices no coincide con columns × rows".into(),
                ));
            }
        }
    }
    Ok(())
}

fn transform_xy(m: &Matrix, v: &MeshVertex) -> (f64, f64) {
    let x = f64::from(v.x);
    let y = f64::from(v.y);
    (m.a * x + m.c * y + m.e, m.b * x + m.d * y + m.f)
}

#[allow(clippy::too_many_arguments)]
fn build_partition<V: VertexSource + ?Sized>(
    vertices: &V,
    cols: usize,
    rows: usize,
    m: &Matrix,
    width: u32,
    height: u32,
    band_height: usize,
    band_count: usize,
) -> Result<MeshPartition, Error> {
    let nv = vertices.vertex_count();
    let dev_parts = pool::parallel_map(nv.div_ceil(65_536), |chunk| {
        let start = chunk * 65_536;
        let end = (start + 65_536).min(nv);
        let mut out = Vec::with_capacity(end - start);
        for i in start..end {
            let (x, y) = transform_xy(m, &vertices.vertex(i));
            out.push([x as f32, y as f32]);
        }
        out
    });
    let mut device: Vec<[f32; 2]> = Vec::with_capacity(nv);
    for part in dev_parts {
        device.extend_from_slice(&part);
    }
    let cells_x = cols - 1;
    let cells_y = rows - 1;
    let cells = cells_x
        .checked_mul(cells_y)
        .ok_or_else(|| Error::Invalid("dimensiones de malla desbordadas".into()))?;
    let triangles = cells
        .checked_mul(2)
        .ok_or_else(|| Error::Invalid("dimensiones de malla desbordadas".into()))?;
    if triangles > u32::MAX as usize {
        return Err(Error::Invalid("demasiados triángulos en la malla".into()));
    }
    const CHUNK: usize = 65_536;
    let chunks = triangles.div_ceil(CHUNK);
    let bh = band_height.max(1);
    let parts = pool::parallel_map(chunks, |chunk| {
        let start = chunk * CHUNK;
        let end = (start + CHUNK).min(triangles);
        let mut out: Vec<(u32, u32)> = Vec::new();
        for t in start..end {
            let cell = t / 2;
            let second = t & 1 != 0;
            let cy = cell / cells_x;
            let cx = cell % cells_x;
            let row0 = cy * cols;
            let row1 = row0 + cols;
            let i00 = row0 + cx;
            let i10 = i00 + 1;
            let i01 = row1 + cx;
            let i11 = i01 + 1;
            let (ia, ib, ic) = if second {
                (i01, i10, i11)
            } else {
                (i00, i01, i10)
            };
            let (ax, ay) = (f64::from(device[ia][0]), f64::from(device[ia][1]));
            let (bx, by) = (f64::from(device[ib][0]), f64::from(device[ib][1]));
            let (cx_, cy_) = (f64::from(device[ic][0]), f64::from(device[ic][1]));
            if !(ax.is_finite()
                && ay.is_finite()
                && bx.is_finite()
                && by.is_finite()
                && cx_.is_finite()
                && cy_.is_finite())
            {
                continue;
            }
            let min_x = ax.min(bx).min(cx_);
            let max_x = ax.max(bx).max(cx_);
            let min_y = ay.min(by).min(cy_);
            let max_y = ay.max(by).max(cy_);
            if max_x < 0.0 || min_x >= width as f64 || max_y < 0.0 || min_y >= height as f64 {
                continue;
            }
            let y0 = min_y.floor().clamp(0.0, (height - 1) as f64) as usize;
            let y1 = max_y.floor().clamp(0.0, (height - 1) as f64) as usize;
            let b0 = (y0 / bh).min(band_count.saturating_sub(1));
            let b1 = (y1 / bh).min(band_count.saturating_sub(1));
            for band in b0..=b1 {
                out.push((band as u32, t as u32));
            }
        }
        out
    });
    let mut bands: Vec<Vec<u32>> = vec![Vec::new(); band_count];
    for part in parts {
        for (band, tri) in part {
            bands[band as usize].push(tri);
        }
    }
    Ok(MeshPartition { bands, device })
}

impl BandWorker<'_> {
    fn mesh_partition(
        &mut self,
        shading_id: ShadingId,
        op_to_device: &Matrix,
    ) -> Result<Arc<MeshPartition>, Error> {
        let key = MeshKey {
            shading: shading_id,
            device: matrix_bits(op_to_device),
        };
        let mut cache = self.plan.mesh_cache.lock().unwrap();
        if let Some(p) = cache.get(&key) {
            return Ok(p.clone());
        }
        let shade = &self.scene.shadings[shading_id.index()];
        let ShadingKind::LatticeMesh {
            columns,
            rows,
            vertices,
        } = &shade.kind
        else {
            return Err(Error::Invalid("sombreado no es malla".into()));
        };
        let band_count = self.plan.bands.len();
        let partition = build_partition(
            vertices,
            *columns as usize,
            *rows as usize,
            op_to_device,
            self.width as u32,
            self.height as u32,
            self.plan.band_height,
            band_count,
        )?;
        let partition = Arc::new(partition);
        cache.insert(key, partition.clone());
        Ok(partition)
    }

    pub(super) fn draw_mesh(
        &mut self,
        shading_id: ShadingId,
        op_to_device: Matrix,
        state: &State,
        clip: &ClipMask,
        mask: Option<&Arc<MaskData>>,
        hint: Option<Region>,
    ) -> Result<(), Error> {
        let scene = self.scene;
        let shade = &scene.shadings[shading_id.index()];
        let ShadingKind::LatticeMesh {
            columns, vertices, ..
        } = &shade.kind
        else {
            return Ok(());
        };
        let shading_bbox = shade.bbox;
        let partition = self.mesh_partition(shading_id, &op_to_device)?;
        let band_index = (self.band_top as usize) / self.plan.band_height.max(1);
        let Some(triangle_list) = partition.bands.get(band_index) else {
            return Ok(());
        };
        let width = self.width;
        let band_h = self.band_h;
        let band_top = self.band_top;
        let n_samples = width * band_h * MESH_SAMPLES;
        if self.st.mesh_colors.len() < n_samples {
            self.st.mesh_colors.resize(n_samples, [0.0; 3]);
        }
        self.st.mesh_cover.clear();
        self.st.mesh_cover.resize(n_samples, 0);
        rasterize_band(
            vertices,
            &partition.device,
            *columns as usize,
            &op_to_device,
            shading_bbox,
            triangle_list,
            width,
            band_top,
            band_h,
            &mut self.st.mesh_colors,
            &mut self.st.mesh_cover,
        );
        self.composite_mesh(
            width,
            band_h,
            band_top,
            state.fill_alpha,
            state.blend,
            clip,
            mask,
            hint,
        );
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn composite_mesh(
        &mut self,
        width: usize,
        _band_h: usize,
        band_top: i32,
        alpha_base: f32,
        blend: Blend,
        clip: &ClipMask,
        mask: Option<&Arc<MaskData>>,
        hint: Option<Region>,
    ) {
        let layer_rect = self.st.stack.last().map(|l| l.rect).unwrap_or(Region {
            x0: 0,
            y0: 0,
            x1: 0,
            y1: 0,
        });
        let mut region = intersect(self.band_region, layer_rect);
        if let Some(h) = hint {
            region = intersect(region, h);
        }
        let Some(cb) = clip.bounds(self.band_region) else {
            return;
        };
        region = intersect(region, cb);
        if region.is_empty() {
            return;
        }
        let cover = &self.st.mesh_cover;
        let colors = &self.st.mesh_colors;
        let layer = self.st.stack.last_mut().expect("capa");
        for row_abs in region.y0..region.y1 {
            let row_rel = (row_abs - band_top) as usize;
            for col in region.x0..region.x1 {
                let pix = row_rel * width + col as usize;
                let base = pix * MESH_SAMPLES;
                let mut sum = [0.0f32; 3];
                let mut count = 0u32;
                for s in 0..MESH_SAMPLES {
                    if cover[base + s] != 0 {
                        let c = colors[base + s];
                        sum[0] += c[0];
                        sum[1] += c[1];
                        sum[2] += c[2];
                        count += 1;
                    }
                }
                if count == 0 {
                    continue;
                }
                let inv = 1.0 / count as f32;
                let color = [sum[0] * inv, sum[1] * inv, sum[2] * inv];
                let coverage = count as f32 / MESH_SAMPLES as f32;
                let clip_a = clip.alpha_at(col, row_abs, band_top, width);
                if clip_a <= 0.0 {
                    continue;
                }
                let mask_a = mask.map_or(1.0, |m| m.at(col, row_abs));
                let alpha = coverage * alpha_base * clip_a * mask_a;
                if alpha > 0.0 {
                    layer.composite(col, row_abs, color, alpha, blend);
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn rasterize_band<V: VertexSource + ?Sized>(
    vertices: &V,
    device: &[[f32; 2]],
    cols: usize,
    _m: &Matrix,
    shading_bbox: Option<Rect>,
    triangle_list: &[u32],
    width: usize,
    band_top: i32,
    band_h: usize,
    colors: &mut [[f32; 3]],
    cover: &mut [u8],
) {
    let cells_x = cols - 1;
    let ss = MESH_SS;
    let band_qy0 = ss * band_top as i64;
    let band_qy1 = ss * (band_top + band_h as i32) as i64 - 1;
    let max_qx = ss * width as i64 - 1;
    let inv_ss = 1.0 / ss as f64;
    for &tri in triangle_list {
        let cell = (tri / 2) as usize;
        let second = tri & 1 != 0;
        let cy = cell / cells_x;
        let cx = cell % cells_x;
        let row0 = cy * cols;
        let row1 = row0 + cols;
        let i00 = row0 + cx;
        let i10 = i00 + 1;
        let i01 = row1 + cx;
        let i11 = i01 + 1;
        let (ia, ib, ic) = if second {
            (i01, i10, i11)
        } else {
            (i00, i01, i10)
        };
        let (va, vb, vc) = (
            vertices.vertex(ia),
            vertices.vertex(ib),
            vertices.vertex(ic),
        );
        let (ax, ay) = (f64::from(device[ia][0]), f64::from(device[ia][1]));
        let (bx, by) = (f64::from(device[ib][0]), f64::from(device[ib][1]));
        let (cxp, cyp) = (f64::from(device[ic][0]), f64::from(device[ic][1]));
        let d = (bx - ax) * (cyp - ay) - (by - ay) * (cxp - ax);
        if d == 0.0 {
            continue;
        }
        let inv_d = 1.0 / d;
        let bbox_opt = shading_bbox;
        let min_x = ax.min(bx).min(cxp);
        let max_x = ax.max(bx).max(cxp);
        let min_y = ay.min(by).min(cyp);
        let max_y = ay.max(by).max(cyp);
        let qx0 = ((min_x * ss as f64 - 0.5 - 1e-9).ceil() as i64).max(0);
        let qx1 = ((max_x * ss as f64 - 0.5 + 1e-9).floor() as i64).min(max_qx);
        let qy0 = ((min_y * ss as f64 - 0.5 - 1e-9).ceil() as i64).max(band_qy0);
        let qy1 = ((max_y * ss as f64 - 0.5 + 1e-9).floor() as i64).min(band_qy1);
        if qx0 > qx1 || qy0 > qy1 {
            continue;
        }
        const INV255: f64 = 1.0 / 255.0;
        let r0 = f64::from(va.color[0]) * INV255;
        let g0 = f64::from(va.color[1]) * INV255;
        let b0 = f64::from(va.color[2]) * INV255;
        let r1 = f64::from(vb.color[0]) * INV255;
        let g1 = f64::from(vb.color[1]) * INV255;
        let b1 = f64::from(vb.color[2]) * INV255;
        let r2 = f64::from(vc.color[0]) * INV255;
        let g2 = f64::from(vc.color[1]) * INV255;
        let b2 = f64::from(vc.color[2]) * INV255;
        let k0 = bx * cyp - by * cxp;
        let ax0 = by - cyp;
        let ay0 = cxp - bx;
        let k1 = cxp * ay - cyp * ax;
        let ax1 = cyp - ay;
        let ay1 = ax - cxp;
        let k2 = ax * by - ay * bx;
        let ax2 = ay - by;
        let ay2 = bx - ax;
        let dx0 = ax0 * inv_ss;
        let dx1 = ax1 * inv_ss;
        let dx2 = ax2 * inv_ss;
        let positive = d > 0.0;
        for qy in qy0..=qy1 {
            let y = (qy as f64 + 0.5) * inv_ss;
            let row_base0 = k0 + y * ay0;
            let row_base1 = k1 + y * ay1;
            let row_base2 = k2 + y * ay2;
            let x_first = (qx0 as f64 + 0.5) * inv_ss;
            let mut l0 = row_base0 + x_first * ax0;
            let mut l1 = row_base1 + x_first * ax1;
            let mut l2 = row_base2 + x_first * ax2;
            let row_rel = (qy / ss - band_top as i64) as usize;
            let sy = (qy % ss) as usize;
            if row_rel >= band_h {
                continue;
            }
            for qx in qx0..=qx1 {
                let inside = if positive {
                    l0 >= 0.0 && l1 >= 0.0 && l2 >= 0.0
                } else {
                    l0 <= 0.0 && l1 <= 0.0 && l2 <= 0.0
                };
                if inside {
                    let mut valid = true;
                    if let Some(bbox) = bbox_opt {
                        let w0 = l0 * inv_d;
                        let w1 = l1 * inv_d;
                        let w2 = l2 * inv_d;
                        let sx = w0 * f64::from(va.x) + w1 * f64::from(vb.x) + w2 * f64::from(vc.x);
                        let sy_ =
                            w0 * f64::from(va.y) + w1 * f64::from(vb.y) + w2 * f64::from(vc.y);
                        valid = bbox.contains(Point::new(sx, sy_));
                    }
                    if valid {
                        let col = (qx / ss) as usize;
                        let sx = (qx % ss) as usize;
                        let pix = row_rel * width + col;
                        let si = pix * MESH_SAMPLES + sy * ss as usize + sx;
                        cover[si] = 1;
                        colors[si] = [
                            (((l0 * r0 + l1 * r1 + l2 * r2) * inv_d) as f32).clamp(0.0, 1.0),
                            (((l0 * g0 + l1 * g1 + l2 * g2) * inv_d) as f32).clamp(0.0, 1.0),
                            (((l0 * b0 + l1 * b1 + l2 * b2) * inv_d) as f32).clamp(0.0, 1.0),
                        ];
                    }
                }
                l0 += dx0;
                l1 += dx1;
                l2 += dx2;
            }
        }
    }
}

use super::clip::ClipMask;
