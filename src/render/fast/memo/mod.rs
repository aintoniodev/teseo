//! Grupos aislados repetidos que se calculan una vez por nodo.

mod analysis;
mod compile;
mod eval;
mod layered;
#[cfg(test)]
mod layered_tests;
mod point_shape;
mod pyramid;
mod render;
#[cfg(test)]
mod seam_tests;
#[cfg(test)]
mod tests;
mod texture;
mod types;
pub use pyramid::Timings as MemoTimings;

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

    /// Dibuja la página y devuelve los tiempos de cada fase de la pirámide.
    pub fn render_timed(&self) -> Result<(Image, MemoTimings), Error> {
        if let Some(pyramid) = &self.plan.pyramid {
            return pyramid::render_timed(
                &self.scene,
                &self.view,
                &self.plan.before,
                &self.plan.after,
                pyramid,
            );
        }
        let start = std::time::Instant::now();
        let image = self.render()?;
        let timings = MemoTimings {
            draw_ms: start.elapsed().as_secs_f64() * 1000.0,
            ..Default::default()
        };
        Ok((image, timings))
    }
}
