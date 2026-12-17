//! Máscaras de luminosidad por banda, calculadas solo en la región visible
//! que las usa y guardadas para operaciones seguidas de la misma banda.

use super::band::BandWorker;
use super::canvas::intersect;
use super::flatten::Region;
use super::plan::matrix_bits;
use crate::error::Error;
use crate::geom::Matrix;
use crate::scene::NodeId;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct MaskKey {
    pub node: NodeId,
    pub device: [u64; 6],
    pub in_cell: bool,
}

/// Valores de luminosidad en el rectángulo donde se calcularon.
pub(super) struct MaskData {
    pub rect: Region,
    values: Vec<f32>,
}

impl MaskData {
    #[inline]
    pub fn at(&self, col: i32, row_abs: i32) -> f32 {
        if col < self.rect.x0
            || col >= self.rect.x1
            || row_abs < self.rect.y0
            || row_abs >= self.rect.y1
        {
            return 0.0;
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
        node: NodeId,
        to_device: &Matrix,
        in_cell: bool,
        depth: usize,
        needed: Region,
    ) -> Result<Arc<MaskData>, Error> {
        let needed = intersect(needed, self.band_region);
        if needed.is_empty() {
            return Ok(Arc::new(MaskData {
                rect: needed,
                values: Vec::new(),
            }));
        }
        let key = MaskKey {
            node,
            device: matrix_bits(to_device),
            in_cell,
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
        self.st.stack.push(layer);
        let res = self.render_node_direct(node, *to_device, &[], in_cell, depth + 1, false);
        if let Err(e) = res {
            while self.st.stack.len() > base_len {
                let l = self.st.stack.pop().expect("capa temporal");
                self.st.free.push(l);
            }
            return Err(e);
        }
        let layer = self.st.stack.pop().expect("capa de máscara");
        let w = (needed.x1 - needed.x0) as usize;
        let h = (needed.y1 - needed.y0) as usize;
        let mut values = vec![0.0f32; w * h];
        for y in 0..h {
            let abs_y = needed.y0 + y as i32;
            for x in 0..w {
                let col = needed.x0 + x as i32;
                if !layer.contains(col, abs_y) {
                    continue;
                }
                let idx = layer.index_of(col, abs_y);
                let base = idx * 4;
                let lum = 0.30 * layer.rgba[base]
                    + 0.59 * layer.rgba[base + 1]
                    + 0.11 * layer.rgba[base + 2];
                values[y * w + x] = lum.clamp(0.0, 1.0);
            }
        }
        self.st.free.push(layer);
        let data = Arc::new(MaskData {
            rect: needed,
            values,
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
