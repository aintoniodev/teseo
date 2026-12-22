//! Caché de correspondencia directa de vértices ya descodificados, una por
//! hilo. Las muestras de un píxel caen en triángulos vecinos, que comparten
//! vértices; en una malla compacta descodificarlos es lo más caro del color.

use crate::shading::MeshVertex;

/// Filas y columnas de la ventana (potencias de dos).
const ROWS: usize = 8;
const COLS: usize = 16;

pub(super) struct VertexCache {
    /// Índice del vértice más uno, o cero si el hueco está libre.
    keys: Vec<u64>,
    vertices: Vec<MeshVertex>,
}

impl VertexCache {
    pub(super) fn new(geoms: usize) -> Self {
        let slots = geoms * ROWS * COLS;
        let empty = MeshVertex {
            x: 0.0,
            y: 0.0,
            color: [0; 3],
        };
        Self {
            keys: vec![0; slots],
            vertices: vec![empty; slots],
        }
    }

    /// Los vértices `index` e `index + 1` de la malla `geom`, que ocupan la
    /// fila `row` desde la columna `col`; `decode` los lee si falta alguno.
    #[inline(always)]
    pub(super) fn pair(
        &mut self,
        geom: usize,
        (row, col, index): (usize, usize, usize),
        decode: impl FnOnce() -> (MeshVertex, MeshVertex),
    ) -> (MeshVertex, MeshVertex) {
        let base = geom * ROWS * COLS + (row % ROWS) * COLS;
        let (a, b) = (base + col % COLS, base + (col + 1) % COLS);
        let key = index as u64 + 1;
        if self.keys[a] == key && self.keys[b] == key + 1 {
            return (self.vertices[a], self.vertices[b]);
        }
        let pair = decode();
        (self.keys[a], self.keys[b]) = (key, key + 1);
        (self.vertices[a], self.vertices[b]) = pair;
        pair
    }

    /// El vértice `index` de la malla `geom`, en la fila `row` y columna `col`.
    #[inline(always)]
    pub(super) fn one(
        &mut self,
        geom: usize,
        (row, col, index): (usize, usize, usize),
        decode: impl FnOnce() -> MeshVertex,
    ) -> MeshVertex {
        let slot = geom * ROWS * COLS + (row % ROWS) * COLS + col % COLS;
        let key = index as u64 + 1;
        if self.keys[slot] == key {
            return self.vertices[slot];
        }
        let vertex = decode();
        self.keys[slot] = key;
        self.vertices[slot] = vertex;
        vertex
    }
}
