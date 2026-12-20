//! Dibujo en baldosas y relleno de la página con una sola tanda de hilos.
//!
//! Los hilos se reparten primero las baldosas del bloque y después las franjas
//! de la página, que copian las filas del bloque. Una franja que llega antes
//! que su baldosa la espera o la dibuja ella misma (`OnceLock`), así que no
//! hace falta barrera y un pánico no deja a nadie esperando.

use super::{Nest, Start, TILE, green, phase};
use crate::pool;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

/// Filas de la página que toma un hilo de una vez al rellenarla.
const FILL_ROWS: usize = 16;

/// Bloque que se dibuja y página que se llena repitiéndolo.
#[derive(Clone, Copy)]
pub(super) struct Layout {
    pub block_w: usize,
    pub block_h: usize,
    pub width: usize,
    pub height: usize,
}

impl Layout {
    fn tiles_x(&self) -> usize {
        self.block_w.div_ceil(TILE)
    }

    fn tiles(&self) -> usize {
        self.tiles_x() * self.block_h.div_ceil(TILE)
    }
}

/// Baldosas del bloque, dibujadas una sola vez por el primer hilo que las pide.
struct TileJob<'a> {
    nest: &'a Nest,
    start: &'a Start,
    phases: phase::PhaseSet,
    layout: Layout,
    parts: Vec<OnceLock<Vec<u8>>>,
}

impl TileJob<'_> {
    fn part(&self, index: usize) -> &[u8] {
        self.parts[index].get_or_init(|| self.draw(index))
    }

    fn draw(&self, index: usize) -> Vec<u8> {
        let tiles_x = self.layout.tiles_x();
        let x0 = index % tiles_x * TILE;
        let y0 = index / tiles_x * TILE;
        let x1 = (x0 + TILE).min(self.layout.block_w);
        let y1 = (y0 + TILE).min(self.layout.block_h);
        let tile = self.nest.tile_start(self.start, x0, y0, x1, y1);
        let mut out = vec![0u8; (x1 - x0) * (y1 - y0) * 3];
        let mut scratch = green::Scratch::default();
        scratch.approx = true;
        scratch.subdivide =
            self.layout.block_w * self.layout.block_h >= super::block::SUBDIVIDE_PIXELS;
        self.nest.draw_tile(
            &tile,
            x0..x1,
            y0..y1,
            Some(&self.phases),
            &mut scratch,
            &mut out,
        );
        out
    }

    /// Copia la fila `block_row` del bloque al principio de `dst` y la repite
    /// hasta llenarla.
    fn copy_block_row(&self, block_row: usize, dst: &mut [u8]) {
        let layout = self.layout;
        let tiles_x = layout.tiles_x();
        let tile_row = block_row / TILE;
        let k = block_row % TILE;
        for tx in 0..tiles_x {
            let x0 = tx * TILE;
            let span = TILE.min(layout.block_w - x0) * 3;
            let part = self.part(tile_row * tiles_x + tx);
            dst[x0 * 3..x0 * 3 + span].copy_from_slice(&part[k * span..(k + 1) * span]);
        }
        let mut filled = layout.block_w * 3;
        while filled < dst.len() {
            let take = (dst.len() - filled).min(filled);
            dst.copy_within(0..take, filled);
            filled += take;
        }
    }
}

impl Nest {
    /// Dibuja el bloque en baldosas de `TILE` y llena con él, repetido, la
    /// página. Cada baldosa parte de su propio nivel de la cadena, así que el
    /// resultado no depende del número de hilos.
    pub(super) fn draw_tiled(&self, start: &Start, layout: Layout) -> Vec<u8> {
        let tiles = layout.tiles();
        let job = TileJob {
            nest: self,
            start,
            phases: self.phase_set_for(start, layout.block_w * layout.block_h),
            layout,
            parts: (0..tiles).map(|_| OnceLock::new()).collect(),
        };
        let row_bytes = layout.width * 3;
        let mut rgb = vec![0u8; layout.height * row_bytes];
        if row_bytes == 0 || layout.block_w == 0 || layout.block_h == 0 {
            return rgb;
        }
        let next_tile = AtomicUsize::new(0);
        let bands = Mutex::new(rgb.chunks_mut(FILL_ROWS * row_bytes).enumerate());
        let work = || {
            loop {
                let index = next_tile.fetch_add(1, Ordering::Relaxed);
                if index >= tiles {
                    break;
                }
                job.part(index);
            }
            loop {
                let next = bands.lock().unwrap_or_else(|e| e.into_inner()).next();
                let Some((band, chunk)) = next else {
                    break;
                };
                for (k, dst) in chunk.chunks_exact_mut(row_bytes).enumerate() {
                    job.copy_block_row((band * FILL_ROWS + k) % layout.block_h, dst);
                }
            }
        };
        let threads = pool::thread_count().min(tiles.max(layout.height.div_ceil(FILL_ROWS)));
        pool::run_workers(threads, &work);
        rgb
    }
}
