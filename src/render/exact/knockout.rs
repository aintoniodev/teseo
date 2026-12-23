//! Grupos knockout (ISO 32000-1, 11.4.6): cada elemento se compone con el
//! fondo inicial del grupo y sustituye a los anteriores según su forma.
//!
//! En el modo exacto la muestra es un punto, así que la forma vale 0 o 1: el
//! elemento que toca la muestra la devuelve al fondo inicial y se compone
//! encima, con su opacidad aunque sea 0. Un grupo dentro de un knockout es un
//! solo elemento, y su forma es la unión de las de los suyos: por eso lleva
//! la cuenta de las muestras que ha tocado. Con `/AIS true` la página ya da
//! `Unsupported`, de modo que `ca`, `CA` y las máscaras son siempre opacidad.
//! Por eso un grupo anidado con `ca` 0.6 borra donde toca lo que había debajo:
//! PDFium y Poppler toman esa opacidad por forma y lo dejan asomar, contra
//! 11.4.6 (`perf_transparency_groups`); MuPDF coincide con esto.

use super::{Canvas, OpCtx, Renderer, StateInfo, TilingPaint, Worker, filter_active};
use crate::error::Error;
use crate::geom::Matrix;
use crate::scene::{Blend, Group, NodeId, Op, ShadingId};
use std::ops::Range;

impl Canvas {
    /// Guarda el fondo de ahora como fondo inicial de un grupo knockout.
    pub(super) fn start_knockout(&mut self) {
        self.initial.clone_from(&self.rgba);
        self.knockout = true;
        self.start_shape();
    }

    fn start_shape(&mut self) {
        self.shape.clear();
        self.shape.resize(self.rgba.len() / 4, false);
        self.track_shape = true;
    }

    /// Si algún elemento ha tocado la muestra; sin cuenta de forma, `false`.
    pub(super) fn marked(&self, index: usize) -> bool {
        self.track_shape && self.shape[index]
    }

    /// Un elemento toca la muestra `index`.
    pub(super) fn touch(&mut self, index: usize) {
        self.shape[index] = true;
        if !self.knockout {
            return;
        }
        let base = index * 4;
        self.rgba[base..base + 4].copy_from_slice(&self.initial[base..base + 4]);
        if self.track_own {
            self.own_alpha[index] = 0.0;
        }
    }

    /// Si hay que componer un elemento de opacidad `alpha`: con 0 solo cuenta
    /// su forma.
    #[inline]
    pub(super) fn takes(&self, alpha: f32) -> bool {
        alpha > 0.0 || self.track_shape
    }

    /// Fondo que ve un elemento nuevo en `index`.
    fn backdrop(&self, index: usize) -> ([f32; 3], f32) {
        let buffer = if self.knockout {
            &self.initial
        } else {
            &self.rgba
        };
        let b = index * 4;
        ([buffer[b], buffer[b + 1], buffer[b + 2]], buffer[b + 3])
    }

    /// Prepara el lienzo de un grupo que cae sobre `parent` desde `offset`.
    fn init_group(&mut self, len: usize, parent: &Canvas, offset: usize, group: Group) {
        if group.isolated {
            self.init_isolated(len);
        } else {
            // De un padre knockout se ve su fondo inicial (11.4.6).
            let backdrop = if parent.knockout {
                &parent.initial
            } else {
                &parent.rgba
            };
            self.init_non_isolated(len, backdrop, offset);
        }
        if group.knockout {
            self.start_knockout();
        } else if parent.track_shape {
            self.start_shape();
        }
    }

    /// Color y alfa propios del grupo en `index`, sin su fondo (11.4.4).
    fn group_result(&self, index: usize, backdrop: ([f32; 3], f32)) -> ([f32; 3], f32) {
        let b = index * 4;
        let color = [self.rgba[b], self.rgba[b + 1], self.rgba[b + 2]];
        if !self.track_own {
            return (color, self.rgba[b + 3]);
        }
        let own = self.own_alpha[index].clamp(0.0, 1.0);
        if own <= 0.0 {
            return (color, 0.0);
        }
        let (c0, a0) = backdrop;
        let coeff = a0 / own - a0;
        let removed = [0, 1, 2].map(|ch| color[ch] + (color[ch] - c0[ch]) * coeff);
        (removed, own)
    }
}

