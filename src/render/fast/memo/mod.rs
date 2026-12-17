//! Grupos aislados repetidos que se calculan una vez por nodo.

mod analysis;
mod compile;
mod eval;
mod render;
#[cfg(test)]
mod tests;
mod texture;
mod types;

use crate::error::Error;
use crate::image::Image;
use crate::scene::Scene;
use crate::view::View;

/// Escena reconocida como árbol de grupos aislados repetidos.
pub struct Memo {
    scene: Scene,
    view: View,
    plan: types::MemoPlan,
}

/// Reconoce una escena de grupos repetidos; `None` si no toca este camino.
pub fn recognize(scene: &Scene, view: &View) -> Option<Memo> {
    if view.width == 0 || view.height == 0 {
        return None;
    }
    let plan = compile::compile(scene, view)?;
    Some(Memo {
        scene: scene.clone(),
        view: *view,
        plan,
    })
}

impl Memo {
    /// Dibuja la página con las texturas de los nodos y muestreo adaptativo.
    pub fn render(&self) -> Result<Image, Error> {
        render::render(&self.scene, &self.view, &self.plan)
    }
}
