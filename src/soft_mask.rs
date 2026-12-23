//! Parámetros de una máscara suave que se salen del caso corriente
//! (luminosidad sobre negro y sin transferencia): ISO 32000-1 §11.5 y §11.6.5.2.

use std::hash::{Hash, Hasher};
use std::sync::Arc;

/// Muestras de `/TR` en `[0, 1]`, ambos extremos incluidos.
pub const TRANSFER_SAMPLES: usize = 4097;

/// Subtipo, color de fondo y función de transferencia de una máscara suave.
/// Los reales se guardan por sus bits para poder servir de clave.
#[derive(Debug, PartialEq, Eq)]
pub struct MaskParams {
    alpha: bool,
    backdrop: [u32; 3],
    transfer: Option<Arc<[u32]>>,
}

impl Hash for MaskParams {
    // Basta un puñado de muestras de la tabla: la igualdad la compara entera.
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.alpha.hash(state);
        self.backdrop.hash(state);
        if let Some(table) = &self.transfer {
            table.iter().step_by(512).for_each(|v| v.hash(state));
        }
    }
}

impl MaskParams {
    /// Si la máscara sale de la luminancia del grupo y no de su opacidad.
    pub fn luminosity(params: Option<&Self>) -> bool {
        params.is_none_or(|params| !params.alpha)
    }

    /// `None` si es el caso corriente. `backdrop` es RGB y solo cuenta en las
    /// máscaras de luminosidad; `transfer` son los bits de `TRANSFER_SAMPLES`
    /// muestras en `[0, 1]`.
    pub fn new(alpha: bool, backdrop: [f32; 3], transfer: Option<Arc<[u32]>>) -> Option<Arc<Self>> {
        let backdrop = if alpha { [0.0; 3] } else { backdrop };
        if !alpha && backdrop == [0.0; 3] && transfer.is_none() {
            return None;
        }
        Some(Arc::new(Self {
            alpha,
            backdrop: backdrop.map(|v| v.clamp(0.0, 1.0).to_bits()),
            transfer,
        }))
    }

    /// Valor de la máscara donde el grupo deja el color premultiplicado
    /// `color` con opacidad `alpha`.
    pub fn value(&self, color: [f32; 3], alpha: f32) -> f32 {
        let value = if self.alpha {
            alpha
        } else {
            let backdrop = self.backdrop.map(f32::from_bits);
            luminance(color) + (1.0 - alpha.clamp(0.0, 1.0)) * luminance(backdrop)
        };
        self.apply_transfer(value.clamp(0.0, 1.0))
    }

    /// Valor de la máscara donde el grupo no pinta nada.
    pub fn outside(&self) -> f32 {
        self.value([0.0; 3], 0.0)
    }

    /// Color opaco con el que hay que empezar el lienzo de un grupo no
    /// aislado, cuyos modos de mezcla ven el fondo. El negro se deja como
    /// siempre, sin sembrar.
    pub fn seed(&self, isolated: bool) -> Option<[f32; 3]> {
        let backdrop = self.backdrop.map(f32::from_bits);
        (!self.alpha && !isolated && backdrop != [0.0; 3]).then_some(backdrop)
    }

    fn apply_transfer(&self, value: f32) -> f32 {
        let Some(table) = &self.transfer else {
            return value;
        };
        let last = table.len() - 1;
        let at = value * last as f32;
        let low = (at as usize).min(last);
        let a = f32::from_bits(table[low]);
        let b = f32::from_bits(table[(low + 1).min(last)]);
        a + (b - a) * (at - low as f32)
    }
}

fn luminance(c: [f32; 3]) -> f32 {
    0.30 * c[0] + 0.59 * c[1] + 0.11 * c[2]
}
