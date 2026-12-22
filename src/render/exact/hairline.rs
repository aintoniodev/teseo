//! Formas de los trazos de ancho cero de una página. Cada una se construye una
//! sola vez y la comparten los hilos; entre todas no pasan de un tope de
//! primitivas, porque la geometría depende de la escala y de los guiones que
//! pida el fichero.

use super::geometry::StrokeShape;
use crate::error::Error;
use crate::scene::{PathId, StrokeId};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

/// Un trazo de ancho cero depende de la parte lineal de la matriz al dispositivo.
pub(super) type HairlineKey = (PathId, StrokeId, [u64; 4]);

/// Tope de primitivas, sumadas entre todas las formas de una página.
const MAX_PRIMITIVES: usize = 1_000_000;

#[derive(Default)]
pub(super) struct HairlineCache {
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    shapes: HashMap<HairlineKey, Arc<StrokeShape>>,
    used: usize,
    full: bool,
}

fn too_much() -> Error {
    Error::Unsupported("demasiada geometría en trazos de ancho cero".into())
}

impl HairlineCache {
    /// La forma de `key`; si aún no está, `build` la construye con las
    /// primitivas que quedan de tope.
    pub(super) fn get(
        &self,
        key: HairlineKey,
        build: impl FnOnce(usize) -> Result<StrokeShape, Error>,
    ) -> Result<Arc<StrokeShape>, Error> {
        // Se construye con el cerrojo puesto: los demás hilos esperan esa
        // forma en lugar de repetirla.
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(shape) = state.shapes.get(&key) {
            return Ok(Arc::clone(shape));
        }
        if state.full {
            return Err(too_much());
        }
        let left = MAX_PRIMITIVES - state.used;
        let shape = match build(left) {
            Ok(shape) => shape,
            Err(Error::Unsupported(_)) => {
                state.full = true;
                return Err(too_much());
            }
            Err(error) => return Err(error),
        };
        // Una forma vacía también ocupa una entrada.
        let cost = shape.primitive_count().max(1);
        if cost > left {
            state.full = true;
            return Err(too_much());
        }
        state.used += cost;
        let shape = Arc::new(shape);
        state.shapes.insert(key, Arc::clone(&shape));
        Ok(shape)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::{Matrix, Point};
    use crate::scene::{LineCap, LineJoin, PathBuilder, StrokeStyle};

    fn build(length: f64, scale: f64, limit: usize) -> Result<StrokeShape, Error> {
        let mut path = PathBuilder::new();
        path.move_to(Point::new(0.0, 0.0));
        path.line_to(Point::new(length, 0.0));
        let style = StrokeStyle {
            width: 0.0,
            cap: LineCap::Butt,
            join: LineJoin::Miter,
            miter_limit: 10.0,
            dash: vec![1.0, 1.0],
            dash_phase: 0.0,
        };
        let matrix = Matrix::scale(scale, scale);
        StrokeShape::new_hairline(path.finish().segments(), &style, &matrix, limit)
    }

    fn key(n: u64) -> HairlineKey {
        (PathId(0), StrokeId(0), [n; 4])
    }

    #[test]
    fn two_threads_share_one_shape() {
        let cache = HairlineCache::default();
        let get = || {
            cache
                .get(key(1), |left| build(100.0, 1.0, left))
                .expect("forma")
        };
        let (a, b) = std::thread::scope(|scope| {
            let other = scope.spawn(get);
            (get(), other.join().expect("hilo"))
        });
        assert!(Arc::ptr_eq(&a, &b));
    }

    #[test]
    fn the_page_limit_is_unsupported() {
        let cache = HairlineCache::default();
        // Un millón y medio de guiones en una sola raya.
        let huge = cache.get(key(1), |left| build(3_000_000.0, 1.0, left));
        assert!(matches!(huge, Err(Error::Unsupported(_))));
        // El tope es de la página: muchas escalas pequeñas también lo agotan.
        let cache = HairlineCache::default();
        let filled = (0..10).try_for_each(|n| {
            cache
                .get(key(n), |left| build(300_000.0, 1.0 + n as f64, left))
                .map(drop)
        });
        assert!(matches!(filled, Err(Error::Unsupported(_))));
    }
}
