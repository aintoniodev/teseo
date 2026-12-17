//! Índice jerárquico de cajas para descartar las que no tocan una recta.

use crate::geom::{Point, Rect};

/// Tamaño máximo de una hoja del árbol.
const LEAF_SIZE: usize = 8;

#[derive(Debug, Clone, Copy)]
struct Entry {
    rect: Rect,
    index: u32,
}

#[derive(Debug, Clone, Copy)]
struct Node {
    rect: Rect,
    left: u32,
    right: u32,
    start: u32,
    count: u32,
}

impl Node {
    #[inline]
    fn is_leaf(&self) -> bool {
        self.count != 0
    }
}

/// Índice espacial de cajas. Nunca omite una caja que toque la recta entre `t_min` y `t_max`.
#[derive(Debug, Clone)]
pub struct BoxIndex {
    nodes: Vec<Node>,
    entries: Vec<Entry>,
}

impl BoxIndex {
    /// Construye el índice sobre las cajas dadas.
    pub fn new(boxes: &[Rect]) -> Self {
        if boxes.is_empty() {
            return Self {
                nodes: Vec::new(),
                entries: Vec::new(),
            };
        }
        let mut entries: Vec<Entry> = Vec::with_capacity(boxes.len());
        for (index, &rect) in boxes.iter().enumerate() {
            entries.push(Entry {
                rect,
                index: index as u32,
            });
        }
        let mut nodes = Vec::with_capacity(entries.len() / (LEAF_SIZE / 2) + 1);
        build_node(&mut entries, 0, &mut nodes);
        Self { nodes, entries }
    }

    /// Llama a `visit` con el índice de cada caja candidata, sin orden fijo y sin repetir.
    ///
    /// Una caja es candidata si toca la recta `origin + dir * t` para algún
    /// `t` en `[t_min, t_max]`.
    pub fn query(
        &self,
        origin: Point,
        dir: Point,
        t_min: f64,
        t_max: f64,
        mut visit: impl FnMut(usize),
    ) {
        if self.nodes.is_empty() {
            return;
        }
        let ox = origin.x;
        let oy = origin.y;
        let dx = dir.x;
        let dy = dir.y;
        if dx != 0.0 && dy != 0.0 {
            let inv_dx = 1.0 / dx;
            let inv_dy = 1.0 / dy;
            if inv_dx.is_finite() && inv_dy.is_finite() {
                self.query_fast(ox, oy, inv_dx, inv_dy, t_min, t_max, &mut visit);
                return;
            }
        }
        self.query_slow(ox, oy, dx, dy, t_min, t_max, &mut visit);
    }