impl Renderer<'_> {
    /// Si el lienzo de esta profundidad lleva la cuenta de la forma.
    pub(super) fn shaped(&self, canvas_depth: usize) -> bool {
        self.worker.canvases[canvas_depth].track_shape
    }

    /// Lienzo de una celda de mosaico; lleva la cuenta de su forma si el de
    /// debajo la lleva.
    pub(super) fn init_cell(&mut self, canvas_depth: usize, len: usize) {
        self.ensure_canvases(canvas_depth + 1);
        let shaped = self.shaped(canvas_depth);
        let cell = &mut self.worker.canvases[canvas_depth + 1];
        cell.init_isolated(len);
        if shaped {
            cell.start_shape();
        }
    }

    /// Rellena con un mosaico. Sobre un lienzo con forma, el mosaico entero es
    /// un solo elemento (11.4.6): sus celdas se componen antes entre sí, en un
    /// lienzo aparte, para que una no borre a otra.
    pub(super) fn paint_tiling(
        &mut self,
        ctx: OpCtx<'_, '_>,
        paint: &TilingPaint,
    ) -> Result<(), Error> {
        if !self.shaped(ctx.canvas_depth) {
            return self.tile_cells(ctx, paint);
        }
        self.paint_shaped_tiling(ctx, paint)
    }

    /// Fuera de línea: que no cambie cómo se compila el camino de siempre.
    #[cold]
    #[inline(never)]
    fn paint_shaped_tiling(
        &mut self,
        ctx: OpCtx<'_, '_>,
        paint: &TilingPaint,
    ) -> Result<(), Error> {
        let len = ctx.run.t.len();
        self.init_cell(ctx.canvas_depth, len);
        let inner = OpCtx {
            canvas_depth: ctx.canvas_depth + 1,
            offset: 0,
            ..ctx
        };
        let plain = TilingPaint {
            alpha: 1.0,
            blend: Blend::Normal,
            has_mask: false,
            ..*paint
        };
        self.tile_cells(inner, &plain)?;
        let Worker {
            frames, canvases, ..
        } = &mut *self.worker;
        let masks = &frames[ctx.depth].mask_values;
        let (left, right) = canvases.split_at_mut(ctx.canvas_depth + 1);
        let (parent, tiles) = (&mut left[ctx.canvas_depth], &right[0]);
        for i in (0..len).filter(|&i| tiles.marked(i)) {
            let mask = if paint.has_mask { masks[i] } else { 1.0 };
            // Aislado: el lienzo ya es el color y el alfa del mosaico.
            let base = i * 4;
            let color = std::array::from_fn(|c| tiles.rgba[base + c]);
            let alpha = tiles.rgba[base + 3] * paint.alpha * mask;
            parent.composite(ctx.offset + i, color, alpha, paint.blend);
        }
        Ok(())
    }

    /// Cómo entra un sombreado en un lienzo con forma. Sale `true` si su
    /// máscara es el trazo de un patrón, que recorta la forma en vez de
    /// atenuar la opacidad.
    pub(super) fn shaped_shade(
        &self,
        canvas_depth: usize,
        shading: ShadingId,
        state: &StateInfo,
    ) -> Result<bool, Error> {
        if !self.shaped(canvas_depth) {
            return Ok(false);
        }
        let cuts = match state.mask {
            Some(mask) => self.is_stroke_mask(mask.node)?,
            None => false,
        };
        // El `/Background` se pinta aparte, debajo: solo con el sombreado
        // opaco da lo mismo que un único elemento.
        let opaque = state.fill_alpha >= 1.0
            && state.blend == Blend::Normal
            && (cuts || state.mask.is_none());
        if self.scene.shadings[shading.index()].background.is_some() && !opaque {
            return Err(Error::Unsupported(
                "sombreado con /Background transparente en grupo knockout".into(),
            ));
        }
        Ok(cuts)
    }

    /// El trazo de un patrón de sombreado es un nodo sin grupo (el de un
    /// `/SMask` lo tiene) con ese único trazo.
    fn is_stroke_mask(&self, node: NodeId) -> Result<bool, Error> {
        let node = &self.scene.nodes[node.index()];
        let (None, [Op::Stroke { state, .. }]) = (node.group, node.ops.as_slice()) else {
            return Ok(false);
        };
        if self.scene.states[state.index()].soft_mask.is_some() {
            return Err(Error::Unsupported(
                "trazo con patrón y máscara en grupo knockout".into(),
            ));
        }
        Ok(true)
    }

    /// Dibuja un grupo que es knockout o que cae dentro de uno.
    pub(super) fn eval_shaped_group(
        &mut self,
        ctx: OpCtx<'_, '_>,
        node: NodeId,
        to_node: &Matrix,
        group: Group,
        state: &StateInfo,
    ) -> Result<(), Error> {
        let Some(inv) = to_node.invert() else {
            return Ok(());
        };
        self.ensure_clip(ctx.depth, state.clip, ctx.run)?;
        if self.worker.frames[ctx.depth].clip.is_empty() {
            return Ok(());
        }
        if let Some(mask) = state.mask {
            self.compute_mask_values(ctx.depth, ctx.canvas_depth, mask, ctx.run, ctx.in_cell)?;
        }
        // Después de la máscara, que también escribe el marco del hijo.
        self.enter(ctx.depth, to_node);
        let frame = &mut self.worker.frames[ctx.depth];
        filter_active(
            &frame.start_op,
            ctx.op_index,
            &frame.clip,
            &mut frame.clip_temp,
        );
        let count = frame.clip_temp.len();
        for k in 0..count {
            let range = self.worker.frames[ctx.depth].clip_temp[k].clone();
            if range.is_empty() {
                continue;
            }
            let sub_child = ctx.run.slice(range.clone()).transform(&inv);
            self.ensure_canvases(ctx.canvas_depth + 1);
            let (left, right) = self.worker.canvases.split_at_mut(ctx.canvas_depth + 1);
            let parent = &left[ctx.canvas_depth];
            right[0].init_group(range.len(), parent, ctx.offset + range.start, group);
            self.eval_node(
                ctx.depth + 1,
                ctx.canvas_depth + 1,
                0,
                node,
                &sub_child,
                ctx.in_cell,
            )?;
            self.pop_shaped_group(ctx, range, state);
        }
        Ok(())
    }

    /// Compone el grupo recién dibujado como un elemento de su padre.
    fn pop_shaped_group(&mut self, ctx: OpCtx<'_, '_>, range: Range<usize>, state: &StateInfo) {
        let Worker {
            frames, canvases, ..
        } = &mut *self.worker;
        let masks = &frames[ctx.depth].mask_values;
        let (left, right) = canvases.split_at_mut(ctx.canvas_depth + 1);
        let parent = &mut left[ctx.canvas_depth];
        let child = &right[0];
        for (i, idx) in range.enumerate() {
            if !child.shape[i] {
                continue;
            }
            let at = ctx.offset + idx;
            let (color, alpha) = child.group_result(i, parent.backdrop(at));
            let mask = state.mask.map_or(1.0, |_| masks[idx]);
            parent.composite(at, color, alpha * state.fill_alpha * mask, state.blend);
        }
    }
}

#[cfg(test)]
mod tests;
