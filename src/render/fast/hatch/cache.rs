//! Caché de color por trío de franjas y zona de desfase.
//!
//! La clave incluye el intervalo de `delta` para que el valor no dependa del
//! orden en que los hilos visiten las zonas; así el resultado es idéntico con
//! cualquier número de hilos.

pub(super) const DELTA_BINS: usize = 1024;
const EMPTY_KEY: u128 = (u16::MAX as u128) << 96;

/// Índice de franja ausente (hueco de una familia).
pub(super) const NO_STRIP: u32 = u32::MAX;

/// Empaqueta tres índices de franja y el intervalo de desfase en una clave.
pub(super) fn color_key(s0: u32, s1: u32, s2: u32, bin: u16) -> u128 {
    u128::from(s0) | (u128::from(s1) << 32) | (u128::from(s2) << 64) | (u128::from(bin) << 96)
}

/// Tabla abierta de colores. Los valores se guardan en `f32` para ocupar poco.
pub(super) struct ColorCache {
    keys: Vec<u128>,
    values: Vec<[f32; 3]>,
    mask: usize,
    len: usize,
}

impl ColorCache {
    pub(super) fn with_capacity(expected: usize) -> Self {
        let mut capacity = 64usize;
        let wanted = expected.max(1);
        while capacity * 7 / 10 < wanted {
            capacity *= 2;
        }
        Self {
            keys: vec![EMPTY_KEY; capacity],
            values: vec![[0.0; 3]; capacity],
            mask: capacity - 1,
            len: 0,
        }
    }

    #[inline]
    fn hash(key: u128) -> usize {
        let mut h = (key as u64) ^ ((key >> 64) as u64).rotate_left(29);
        h = h.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        h ^= h >> 31;
        h = h.wrapping_mul(0xBF58_476D_1CE4_E5B9);
        h ^= h >> 29;
        h as usize
    }

    #[inline]
    pub(super) fn get(&self, key: u128) -> Option<[f32; 3]> {
        let mut index = Self::hash(key) & self.mask;
        loop {
            let slot = self.keys[index];
            if slot == EMPTY_KEY {
                return None;
            }
            if slot == key {
                return Some(self.values[index]);
            }
            index = (index + 1) & self.mask;
        }
    }

    pub(super) fn insert(&mut self, key: u128, value: [f32; 3]) {
        if (self.len + 1) * 10 >= self.keys.len() * 7 {
            self.grow();
        }
        self.insert_without_grow(key, value);
    }

    fn insert_without_grow(&mut self, key: u128, value: [f32; 3]) {
        let mut index = Self::hash(key) & self.mask;
        loop {
            let slot = self.keys[index];
            if slot == EMPTY_KEY {
                self.keys[index] = key;
                self.values[index] = value;
                self.len += 1;
                return;
            }
            if slot == key {
                self.values[index] = value;
                return;
            }
            index = (index + 1) & self.mask;
        }
    }

    fn grow(&mut self) {
        let capacity = self.keys.len() * 2;
        let old_keys = std::mem::replace(&mut self.keys, vec![EMPTY_KEY; capacity]);
        let old_values = std::mem::replace(&mut self.values, vec![[0.0; 3]; capacity]);
        self.mask = capacity - 1;
        self.len = 0;
        for (key, value) in old_keys.into_iter().zip(old_values) {
            if key != EMPTY_KEY {
                self.insert_without_grow(key, value);
            }
        }
    }
}
