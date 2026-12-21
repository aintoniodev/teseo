//! Máscaras de luminosidad por banda, calculadas solo en la región visible
//! que las usa y guardadas para operaciones seguidas de la misma banda.

use super::band::BandWorker;
use super::canvas::{Layer, intersect};
use super::flatten::Region;
use super::plan::matrix_bits;
use crate::error::Error;
use crate::geom::Matrix;
use crate::scene::{NodeId, SoftMask};
use crate::soft_mask::MaskParams;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct MaskKey {
    pub node: NodeId,
    pub device: [u64; 6],
    pub in_cell: bool,
    /// Dirección de los `MaskParams` de la escena (0 sin ellos).
    pub params: usize,
}

/// Valores de luminosidad en el rectángulo donde se calcularon.
pub(super) struct MaskData {
    pub rect: Region,
    values: Vec<f32>,
    /// Valor fuera de `rect`; no es 0 con `/BC` o `/TR`.
    outside: f32,
}

impl MaskData {
    #[inline]
    pub fn at(&self, col: i32, row_abs: i32) -> f32 {
        if col < self.rect.x0
            || col >= self.rect.x1
            || row_abs < self.rect.y0
            || row_abs >= self.rect.y1
        {
            return self.outside;
        }
        let w = (self.rect.x1 - self.rect.x0) as usize;
        let idx = ((row_abs - self.rect.y0) as usize) * w + (col - self.rect.x0) as usize;
        self.values[idx]
    }

    fn contains_rect(&self, rect: &Region) -> bool {
        rect.x0 >= self.rect.x0
            && rect.y0 >= self.rect.y0
            && rect.x1 <= self.rect.x1
            && rect.y1 <= self.rect.y1
    }
}

impl BandWorker<'_> {
    /// Renderiza el nodo de máscara en una capa aislada sobre `needed` y
    /// devuelve su luminosidad multiplicadora.
    pub(super) fn mask_values(
        &mut self,
        mask: &SoftMask,
        node_to_device: &Matrix,
        in_cell: bool,
        depth: usize,
        needed: Region,
    ) -> Result<Arc<MaskData>, Error> {
        let needed = intersect(needed, self.band_region);
        let node = mask.node;
        let params = mask.params.as_deref();
        let outside = params.map_or(0.0, |p| p.outside());
        if needed.is_empty() || mask.to_node.invert().is_none() {
            // Sin nada que dibujar: la máscara es constante.
            return Ok(Arc::new(MaskData {
                rect: Region {
                    x1: needed.x0,
                    ..needed
                },
                values: Vec::new(),
                outside,
            }));
        }
        let to_device = mask.to_node.then(*node_to_device);
        let key = MaskKey {
            node,
            device: matrix_bits(&to_device),
            in_cell,
            params: params.map_or(0, |p| std::ptr::from_ref(p).addr()),
        };
        if let Some((_, data)) = self.st.mask_cache.iter().find(|(k, _)| *k == key)
            && data.contains_rect(&needed)
        {
            return Ok(data.clone());
        }
        let scene = self.scene;
        let mask_node = scene
            .nodes
            .get(node.index())
            .ok_or_else(|| Error::Invalid("nodo de máscara inexistente".into()))?;
        if let Some(group) = mask_node.group
            && group.knockout
        {
            return Err(Error::Unsupported("grupo knockout".into()));
        }
        let base_len = self.st.stack.len();
        let mut layer = self.st.free.pop().unwrap_or_default();
        layer.init_isolated(needed);
        let isolated = mask_node.group.is_some_and(|g| g.isolated);
        if let Some([r, g, b]) = params.and_then(|p| p.seed(isolated)) {
            for pixel in layer.rgba.chunks_exact_mut(4) {
                pixel.copy_from_slice(&[r, g, b, 1.0]);
            }
        }
        self.st.stack.push(layer);
        let res = self.render_node_direct(node, to_device, &[], in_cell, depth + 1, false);
        if let Err(e) = res {
            while self.st.stack.len() > base_len {
                let l = self.st.stack.pop().expect("capa temporal");
                self.st.free.push(l);
            }
            return Err(e);
        }
        let layer = self.st.stack.pop().expect("capa de máscara");
        let values = mask_from_layer(&layer, needed, params);
        self.st.free.push(layer);
        let data = Arc::new(MaskData {
            rect: needed,
            values,
            outside,
        });
        if let Some(index) = self.st.mask_cache.iter().position(|(k, _)| *k == key) {
            self.st.mask_cache[index] = (key, data.clone());
        } else {
            if self.st.mask_cache.len() >= 16 {
                self.st.mask_cache.remove(0);
            }
            self.st.mask_cache.push((key, data.clone()));
        }
        Ok(data)
    }
}

/// Valor de la máscara en cada píxel de `rect`, a partir de la capa del grupo.
fn mask_from_layer(layer: &Layer, rect: Region, params: Option<&MaskParams>) -> Vec<f32> {
    let w = (rect.x1 - rect.x0) as usize;
    let h = (rect.y1 - rect.y0) as usize;
    let mut values = vec![params.map_or(0.0, MaskParams::outside); w * h];
    for y in 0..h {
        let abs_y = rect.y0 + y as i32;
        for x in 0..w {
            let col = rect.x0 + x as i32;
            if !layer.contains(col, abs_y) {
                continue;
            }
            let base = layer.index_of(col, abs_y) * 4;
            let p = &layer.rgba[base..base + 4];
            values[y * w + x] = match params {
                Some(m) => m.value([p[0], p[1], p[2]], p[3]),
                None => (0.30 * p[0] + 0.59 * p[1] + 0.11 * p[2]).clamp(0.0, 1.0),
            };
        }
    }
    values
}
