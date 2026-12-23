//! La marca que deja quien dibuja una imagen que no llega entera.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// La comparten las copias de la imagen, así que lo que se dibuja sobre una
/// copia de la escena se ve en la original.
#[derive(Clone, Debug, Default)]
pub struct Cut(Arc<AtomicBool>);

impl Cut {
    pub(crate) fn set(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    pub(crate) fn is_set(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}