    #[allow(clippy::too_many_arguments)]
    fn query_fast(
        &self,
        ox: f64,
        oy: f64,
        inv_dx: f64,
        inv_dy: f64,
        t_min: f64,
        t_max: f64,
        visit: &mut impl FnMut(usize),
    ) {
        let mut stack = [0u32; 64];
        let mut top = 1usize;
        stack[0] = 0;
        while top > 0 {
            top -= 1;
            let node = self.nodes[stack[top] as usize];
            if !fast_hit(ox, oy, inv_dx, inv_dy, t_min, t_max, &node.rect) {
                continue;
            }
            if node.is_leaf() {
                let start = node.start as usize;
                let end = start + node.count as usize;
                for entry in &self.entries[start..end] {
                    if fast_hit(ox, oy, inv_dx, inv_dy, t_min, t_max, &entry.rect) {
                        visit(entry.index as usize);
                    }
                }
            } else {
                debug_assert!(top + 2 <= stack.len());
                stack[top] = node.left;
                stack[top + 1] = node.right;
                top += 2;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn query_slow(
        &self,
        ox: f64,
        oy: f64,
        dx: f64,
        dy: f64,
        t_min: f64,
        t_max: f64,
        visit: &mut impl FnMut(usize),
    ) {
        let inv_dx = if dx != 0.0 { 1.0 / dx } else { 0.0 };
        let inv_dy = if dy != 0.0 { 1.0 / dy } else { 0.0 };
        let use_inv_x = inv_dx.is_finite();
        let use_inv_y = inv_dy.is_finite();
        let mut stack = [0u32; 64];
        let mut top = 1usize;
        stack[0] = 0;
        while top > 0 {
            top -= 1;
            let node = self.nodes[stack[top] as usize];
            if !line_hits_rect(
                ox, oy, dx, dy, inv_dx, inv_dy, use_inv_x, use_inv_y, t_min, t_max, &node.rect,
            ) {
                continue;
            }
            if node.is_leaf() {
                let start = node.start as usize;
                let end = start + node.count as usize;
                for entry in &self.entries[start..end] {
                    if line_hits_rect(
                        ox,
                        oy,
                        dx,
                        dy,
                        inv_dx,
                        inv_dy,
                        use_inv_x,
                        use_inv_y,
                        t_min,
                        t_max,
                        &entry.rect,
                    ) {
                        visit(entry.index as usize);
                    }
                }
            } else {
                // El árbol se construye por bisección, así que la pila nunca
                // crece más que la profundidad del árbol.
                debug_assert!(top + 2 <= stack.len());
                stack[top] = node.left;
                stack[top + 1] = node.right;
                top += 2;
            }
        }
    }
}

/// Camino rápido con ambas componentes de `dir` no nulas e inversos finitos.
#[inline(always)]
fn fast_hit(
    ox: f64,
    oy: f64,
    inv_dx: f64,
    inv_dy: f64,
    t_min: f64,
    t_max: f64,
    rect: &Rect,
) -> bool {
    let a = (rect.x0() - ox) * inv_dx;
    let b = (rect.x1() - ox) * inv_dx;
    let low_x = a.min(b);
    let high_x = a.max(b);
    let mut t0 = t_min.max(low_x);
    let mut t1 = t_max.min(high_x);
    if t0 > t1 && t0 - t1 > 1e-12 * (1.0 + t0.abs().min(1e300) + t1.abs().min(1e300)) {
        return false;
    }
    let a = (rect.y0() - oy) * inv_dy;
    let b = (rect.y1() - oy) * inv_dy;
    let low_y = a.min(b);
    let high_y = a.max(b);
    if low_y > t0 {
        t0 = low_y;
    }
    if high_y < t1 {
        t1 = high_y;
    }
    if t0 <= t1 {
        return true;
    }
    close_enough(t0, t1)
}

fn build_node(entries: &mut [Entry], offset: usize, nodes: &mut Vec<Node>) -> u32 {
    let node_index = nodes.len() as u32;
    nodes.push(Node {
        rect: Rect::new(0.0, 0.0, 0.0, 0.0),
        left: 0,
        right: 0,
        start: 0,
        count: 0,
    });
    let mut rect = entries[0].rect;
    let mut min_cx = entries[0].rect.x0() + entries[0].rect.x1();
    let mut max_cx = min_cx;
    let mut min_cy = entries[0].rect.y0() + entries[0].rect.y1();
    let mut max_cy = min_cy;
    for entry in &entries[1..] {
        rect = rect.union(&entry.rect);
        let cx = entry.rect.x0() + entry.rect.x1();
        let cy = entry.rect.y0() + entry.rect.y1();
        min_cx = min_cx.min(cx);
        max_cx = max_cx.max(cx);
        min_cy = min_cy.min(cy);
        max_cy = max_cy.max(cy);
    }
    if entries.len() <= LEAF_SIZE {
        nodes[node_index as usize] = Node {
            rect,
            left: 0,
            right: 0,
            start: offset as u32,
            count: entries.len() as u32,
        };
        return node_index;
    }
    let split_x = (max_cx - min_cx) >= (max_cy - min_cy);
    let mid = entries.len() / 2;
    if split_x {
        entries.select_nth_unstable_by(mid, |a, b| {
            (a.rect.x0() + a.rect.x1()).total_cmp(&(b.rect.x0() + b.rect.x1()))
        });
    } else {
        entries.select_nth_unstable_by(mid, |a, b| {
            (a.rect.y0() + a.rect.y1()).total_cmp(&(b.rect.y0() + b.rect.y1()))
        });
    }
    let left = build_node(&mut entries[..mid], offset, nodes);
    let right = build_node(&mut entries[mid..], offset + mid, nodes);
    nodes[node_index as usize] = Node {
        rect,
        left,
        right,
        start: 0,
        count: 0,
    };
    node_index
}

/// Indica si la recta `origin + dir * t` toca la caja cerrada para algún `t` en `[t_min, t_max]`.
///
/// Los extremos del intervalo se ensanchan en un ulp hacia fuera para que el
/// redondeo de las divisiones no pueda omitir una caja que solo se roza.
#[allow(clippy::too_many_arguments)]
#[inline(always)]
pub(crate) fn line_hits_rect(
    ox: f64,
    oy: f64,
    dx: f64,
    dy: f64,
    inv_dx: f64,
    inv_dy: f64,
    use_inv_x: bool,
    use_inv_y: bool,
    t_min: f64,
    t_max: f64,
    rect: &Rect,
) -> bool {
    let mut t0 = t_min;
    let mut t1 = t_max;
    if dx == 0.0 {
        if ox < rect.x0() || ox > rect.x1() {
            return false;
        }
    } else {
        let a = if use_inv_x {
            (rect.x0() - ox) * inv_dx
        } else {
            (rect.x0() - ox) / dx
        };
        let b = if use_inv_x {
            (rect.x1() - ox) * inv_dx
        } else {
            (rect.x1() - ox) / dx
        };
        let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
        if lo > t0 {
            t0 = lo;
        }
        if hi < t1 {
            t1 = hi;
        }
        if t0 > t1 && !close_enough(t0, t1) {
            return false;
        }
    }
    if dy == 0.0 {
        if oy < rect.y0() || oy > rect.y1() {
            return false;
        }
    } else {
        let a = if use_inv_y {
            (rect.y0() - oy) * inv_dy
        } else {
            (rect.y0() - oy) / dy
        };
        let b = if use_inv_y {
            (rect.y1() - oy) * inv_dy
        } else {
            (rect.y1() - oy) / dy
        };
        let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
        if lo > t0 {
            t0 = lo;
        }
        if hi < t1 {
            t1 = hi;
        }
    }
    if t0 <= t1 {
        return true;
    }
    close_enough(t0, t1)
}

/// Tolerancia relativa para no perder un roce exacto por el redondeo de las
/// divisiones; solo se consulta cuando los intervalos ya no se solapan.
#[inline(always)]
fn close_enough(t0: f64, t1: f64) -> bool {
    let scale = 1.0 + t0.abs().min(1e300) + t1.abs().min(1e300);
    t0 <= t1 + 1e-12 * scale
}

#[cfg(test)]
mod tests {
    use super::BoxIndex;
    use crate::geom::{Point, Rect};

    struct XorShift(u64);

    impl XorShift {
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }

        fn unit(&mut self) -> f64 {
            (self.next() >> 11) as f64 / (1u64 << 53) as f64
        }
    }

    /// Prueba independiente de intersección recta-caja por coordenadas normalizadas.
    fn hits_independent(origin: Point, dir: Point, t_min: f64, t_max: f64, rect: &Rect) -> bool {
        // Muestrea los extremos del intervalo y los cortes con los bordes de la caja.
        let mut ts = vec![t_min, t_max, 0.0];
        if dir.x != 0.0 {
            ts.push((rect.x0() - origin.x) / dir.x);
            ts.push((rect.x1() - origin.x) / dir.x);
        }
        if dir.y != 0.0 {
            ts.push((rect.y0() - origin.y) / dir.y);
            ts.push((rect.y1() - origin.y) / dir.y);
        }
        for &t in &ts {
            if t < t_min || t > t_max || !t.is_finite() {
                continue;
            }
            let p = Point::new(origin.x + dir.x * t, origin.y + dir.y * t);
            if rect.contains(p) {
                return true;
            }
        }
        // Si la recta es constante (dir nulo), basta el punto.
        if dir.x == 0.0 && dir.y == 0.0 {
            return rect.contains(origin);
        }
        false
    }

    #[test]
    fn never_omits_a_box() {
        let mut rng = XorShift(0x1234_5678_9abc_def1);
        for case in 0..200 {
            let count = 1 + (rng.next() as usize % 80);
            let boxes: Vec<Rect> = (0..count)
                .map(|_| {
                    let x = rng.unit() * 100.0 - 50.0;
                    let y = rng.unit() * 100.0 - 50.0;
                    let w = rng.unit() * 5.0;
                    let h = rng.unit() * 5.0;
                    Rect::new(x, y, x + w, y + h)
                })
                .collect();
            let index = BoxIndex::new(&boxes);
            let origin = Point::new(rng.unit() * 20.0 - 10.0, rng.unit() * 20.0 - 10.0);
            let mut dir = Point::new(rng.unit() * 2.0 - 1.0, rng.unit() * 2.0 - 1.0);
            if case % 7 == 0 {
                dir = Point::new(0.0, 1.0);
            }
            let t_min = if case % 3 == 0 {
                f64::NEG_INFINITY
            } else {
                rng.unit() * 20.0 - 10.0
            };
            let t_max = rng.unit() * 20.0 + 1.0;
            let mut seen = vec![false; boxes.len()];
            let mut duplicates = false;
            index.query(origin, dir, t_min, t_max, |i| {
                if seen[i] {
                    duplicates = true;
                }
                seen[i] = true;
            });
            assert!(!duplicates);
            for (i, rect) in boxes.iter().enumerate() {
                let expected = hits_independent(origin, dir, t_min, t_max, rect);
                if expected {
                    assert!(seen[i], "caja {i} omitida en el caso {case}");
                }
            }
        }
    }

    #[test]
    fn empty_and_single_box() {
        let empty = BoxIndex::new(&[]);
        let mut called = 0;
        empty.query(
            Point::new(0.0, 0.0),
            Point::new(1.0, 0.0),
            -1e9,
            1e9,
            |_| {
                called += 1;
            },
        );
        assert_eq!(called, 0);

        let boxes = [Rect::new(0.0, 0.0, 1.0, 1.0)];
        let index = BoxIndex::new(&boxes);
        let mut found = Vec::new();
        index.query(Point::new(-1.0, 0.5), Point::new(1.0, 0.0), 0.0, 3.0, |i| {
            found.push(i);
        });
        assert_eq!(found, vec![0]);
        found.clear();
        index.query(Point::new(-1.0, 2.0), Point::new(1.0, 0.0), 0.0, 3.0, |i| {
            found.push(i);
        });
        assert!(found.is_empty());
        // Tocar la esquina exacta cuenta.
        index.query(Point::new(-1.0, 1.0), Point::new(1.0, 0.0), 0.0, 3.0, |i| {
            found.push(i);
        });
        assert_eq!(found, vec![0]);
    }
}
