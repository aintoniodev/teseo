//! Deshacer lo que una anotación fallida dejó en la escena: todas sus tablas
//! solo crecen, así que basta con recortarlas.

use crate::scene::Scene;

pub(super) struct Mark([usize; 14]);

impl Mark {
    pub(super) fn of(scene: &Scene) -> Self {
        Self([
            scene.nodes.len(),
            scene.paths.spans.len(),
            scene.paths.verbs.len(),
            scene.paths.points.len(),
            scene.states.len(),
            scene.clips.len(),
            scene.shadings.len(),
            scene.images.len(),
            scene.strokes.len(),
            scene.matrices.len(),
            scene.paints.len(),
            scene.tilings.len(),
            scene.runs.len(),
            scene.glyphs.len(),
        ])
    }

    pub(super) fn rewind(&self, scene: &mut Scene) {
        let [
            nodes,
            spans,
            verbs,
            points,
            states,
            clips,
            shadings,
            images,
            strokes,
            matrices,
            paints,
            tilings,
            runs,
            glyphs,
        ] = self.0;
        scene.nodes.truncate(nodes);
        scene.paths.spans.truncate(spans);
        scene.paths.verbs.truncate(verbs);
        scene.paths.points.truncate(points);
        scene.states.truncate(states);
        scene.clips.truncate(clips);
        scene.shadings.truncate(shadings);
        scene.images.truncate(images);
        scene.strokes.truncate(strokes);
        scene.matrices.truncate(matrices);
        scene.paints.truncate(paints);
        scene.tilings.truncate(tilings);
        scene.runs.truncate(runs);
        scene.glyphs.truncate(glyphs);
    }
}
