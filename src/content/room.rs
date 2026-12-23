//! La caja de un grupo knockout lleva una holgura fija en píxeles de página.
//! Dentro de un formulario hay que pasarla a sus unidades, y el nodo, que se
//! reutiliza, solo vale donde se ve igual de grande o más.

use crate::geom::Matrix;
use crate::scene::NodeId;
use std::collections::HashMap;

pub(crate) struct Room {
    /// Del nodo que se construye a la página; `None` si no se sabe.
    to_page: Option<Matrix>,
    /// Cuántas veces ha hecho falta la escala.
    boxed: usize,
    /// La escala mínima que admiten los nodos con cajas.
    nodes: HashMap<NodeId, f64>,
}

impl Default for Room {
    fn default() -> Self {
        Self {
            to_page: Some(Matrix::identity()),
            boxed: 0,
            nodes: HashMap::new(),
        }
    }
}

impl Room {
    /// Entra en un formulario colocado con `placement`; devuelve lo que había,
    /// para `leave`.
    pub(crate) fn enter(&mut self, placement: Matrix) -> Option<Matrix> {
        let inner = self.to_page.map(|outer| placement.then(outer));
        std::mem::replace(&mut self.to_page, inner)
    }

    /// Entra donde no se sabe la escala.
    pub(crate) fn unknown(&mut self) -> Option<Matrix> {
        self.to_page.take()
    }

    pub(crate) fn leave(&mut self, outer: Option<Matrix>) {
        self.to_page = outer;
    }

    /// La potencia de dos que no pasa de lo que menos estira `to_page`: así un
    /// formulario puesto a mil escalas se construye pocas veces.
    fn scale(&self) -> Option<f64> {
        let m = self.to_page?;
        let (a, b, c, d) = (m.a, m.b, m.c, m.d);
        let sum = a * a + b * b + c * c + d * d;
        let det = (a * d - b * c).abs();
        let largest = ((sum + (sum * sum - 4.0 * det * det).max(0.0).sqrt()) / 2.0).sqrt();
        let smallest = det / largest;
        (smallest.is_finite() && smallest > 0.0).then(|| smallest.log2().floor().exp2())
    }

    /// Cuánto mide en el nodo actual una unidad de página, para una caja.
    pub(crate) fn unit(&mut self) -> Option<f64> {
        let scale = self.scale()?;
        self.boxed += 1;
        Some(1.0 / scale)
    }

    pub(crate) fn boxed(&self) -> usize {
        self.boxed
    }

    /// Apunta `node` si desde `before` se pusieron cajas al construirlo.
    pub(crate) fn mark(&mut self, before: usize, node: NodeId) {
        if self.boxed != before
            && let Some(scale) = self.scale()
        {
            self.nodes.insert(node, scale);
        }
    }

    /// Si las cajas de `node` sirven donde está `to_page`. Quien lo reutiliza
    /// hereda la exigencia.
    pub(crate) fn fits(&mut self, node: NodeId) -> bool {
        let Some(&built) = self.nodes.get(&node) else {
            return true;
        };
        self.boxed += 1;
        self.scale().is_some_and(|scale| scale >= built)
    }
}

#[cfg(test)]
mod tests {
    use super::Room;
    use crate::geom::Matrix;
    use crate::scene::NodeId;

    #[test]
    fn a_node_with_boxes_is_not_reused_smaller() {
        let mut room = Room::default();
        let node = NodeId(1);
        let enter = |room: &mut Room, s: f64| room.enter(Matrix::new(s, 0.0, 0.0, s, 0.0, 0.0));
        let outer = enter(&mut room, 1.5);
        let before = room.boxed();
        // La caja se pide con la escala redondeada a potencia de dos.
        assert_eq!(room.unit(), Some(1.0));
        room.mark(before, node);
        room.leave(outer);
        let outer = enter(&mut room, 4.0);
        assert!(room.fits(node));
        room.leave(outer);
        let outer = enter(&mut room, 0.5);
        assert!(!room.fits(node));
        room.leave(outer);
    }
}
