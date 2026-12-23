//! Pruebas de contraste y de casos concretos de la geometría del modo exacto.

use super::{BoxIndex, FillShape, MeshShape, Run, Scratch, StrokeShape};
use crate::geom::{Matrix, Point, Rect};
use crate::scene::{FillRule, LineCap, LineJoin, Segment, StrokeStyle};
use crate::shading::MeshVertex;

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

    fn range(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * self.unit()
    }

    fn index(&mut self, n: usize) -> usize {
        (self.next() as usize) % n
    }
}

fn covered_flags(shape: &FillShape, run: &Run<'_>, rule: FillRule) -> Vec<bool> {
    let mut scratch = Scratch::default();
    let mut ranges = Vec::new();
    shape.cover(run, rule, &mut scratch, &mut ranges);
    let mut flags = vec![false; run.t.len()];
    for range in ranges {
        for slot in &mut flags[range] {
            *slot = true;
        }
    }
    flags
}

fn cross_pt(a: Point, b: Point) -> f64 {
    a.x * b.y - a.y * b.x
}

fn sub_pt(a: Point, b: Point) -> Point {
    Point::new(a.x - b.x, a.y - b.y)
}

fn distance_segment(p: Point, a: Point, b: Point) -> f64 {
    let e = sub_pt(b, a);
    let len_sq = e.x * e.x + e.y * e.y;
    if len_sq == 0.0 {
        return (p.x - a.x).hypot(p.y - a.y);
    }
    let t = (((p.x - a.x) * e.x + (p.y - a.y) * e.y) / len_sq).clamp(0.0, 1.0);
    let q = Point::new(a.x + e.x * t, a.y + e.y * t);
    (p.x - q.x).hypot(p.y - q.y)
}

fn winding_number(edges: &[(Point, Point)], p: Point) -> i32 {
    let mut winding = 0;
    for &(a, b) in edges {
        if a.y <= p.y {
            if b.y > p.y && cross_pt(sub_pt(b, a), sub_pt(p, a)) > 0.0 {
                winding += 1;
            }
        } else if b.y <= p.y && cross_pt(sub_pt(b, a), sub_pt(p, a)) < 0.0 {
            winding -= 1;
        }
    }
    winding
}

fn random_run(rng: &mut XorShift, count: usize) -> (Point, Point, Vec<f64>) {
    let origin = Point::new(rng.range(-12.0, 12.0), rng.range(-12.0, 12.0));
    let angle = rng.range(0.0, std::f64::consts::TAU);
    let dir = Point::new(angle.cos(), angle.sin());
    let mut t = Vec::with_capacity(count);
    let mut current = rng.range(-15.0, 5.0);
    for _ in 0..count {
        t.push(current);
        current += rng.range(0.05, 2.5);
    }
    (origin, dir, t)
}

#[test]
fn run_transforms_and_slices() {
    let t = [0.0, 1.5, 4.0];
    let run = Run {
        origin: Point::new(1.0, 2.0),
        dir: Point::new(3.0, -1.0),
        t: &t,
    };
    let m = Matrix::new(2.0, 0.5, -1.0, 3.0, 4.0, -5.0);
    let transformed = run.transform(&m);
    for i in 0..t.len() {
        let p = m.apply(run.point(i));
        let q = transformed.point(i);
        assert!((p.x - q.x).abs() < 1e-12 && (p.y - q.y).abs() < 1e-12);
    }
    let sliced = run.slice(1..3);
    assert_eq!(sliced.t, &t[1..3]);
    assert_eq!(sliced.point(0), run.point(1));
}

#[test]
fn fill_rect_rule_and_open_subpath() {
    let mut builder = crate::scene::PathBuilder::new();
    builder.rect(Rect::new(0.0, 0.0, 10.0, 10.0));
    let shape = FillShape::new(builder.finish().segments()).expect("forma");
    let t: Vec<f64> = (0..41).map(|i| -5.0 + i as f64 * 0.5).collect();
    // Recta horizontal en y = 5: dentro para x en (0, 10).
    let run = Run {
        origin: Point::new(0.0, 5.0),
        dir: Point::new(1.0, 0.0),
        t: &t,
    };
    let flags = covered_flags(&shape, &run, FillRule::NonZero);
    for (i, &x) in t.iter().enumerate() {
        if x == 0.0 || x == 10.0 {
            continue;
        }
        let expected = x > 0.0 && x < 10.0;
        assert_eq!(flags[i], expected, "x={x}");
    }
    // Una serie de una sola muestra.
    let one = [7.0];
    let run_one = Run {
        origin: Point::new(0.0, 5.0),
        dir: Point::new(1.0, 0.0),
        t: &one,
    };
    assert_eq!(
        covered_flags(&shape, &run_one, FillRule::EvenOdd),
        vec![true]
    );
    // Un subtrazado abierto se cierra para rellenar.
    let mut open = crate::scene::PathBuilder::new();
    open.move_to(Point::new(0.0, 0.0));
    open.line_to(Point::new(10.0, 0.0));
    open.line_to(Point::new(0.0, 10.0));
    let shape_open = FillShape::new(open.finish().segments()).expect("forma");
    let inside = [1.0];
    let run_in = Run {
        origin: Point::new(0.0, 1.0),
        dir: Point::new(1.0, 0.0),
        t: &inside,
    };
    assert_eq!(
        covered_flags(&shape_open, &run_in, FillRule::NonZero),
        vec![true]
    );
    let outside = [9.5];
    let run_out = Run {
        origin: Point::new(0.0, 1.0),
        dir: Point::new(1.0, 0.0),
        t: &outside,
    };
    assert_eq!(
        covered_flags(&shape_open, &run_out, FillRule::NonZero),
        vec![false]
    );
}

#[test]
fn fill_matches_brute_force_random_polygons() {
    let mut rng = XorShift(0x9e37_79b9_7f4a_7c15);
    for case in 0..2500 {
        let vertex_count = 3 + rng.index(6);
        let points: Vec<Point> = (0..vertex_count)
            .map(|_| Point::new(rng.range(-6.0, 6.0), rng.range(-6.0, 6.0)))
            .collect();
        let mut builder = crate::scene::PathBuilder::new();
        builder.move_to(points[0]);
        for &p in &points[1..] {
            builder.line_to(p);
        }
        if case % 5 != 0 {
            builder.close();
        }
        let shape = FillShape::new(builder.finish().segments()).expect("forma");
        let mut edges: Vec<(Point, Point)> = Vec::new();
        for i in 0..points.len() {
            let a = points[i];
            let b = points[(i + 1) % points.len()];
            if a != b {
                edges.push((a, b));
            }
        }
        let sample_count = if case % 11 == 0 { 1 } else { 1 + rng.index(18) };
        let (origin, dir, t) = random_run(&mut rng, sample_count);
        let rule = if case % 2 == 0 {
            FillRule::NonZero
        } else {
            FillRule::EvenOdd
        };
        let run = Run { origin, dir, t: &t };
        let actual = covered_flags(&shape, &run, rule);
        for (i, &sample_t) in t.iter().enumerate() {
            let p = Point::new(origin.x + dir.x * sample_t, origin.y + dir.y * sample_t);
            if edges.iter().any(|&(a, b)| distance_segment(p, a, b) < 1e-9) {
                continue;
            }
            let winding = winding_number(&edges, p);
            let expected = match rule {
                FillRule::NonZero => winding != 0,
                FillRule::EvenOdd => winding & 1 != 0,
            };
            assert_eq!(
                actual[i], expected,
                "caso {case}, muestra {i}: p={p:?}, vueltas={winding}"
            );
        }
    }
}

#[test]
fn fill_line_through_vertex_has_zero_winding_outside_bbox() {
    let polygons: [Vec<Point>; 3] = [
        vec![
            Point::new(0.0, 0.0),
            Point::new(0.7, 0.2),
            Point::new(0.9, 0.8),
            Point::new(0.3, 0.9),
            Point::new(0.1, 0.5),
        ],
        vec![
            Point::new(1.0 / 3.0, 0.0),
            Point::new(4.0 / 3.0, 1.0 / 3.0),
            Point::new(1.0, 4.0 / 3.0),
            Point::new(1.0 / 3.0, 1.0),
            Point::new(0.0, 1.0 / 3.0),
        ],
        vec![
            Point::new(1e6 + 0.1, 1e6 + 0.2),
            Point::new(1e6 + 0.8, 1e6 + 0.1),
            Point::new(1e6 + 0.9, 1e6 + 0.7),
            Point::new(1e6 + 0.4, 1e6 + 0.9),
            Point::new(1e6 + 0.1, 1e6 + 0.5),
        ],
    ];
    let directions = [
        Point::new(1.0, 0.0),
        Point::new(0.0, 1.0),
        Point::new(0.6, 0.8),
    ];
    for (case, points) in polygons.iter().enumerate() {
        let mut builder = crate::scene::PathBuilder::new();
        builder.move_to(points[0]);
        for &p in &points[1..] {
            builder.line_to(p);
        }
        builder.close();
        let shape = FillShape::new(builder.finish().segments()).expect("forma");
        let mut min_x = f64::INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        for p in points {
            min_x = min_x.min(p.x);
            min_y = min_y.min(p.y);
            max_x = max_x.max(p.x);
            max_y = max_y.max(p.y);
        }
        let reach = 2.0 * ((max_x - min_x).hypot(max_y - min_y) + 1.0);
        let t = [-reach, -reach / 2.0, reach / 2.0, reach];
        for &vertex in points {
            for &dir in &directions {
                let run = Run {
                    origin: vertex,
                    dir,
                    t: &t,
                };
                let flags = covered_flags(&shape, &run, FillRule::NonZero);
                assert!(
                    flags.iter().all(|&covered| !covered),
                    "caso {case}, vértice {vertex:?}, dirección {dir:?}: {flags:?}"
                );
                let flags = covered_flags(&shape, &run, FillRule::EvenOdd);
                assert!(
                    flags.iter().all(|&covered| !covered),
                    "par caso {case}, vértice {vertex:?}, dirección {dir:?}: {flags:?}"
                );
            }
        }
    }
}

#[test]
fn fill_curves_are_covered_inside() {
    let mut builder = crate::scene::PathBuilder::new();
    builder.move_to(Point::new(0.0, 0.0));
    builder.cubic_to(
        Point::new(0.0, 10.0),
        Point::new(10.0, 10.0),
        Point::new(10.0, 0.0),
    );
    builder.close();
    let shape = FillShape::new(builder.finish().segments()).expect("forma");
    let check = |x: f64, y: f64| {
        let t = [0.0];
        let run = Run {
            origin: Point::new(x, y),
            dir: Point::new(1.0, 0.0),
            t: &t,
        };
        covered_flags(&shape, &run, FillRule::NonZero)[0]
    };
    assert!(check(5.0, 2.0));
    assert!(check(5.0, 6.0));
    assert!(!check(5.0, 8.0));
    assert!(!check(-0.5, 5.0));
    assert!(!check(5.0, -0.1));
}

// ---------- Trazo ----------

fn make_segments(subpaths: &[(Vec<Point>, bool)]) -> Vec<Segment> {
    let mut out = Vec::new();
    for (points, closed) in subpaths {
        let Some(first) = points.first() else {
            continue;
        };
        out.push(Segment::Move(*first));
        for &p in &points[1..] {
            out.push(Segment::Line(p));
        }
        if *closed {
            out.push(Segment::Close);
        }
    }
    out
}

fn style_with(
    width: f64,
    cap: LineCap,
    join: LineJoin,
    miter_limit: f64,
    dash: Vec<f64>,
    dash_phase: f64,
) -> StrokeStyle {
    StrokeStyle {
        width,
        cap,
        join,
        miter_limit,
        dash,
        dash_phase,
    }
}

fn point_covered(shape: &StrokeShape, p: Point) -> bool {
    let run = Run {
        origin: p,
        dir: Point::new(1.0, 0.0),
        t: &[0.0],
    };
    let mut scratch = Scratch::default();
    let mut ranges = Vec::new();
    shape.cover(&run, &mut scratch, &mut ranges);
    !ranges.is_empty()
}

fn point_in_convex(poly: &[Point], p: Point) -> bool {
    let n = poly.len();
    let mut area = 0.0;
    for i in 0..n {
        area += poly[i].x * poly[(i + 1) % n].y - poly[i].y * poly[(i + 1) % n].x;
    }
    if area == 0.0 {
        return false;
    }
    let sign = if area > 0.0 { 1.0 } else { -1.0 };
    for i in 0..n {
        let a = poly[i];
        let b = poly[(i + 1) % n];
        let c = cross_pt(sub_pt(b, a), sub_pt(p, a));
        if c * sign < -1e-12 {
            return false;
        }
    }
    true
}

fn model_join_contains(
    p: Point,
    vertex: Point,
    d1: Point,
    d2: Point,
    r: f64,
    join: LineJoin,
    miter_limit: f64,
) -> bool {
    let turn = cross_pt(d1, d2);
    let cos_turn = d1.x * d2.x + d1.y * d2.y;
    if turn == 0.0 {
        if cos_turn > 0.0 {
            return false;
        }
        return join == LineJoin::Round && (p.x - vertex.x).hypot(p.y - vertex.y) <= r;
    }
    let n1 = Point::new(-d1.y, d1.x);
    let n2 = Point::new(-d2.y, d2.x);
    let side = if turn > 0.0 { -1.0 } else { 1.0 };
    let outer1 = Point::new(vertex.x + n1.x * r * side, vertex.y + n1.y * r * side);
    let outer2 = Point::new(vertex.x + n2.x * r * side, vertex.y + n2.y * r * side);
    match join {
        LineJoin::Round => (p.x - vertex.x).hypot(p.y - vertex.y) <= r,
        LineJoin::Bevel => point_in_convex(&[vertex, outer1, outer2], p),
        LineJoin::Miter => {
            let cos_half = ((1.0 + cos_turn) * 0.5).max(0.0).sqrt();
            if cos_half > 0.0 && 1.0 / cos_half <= miter_limit {
                let denom = 1.0 + cos_turn;
                if denom > 0.0 {
                    let tip = Point::new(
                        vertex.x + (outer1.x - vertex.x + outer2.x - vertex.x) / denom,
                        vertex.y + (outer1.y - vertex.y + outer2.y - vertex.y) / denom,
                    );
                    return point_in_convex(&[vertex, outer1, tip, outer2], p);
                }
            }
            point_in_convex(&[vertex, outer1, outer2], p)
        }
    }
}

fn model_cap_contains(point: Point, vertex: Point, dir_out: Point, r: f64, cap: LineCap) -> bool {
    match cap {
        LineCap::Butt => false,
        LineCap::Round => {
            let dx = point.x - vertex.x;
            let dy = point.y - vertex.y;
            dx * dir_out.x + dy * dir_out.y >= 0.0 && dx.hypot(dy) <= r
        }
        LineCap::Square => {
            let dx = point.x - vertex.x;
            let dy = point.y - vertex.y;
            let u = dx * dir_out.x + dy * dir_out.y;
            let v = dx * -dir_out.y + dy * dir_out.x;
            u >= 0.0 && u <= r && v.abs() <= r
        }
    }
}

/// Modelo punto a punto de un subtrazado abierto recto con extremos y uniones.
fn model_open_polyline(
    points: &[Point],
    closed: bool,
    r: f64,
    cap: LineCap,
    join: LineJoin,
    miter_limit: f64,
    p: Point,
) -> bool {
    let mut verts: Vec<Point> = Vec::new();
    for &q in points {
        if verts.last() != Some(&q) {
            verts.push(q);
        }
    }
    if closed && verts.len() > 1 && verts.last() == verts.first() {
        verts.pop();
    }
    if verts.len() < 2 {
        return false;
    }
    let mut dirs = Vec::new();
    let mut lens = Vec::new();
    let seg_count = if closed { verts.len() } else { verts.len() - 1 };
    for i in 0..seg_count {
        let a = verts[i];
        let b = verts[(i + 1) % verts.len()];
        let dx = b.x - a.x;
        let dy = b.y - a.y;
        let len = dx.hypot(dy);
        if len == 0.0 {
            continue;
        }
        dirs.push(Point::new(dx / len, dy / len));
        lens.push(len);
        let rel = Point::new(p.x - a.x, p.y - a.y);
        let u = rel.x * dirs.last().unwrap().x + rel.y * dirs.last().unwrap().y;
        let v = dirs.last().unwrap().x * rel.y - dirs.last().unwrap().y * rel.x;
        if u >= 0.0 && u <= len && v.abs() <= r {
            return true;
        }
    }
    if closed {
        for i in 0..dirs.len() {
            let prev = (i + dirs.len() - 1) % dirs.len();
            let vertex = verts[i];
            if model_join_contains(p, vertex, dirs[prev], dirs[i], r, join, miter_limit) {
                return true;
            }
        }
    } else {
        let first = verts[0];
        let last = *verts.last().unwrap();
        if model_cap_contains(p, first, Point::new(-dirs[0].x, -dirs[0].y), r, cap) {
            return true;
        }
        if model_cap_contains(p, last, *dirs.last().unwrap(), r, cap) {
            return true;
        }
        for i in 1..dirs.len() {
            let vertex = verts[i];
            if model_join_contains(p, vertex, dirs[i - 1], dirs[i], r, join, miter_limit) {
                return true;
            }
        }
    }
    false
}

fn raw_on_intervals(dash: &[f64]) -> (f64, Vec<(f64, f64)>) {
    let mut values = dash.to_vec();
    if values.len() % 2 == 1 {
        values.extend_from_slice(dash);
    }
    let mut period = 0.0;
    for &v in &values {
        period += v;
    }
    let mut cursor = 0.0;
    let mut intervals = Vec::new();
    for pair in values.as_chunks::<2>().0 {
        let a = cursor;
        let b = cursor + pair[0];
        if b > a {
            intervals.push((a, b));
        }
        cursor = b + pair[1];
    }
    (period, intervals)
}

fn extract_dash_piece(points: &[Point], closed: bool, s0: f64, s1: f64) -> Vec<Point> {
    let mut verts: Vec<Point> = Vec::new();
    for &q in points {
        if verts.last() != Some(&q) {
            verts.push(q);
        }
    }
    if closed && verts.len() > 1 && verts.last() == verts.first() {
        verts.pop();
    }
    let mut arc_verts: Vec<(f64, Point)> = Vec::new();
    let mut arc = 0.0;
    arc_verts.push((0.0, verts[0]));
    let seg_count = if closed { verts.len() } else { verts.len() - 1 };
    for i in 0..seg_count {
        let a = verts[i];
        let b = verts[(i + 1) % verts.len()];
        let len = (b.x - a.x).hypot(b.y - a.y);
        if len == 0.0 {
            continue;
        }
        arc += len;
        arc_verts.push((arc, b));
    }
    let total = arc;
    if total == 0.0 {
        return Vec::new();
    }
    let mut piece = Vec::new();
    let point_at = |s: f64| -> Point {
        let s = s.clamp(0.0, total);
        for pair in arc_verts.windows(2) {
            let (arc0, p0) = pair[0];
            let (arc1, p1) = pair[1];
            if s <= arc1 || (pair[1].0 == total && s <= total) {
                let len = arc1 - arc0;
                if len == 0.0 {
                    return p1;
                }
                let t = ((s - arc0) / len).clamp(0.0, 1.0);
                return Point::new(p0.x + (p1.x - p0.x) * t, p0.y + (p1.y - p0.y) * t);
            }
        }
        verts.last().copied().unwrap_or(verts[0])
    };
    piece.push(point_at(s0));
    for &(arc_v, vertex) in &arc_verts[1..arc_verts.len() - 1] {
        if arc_v > s0 + 1e-12 && arc_v < s1 - 1e-12 {
            piece.push(vertex);
        }
    }
    piece.push(point_at(s1));
    piece
}

fn model_dashed(subpaths: &[(Vec<Point>, bool)], style: &StrokeStyle, p: Point) -> bool {
    let r = style.width * 0.5;
    if style.dash.is_empty() {
        return subpaths.iter().any(|(points, closed)| {
            model_open_polyline(
                points,
                *closed,
                r,
                style.cap,
                style.join,
                style.miter_limit,
                p,
            )
        });
    }
    let (period, on_intervals) = raw_on_intervals(&style.dash);
    for (points, closed) in subpaths {
        let verts: Vec<Point> = {
            let mut v: Vec<Point> = Vec::new();
            for &q in points {
                if v.last() != Some(&q) {
                    v.push(q);
                }
            }
            if *closed && v.len() > 1 && v.last() == v.first() {
                v.pop();
            }
            v
        };
        let mut total = 0.0;
        if verts.len() >= 2 {
            let seg_count = if *closed {
                verts.len()
            } else {
                verts.len() - 1
            };
            for i in 0..seg_count {
                let a = verts[i];
                let b = verts[(i + 1) % verts.len()];
                total += (b.x - a.x).hypot(b.y - a.y);
            }
        }
        if total == 0.0 {
            if verts.len() == 1 {
                let on = style.dash_phase.rem_euclid(period)
                    < on_intervals.first().map(|iv| iv.1).unwrap_or(0.0);
                if on
                    && model_open_polyline(
                        &verts,
                        false,
                        r,
                        style.cap,
                        style.join,
                        style.miter_limit,
                        p,
                    )
                {
                    return true;
                }
            }
            continue;
        }
        let phase = style.dash_phase;
        let k_min = ((phase) / period).floor() as i64 - 1;
        let k_max = ((total + phase) / period).ceil() as i64 + 1;
        let mut arc_ranges = Vec::new();
        for k in k_min..=k_max {
            for &(a, b) in &on_intervals {
                let start = a + k as f64 * period - phase;
                let end = b + k as f64 * period - phase;
                let lo = start.max(0.0);
                let hi = end.min(total);
                if hi > lo {
                    arc_ranges.push((lo, hi));
                }
            }
        }
        arc_ranges.sort_by(|x, y| x.0.total_cmp(&y.0));
        let mut merged: Vec<(f64, f64)> = Vec::new();
        for (a, b) in arc_ranges {
            if let Some(last) = merged.last_mut()
                && a <= last.1
            {
                last.1 = last.1.max(b);
            } else {
                merged.push((a, b));
            }
        }
        for (s0, s1) in merged {
            let piece = extract_dash_piece(&verts, *closed, s0, s1);
            if piece.len() >= 2
                && model_open_polyline(
                    &piece,
                    false,
                    r,
                    style.cap,
                    style.join,
                    style.miter_limit,
                    p,
                )
            {
                return true;
            }
        }
    }
    false
}

#[test]
fn stroke_thin_far_from_origin_with_and_without_dashes() {
    let points = vec![Point::new(1e6, 0.0), Point::new(1e6, 10.0)];
    let segments = make_segments(&[(points, false)]);
    let solid = style_with(1e-9, LineCap::Butt, LineJoin::Miter, 10.0, Vec::new(), 0.0);
    let shape = StrokeShape::new(segments.clone().into_iter(), &solid).expect("trazo fino");
    assert!(point_covered(&shape, Point::new(1e6, 5.0)));
    assert!(!point_covered(&shape, Point::new(1e6 + 1e-8, 5.0)));

    let dashed = style_with(
        1e-9,
        LineCap::Butt,
        LineJoin::Miter,
        10.0,
        vec![4.0, 2.0],
        0.0,
    );
    let shape = StrokeShape::new(segments.into_iter(), &dashed).expect("trazo fino con guiones");
    assert!(point_covered(&shape, Point::new(1e6, 1.0)));
    assert!(!point_covered(&shape, Point::new(1e6, 5.0)));
}

#[test]
fn stroke_extreme_coordinates_do_not_panic() {
    let huge = make_segments(&[(
        vec![Point::new(1e150, 1e150), Point::new(1e150 + 1e140, 1e150)],
        false,
    )]);
    let style = style_with(4e139, LineCap::Butt, LineJoin::Miter, 10.0, Vec::new(), 0.0);
    let shape = StrokeShape::new(huge.into_iter(), &style).expect("trazo enorme");
    assert!(point_covered(&shape, Point::new(1e150 + 5e139, 1e150)));

    let tiny = make_segments(&[(
        vec![Point::new(1e-150, 1e-150), Point::new(2e-150, 1e-150)],
        false,
    )]);
    let style = style_with(
        4e-151,
        LineCap::Butt,
        LineJoin::Miter,
        10.0,
        Vec::new(),
        0.0,
    );
    let shape = StrokeShape::new(tiny.into_iter(), &style).expect("trazo diminuto");
    assert!(point_covered(&shape, Point::new(1.5e-150, 1e-150)));

    // Ancho por debajo del ulp en x = 1e6: el rectángulo degenera y no pinta.
    let degenerate = make_segments(&[(vec![Point::new(1e6, 0.0), Point::new(1e6, 10.0)], false)]);
    let style = style_with(
        1e-12,
        LineCap::Square,
        LineJoin::Miter,
        10.0,
        vec![2.0, 1.0],
        0.0,
    );
    let shape = StrokeShape::new(degenerate.into_iter(), &style).expect("trazo degenerado");
    assert!(!point_covered(&shape, Point::new(1e6, 1.0)));
}

#[test]
fn stroke_caps_and_lateral_extent() {
    let path = [(vec![Point::new(0.0, 0.0), Point::new(10.0, 0.0)], false)];
    let segments = make_segments(&path);
    for cap in [LineCap::Butt, LineCap::Round, LineCap::Square] {
        let style = style_with(2.0, cap, LineJoin::Miter, 10.0, Vec::new(), 0.0);
        let shape = StrokeShape::new(segments.clone().into_iter(), &style).expect("trazo");
        assert!(point_covered(&shape, Point::new(5.0, 0.9)));
        assert!(!point_covered(&shape, Point::new(5.0, 1.1)));
        let tip = Point::new(-0.5, 0.0);
        match cap {
            LineCap::Butt => assert!(!point_covered(&shape, tip)),
            LineCap::Round | LineCap::Square => assert!(point_covered(&shape, tip)),
        }
        let corner = Point::new(-0.8, 0.8);
        match cap {
            LineCap::Butt => assert!(!point_covered(&shape, corner)),
            LineCap::Round => assert!(!point_covered(&shape, corner)),
            LineCap::Square => assert!(point_covered(&shape, corner)),
        }
    }
    let lone_move = make_segments(&[(vec![Point::new(2.0, 3.0)], false)]);
    for cap in [LineCap::Butt, LineCap::Round, LineCap::Square] {
        let style = style_with(2.0, cap, LineJoin::Miter, 10.0, Vec::new(), 0.0);
        let shape = StrokeShape::new(lone_move.clone().into_iter(), &style).expect("trazo");
        assert!(!point_covered(&shape, Point::new(2.0, 3.0)));
        assert!(!point_covered(&shape, Point::new(2.6, 3.0)));
    }
    let zero = make_segments(&[(vec![Point::new(2.0, 3.0), Point::new(2.0, 3.0)], false)]);
    for cap in [LineCap::Butt, LineCap::Round, LineCap::Square] {
        let style = style_with(2.0, cap, LineJoin::Miter, 10.0, Vec::new(), 0.0);
        let shape = StrokeShape::new(zero.clone().into_iter(), &style).expect("trazo");
        let expected = Point::new(2.6, 3.0);
        let diagonal = Point::new(2.8, 3.8);
        match cap {
            LineCap::Butt | LineCap::Square => {
                assert!(!point_covered(&shape, expected));
                assert!(!point_covered(&shape, diagonal));
            }
            LineCap::Round => {
                assert!(point_covered(&shape, expected));
                assert!(!point_covered(&shape, diagonal));
            }
        }
    }
}

#[test]
fn stroke_closed_single_point_paints_only_with_round_cap() {
    let center = Point::new(2.0, 3.0);
    let single_closed = vec![Segment::Move(center), Segment::Close];
    let repeated_closed = make_segments(&[(vec![center, center, center], true)]);
    for segments in [single_closed, repeated_closed] {
        for dash in [Vec::new(), vec![3.0, 5.0]] {
            for cap in [LineCap::Butt, LineCap::Round, LineCap::Square] {
                let style = style_with(2.0, cap, LineJoin::Miter, 10.0, dash.clone(), 0.0);
                let shape = StrokeShape::new(segments.clone().into_iter(), &style).expect("trazo");
                let inside = Point::new(2.6, 3.0);
                match cap {
                    LineCap::Butt | LineCap::Square => {
                        assert!(!point_covered(&shape, center), "{cap:?} {dash:?}");
                        assert!(!point_covered(&shape, inside), "{cap:?} {dash:?}");
                    }
                    LineCap::Round => {
                        assert!(point_covered(&shape, center), "{cap:?} {dash:?}");
                        assert!(point_covered(&shape, inside), "{cap:?} {dash:?}");
                        assert!(
                            !point_covered(&shape, Point::new(3.1, 3.0)),
                            "{cap:?} {dash:?}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn stroke_joins_and_miter_limit() {
    let path = [(
        vec![
            Point::new(0.0, 0.0),
            Point::new(10.0, 0.0),
            Point::new(10.0, 10.0),
        ],
        false,
    )];
    let segments = make_segments(&path);
    let near_tip = Point::new(10.8, -0.8);
    for (join, limit, expected) in [
        (LineJoin::Miter, 2.0, true),
        (LineJoin::Miter, 1.2, false),
        (LineJoin::Bevel, 10.0, false),
        (LineJoin::Round, 10.0, false),
    ] {
        let style = style_with(2.0, LineCap::Butt, join, limit, Vec::new(), 0.0);
        let shape = StrokeShape::new(segments.clone().into_iter(), &style).expect("trazo");
        assert_eq!(
            point_covered(&shape, near_tip),
            expected,
            "{join:?} {limit}"
        );
    }
    let round_style = style_with(2.0, LineCap::Butt, LineJoin::Round, 10.0, Vec::new(), 0.0);
    let round_shape = StrokeShape::new(segments.clone().into_iter(), &round_style).expect("trazo");
    assert!(point_covered(&round_shape, Point::new(10.5, -0.5)));
    assert!(!point_covered(&round_shape, Point::new(10.8, -0.8)));
    // Un subtrazado cerrado une en el cierre y no tiene extremos.
    let closed = make_segments(&[(
        vec![
            Point::new(0.0, 0.0),
            Point::new(10.0, 0.0),
            Point::new(10.0, 10.0),
            Point::new(0.0, 10.0),
        ],
        true,
    )]);
    let miter_style = style_with(2.0, LineCap::Butt, LineJoin::Miter, 10.0, Vec::new(), 0.0);
    let closed_shape = StrokeShape::new(closed.into_iter(), &miter_style).expect("trazo");
    assert!(point_covered(&closed_shape, Point::new(-0.8, -0.8)));
    assert!(!point_covered(&closed_shape, Point::new(-1.5, 5.0)));
}

#[test]
fn stroke_dashes_phase_and_odd_vector() {
    let path = [(vec![Point::new(0.0, 0.0), Point::new(10.0, 0.0)], false)];
    let segments = make_segments(&path);
    let style = style_with(
        2.0,
        LineCap::Butt,
        LineJoin::Miter,
        10.0,
        vec![3.0, 2.0],
        0.0,
    );
    let shape = StrokeShape::new(segments.clone().into_iter(), &style).expect("trazo");
    assert!(point_covered(&shape, Point::new(1.0, 0.0)));
    assert!(!point_covered(&shape, Point::new(4.0, 0.0)));
    assert!(point_covered(&shape, Point::new(6.0, 0.0)));
    assert!(!point_covered(&shape, Point::new(9.0, 0.0)));
    let phased = style_with(
        2.0,
        LineCap::Butt,
        LineJoin::Miter,
        10.0,
        vec![3.0, 2.0],
        1.5,
    );
    let phased_shape = StrokeShape::new(segments.clone().into_iter(), &phased).expect("trazo");
    // Con fase 1.5 se enciende de 0 a 1.5, se apaga hasta 3.5, y así.
    assert!(point_covered(&phased_shape, Point::new(0.5, 0.0)));
    assert!(!point_covered(&phased_shape, Point::new(2.0, 0.0)));
    assert!(point_covered(&phased_shape, Point::new(4.0, 0.0)));
    let odd = style_with(
        2.0,
        LineCap::Butt,
        LineJoin::Miter,
        10.0,
        vec![2.0, 1.0, 1.0],
        0.0,
    );
    let odd_shape = StrokeShape::new(segments.clone().into_iter(), &odd).expect("trazo");
    // [2,1,1] impar se repite: [2,1,1,2,1,1], periodo 8.
    assert!(point_covered(&odd_shape, Point::new(1.0, 0.0)));
    assert!(!point_covered(&odd_shape, Point::new(2.5, 0.0)));
    assert!(point_covered(&odd_shape, Point::new(3.5, 0.0)));
    assert!(!point_covered(&odd_shape, Point::new(5.0, 0.0)));
    assert!(point_covered(&odd_shape, Point::new(6.5, 0.0)));
    assert!(!point_covered(&odd_shape, Point::new(7.5, 0.0)));
    assert!(point_covered(&odd_shape, Point::new(8.5, 0.0)));
    // Los extremos también se aplican a los extremos de cada guion.
    let rounded = style_with(
        2.0,
        LineCap::Round,
        LineJoin::Miter,
        10.0,
        vec![3.0, 5.0],
        0.0,
    );
    let rounded_shape = StrokeShape::new(segments.clone().into_iter(), &rounded).expect("trazo");
    assert!(point_covered(&rounded_shape, Point::new(3.5, 0.0)));
    assert!(!point_covered(&rounded_shape, Point::new(4.6, 0.0)));
    let butt = style_with(
        2.0,
        LineCap::Butt,
        LineJoin::Miter,
        10.0,
        vec![3.0, 5.0],
        0.0,
    );
    let butt_shape = StrokeShape::new(segments.clone().into_iter(), &butt).expect("trazo");
    assert!(!point_covered(&butt_shape, Point::new(3.5, 0.0)));
    let square = style_with(
        2.0,
        LineCap::Square,
        LineJoin::Miter,
        10.0,
        vec![3.0, 5.0],
        0.0,
    );
    let square_shape = StrokeShape::new(segments.into_iter(), &square).expect("trazo");
    assert!(point_covered(&square_shape, Point::new(3.9, 0.9)));
}

#[test]
fn stroke_fine_dashes_fraction() {
    let segments = make_segments(&[(vec![Point::new(0.0, 0.0), Point::new(1000.0, 0.0)], false)]);
    let style = style_with(
        1.0,
        LineCap::Butt,
        LineJoin::Miter,
        10.0,
        vec![1.3e-6, 0.7e-6],
        0.0,
    );
    let shape = StrokeShape::new(segments.into_iter(), &style).expect("trazo");
    let samples = 100_000usize;
    let t: Vec<f64> = (0..samples)
        .map(|i| (i as f64 + 0.5) * 1000.0 / (samples as f64 - 1.0))
        .collect();
    let run = Run {
        origin: Point::new(0.0, 0.0),
        dir: Point::new(1.0, 0.0),
        t: &t,
    };
    let mut scratch = Scratch::default();
    let mut ranges = Vec::new();
    shape.cover(&run, &mut scratch, &mut ranges);
    let covered: usize = ranges.iter().map(|r| r.end - r.start).sum();
    let fraction = covered as f64 / samples as f64;
    assert!(
        (fraction - 0.65).abs() <= 0.01,
        "fracción cubierta {fraction}"
    );
}

#[test]
fn stroke_errors() {
    let segments: Vec<Segment> = Vec::new();
    let zero_width = style_with(0.0, LineCap::Butt, LineJoin::Miter, 10.0, Vec::new(), 0.0);
    assert!(matches!(
        StrokeShape::new(segments.clone().into_iter(), &zero_width),
        Err(crate::error::Error::Unsupported(_))
    ));
    let negative = style_with(
        1.0,
        LineCap::Butt,
        LineJoin::Miter,
        10.0,
        vec![-1.0, 2.0],
        0.0,
    );
    assert!(matches!(
        StrokeShape::new(segments.clone().into_iter(), &negative),
        Err(crate::error::Error::Invalid(_))
    ));
    let all_zero = style_with(
        1.0,
        LineCap::Butt,
        LineJoin::Miter,
        10.0,
        vec![0.0, 0.0],
        0.0,
    );
    assert!(matches!(
        StrokeShape::new(segments.clone().into_iter(), &all_zero),
        Err(crate::error::Error::Invalid(_))
    ));
    let odd_zero = style_with(1.0, LineCap::Butt, LineJoin::Miter, 10.0, vec![0.0], 0.0);
    assert!(matches!(
        StrokeShape::new(segments.into_iter(), &odd_zero),
        Err(crate::error::Error::Invalid(_))
    ));
}

#[test]
fn stroke_zero_length_dashes_depend_on_cap() {
    let segments = || make_segments(&[(vec![Point::new(0.0, 0.0), Point::new(10.0, 0.0)], false)]);
    let butt = style_with(
        2.0,
        LineCap::Butt,
        LineJoin::Miter,
        10.0,
        vec![0.0, 2.0],
        0.0,
    );
    let shape = StrokeShape::new(segments().into_iter(), &butt).expect("butt con guion cero");
    assert!(!point_covered(&shape, Point::new(1.0, 0.0)));

    for cap in [LineCap::Round, LineCap::Square] {
        for dash in [vec![0.0, 2.0], vec![1.0, 1.0, 0.0, 1.0]] {
            let style = style_with(2.0, cap, LineJoin::Miter, 10.0, dash, 0.0);
            let shape = StrokeShape::new(segments().into_iter(), &style).expect("punto");
            assert!(point_covered(&shape, Point::new(0.0, 0.5)));
        }
        let solid = style_with(2.0, cap, LineJoin::Miter, 10.0, vec![1.0, 0.0], 0.0);
        let shape = StrokeShape::new(segments().into_iter(), &solid).expect("hueco cero");
        assert!(point_covered(&shape, Point::new(5.0, 0.0)));
    }
}

#[test]
fn stroke_matches_point_model_random() {
    let mut rng = XorShift(0x2545_f491_4f6c_dd1d);
    let caps = [LineCap::Butt, LineCap::Round, LineCap::Square];
    let joins = [LineJoin::Miter, LineJoin::Round, LineJoin::Bevel];
    for case in 0..450 {
        let subpath_count = 1 + rng.index(2);
        let mut subpaths: Vec<(Vec<Point>, bool)> = Vec::new();
        for _ in 0..subpath_count {
            let count = if case % 23 == 0 { 1 } else { 2 + rng.index(4) };
            let closed = count >= 2 && rng.index(3) == 0;
            let mut points = Vec::new();
            for _ in 0..count {
                points.push(Point::new(rng.range(-8.0, 8.0), rng.range(-8.0, 8.0)));
            }
            subpaths.push((points, closed));
        }
        let width = rng.range(0.2, 2.4);
        let cap = caps[rng.index(caps.len())];
        let join = joins[rng.index(joins.len())];
        let miter_limit = [1.0, 1.5, 2.0, 4.0, 10.0][rng.index(5)];
        let (dash, phase) = match case % 4 {
            0 => (Vec::new(), 0.0),
            1 => (
                vec![rng.range(0.5, 3.0), rng.range(0.5, 3.0)],
                rng.range(0.0, 4.0),
            ),
            2 => (
                vec![
                    rng.range(0.5, 2.5),
                    rng.range(0.3, 2.0),
                    rng.range(0.5, 2.5),
                ],
                rng.range(0.0, 4.0),
            ),
            _ => (
                vec![
                    rng.range(0.4, 2.0),
                    rng.range(0.3, 1.5),
                    rng.range(0.4, 2.0),
                    rng.range(0.3, 1.5),
                ],
                rng.range(-3.0, 3.0),
            ),
        };
        // Los subtrazados cerrados con guiones y fase arbitraria tienen una
        // convención de empalme en el cierre; aquí se contrastan sin guiones.
        let effective_dash = if gap_dash_skip(&subpaths, case) {
            Vec::new()
        } else {
            dash
        };
        let style = style_with(width, cap, join, miter_limit, effective_dash, phase);
        let segments = make_segments(&subpaths);
        let shape = StrokeShape::new(segments.into_iter(), &style).expect("trazo");
        for sample in 0..18 {
            let p = if sample < 10 {
                let (points, _) = &subpaths[0];
                let base = points[rng.index(points.len())];
                Point::new(
                    base.x + rng.range(-width, width),
                    base.y + rng.range(-width, width),
                )
            } else {
                Point::new(rng.range(-9.0, 9.0), rng.range(-9.0, 9.0))
            };
            let expected = model_dashed(&subpaths, &style, p);
            let actual = point_covered(&shape, p);
            assert_eq!(
                actual, expected,
                "caso {case} muestra {sample} p={p:?} estilo={style:?}"
            );
        }
    }
}

fn gap_dash_skip(subpaths: &[(Vec<Point>, bool)], case: usize) -> bool {
    if case.is_multiple_of(4) {
        return false;
    }
    subpaths.iter().any(|(_, closed)| *closed)
}

// ---------- Malla ----------

fn brute_mesh_color(
    columns: usize,
    rows: usize,
    vertices: &[MeshVertex],
    p: Point,
) -> Option<[f32; 3]> {
    let mut best: Option<u32> = None;
    let cells_x = columns - 1;
    let cells_y = rows - 1;
    for cell_y in 0..cells_y {
        for cell_x in 0..cells_x {
            let row0 = cell_y * columns;
            let row1 = row0 + columns;
            let idx00 = row0 + cell_x;
            let idx10 = idx00 + 1;
            let idx01 = row1 + cell_x;
            let idx11 = idx01 + 1;
            let cell_index = cell_y * cells_x + cell_x;
            let tri_a = (cell_index * 2) as u32;
            let tri_b = tri_a + 1;
            let candidates = [(tri_a, idx00, idx01, idx10), (tri_b, idx01, idx10, idx11)];
            for (tri, ia, ib, ic) in candidates {
                if triangle_covers(vertices[ia], vertices[ib], vertices[ic], p) {
                    best = Some(tri);
                }
            }
        }
    }
    best.map(|tri| {
        let cell = (tri / 2) as usize;
        let second = tri & 1 != 0;
        let cell_y = cell / cells_x;
        let cell_x = cell % cells_x;
        let row0 = cell_y * columns;
        let row1 = row0 + columns;
        let idx00 = row0 + cell_x;
        let idx10 = idx00 + 1;
        let idx01 = row1 + cell_x;
        let idx11 = idx01 + 1;
        let (a, b, c) = if second {
            (vertices[idx01], vertices[idx10], vertices[idx11])
        } else {
            (vertices[idx00], vertices[idx01], vertices[idx10])
        };
        let ax = a.x as f64;
        let ay = a.y as f64;
        let bx = b.x as f64;
        let by = b.y as f64;
        let cx = c.x as f64;
        let cy = c.y as f64;
        let d = (bx - ax) * (cy - ay) - (by - ay) * (cx - ax);
        let n0 = (bx - p.x) * (cy - p.y) - (by - p.y) * (cx - p.x);
        let n1 = (cx - p.x) * (ay - p.y) - (cy - p.y) * (ax - p.x);
        let n2 = (ax - p.x) * (by - p.y) - (ay - p.y) * (bx - p.x);
        let w0 = n0 / d;
        let w1 = n1 / d;
        let w2 = n2 / d;
        let mut rgb = [0.0f32; 3];
        for ch in 0..3 {
            let v = w0 * (a.color[ch] as f64 / 255.0)
                + w1 * (b.color[ch] as f64 / 255.0)
                + w2 * (c.color[ch] as f64 / 255.0);
            rgb[ch] = (v as f32).clamp(0.0, 1.0);
        }
        rgb
    })
}

fn triangle_covers(a: MeshVertex, b: MeshVertex, c: MeshVertex, p: Point) -> bool {
    let ax = a.x as f64;
    let ay = a.y as f64;
    let bx = b.x as f64;
    let by = b.y as f64;
    let cx = c.x as f64;
    let cy = c.y as f64;
    let d = (bx - ax) * (cy - ay) - (by - ay) * (cx - ax);
    if d == 0.0 {
        return false;
    }
    let n0 = (bx - p.x) * (cy - p.y) - (by - p.y) * (cx - p.x);
    let n1 = (cx - p.x) * (ay - p.y) - (cy - p.y) * (ax - p.x);
    let n2 = (ax - p.x) * (by - p.y) - (ay - p.y) * (bx - p.x);
    if d > 0.0 {
        n0 >= 0.0 && n1 >= 0.0 && n2 >= 0.0
    } else {
        n0 <= 0.0 && n1 <= 0.0 && n2 <= 0.0
    }
}

#[test]
fn mesh_matches_brute_force_folded() {
    let mut rng = XorShift(0xdead_beef_1234_5678);
    let columns = 20u32;
    let rows = 20u32;
    let mut vertices = Vec::new();
    for j in 0..rows {
        for i in 0..columns {
            let x = ((i as f64) * 0.9).sin() * 3.0 + (j as f64) * 0.15;
            let y = ((j as f64) * 1.1).cos() * 3.0 - (i as f64) * 0.1;
            vertices.push(MeshVertex {
                x: x as f32,
                y: y as f32,
                color: [
                    rng.index(256) as u8,
                    rng.index(256) as u8,
                    rng.index(256) as u8,
                ],
            });
        }
    }
    // Hacemos degeneradas dos celdas colineales.
    let idx = |i: usize, j: usize| j * columns as usize + i;
    for k in 0..3 {
        vertices[idx(k, 3)].x = vertices[idx(0, 3)].x;
        vertices[idx(k, 3)].y = vertices[idx(0, 3)].y;
    }
    let shape = MeshShape::new(columns, rows, &vertices).expect("malla");
    let mut scratch = Scratch::default();
    let mut out = Vec::new();
    for series in 0..8 {
        let origin = Point::new(rng.range(-5.0, 5.0), rng.range(-5.0, 5.0));
        let angle = rng.range(0.0, std::f64::consts::TAU);
        let dir = Point::new(angle.cos(), angle.sin());
        let t: Vec<f64> = (0..30)
            .map(|k| -6.0 + k as f64 * 0.4 + rng.range(0.0, 0.1))
            .collect();
        let run = Run { origin, dir, t: &t };
        out.resize(t.len(), None);
        shape.color(&vertices, &run, &mut scratch, &mut out);
        for (k, &slot) in out.iter().enumerate() {
            let p = run.point(k);
            let expected = brute_mesh_color(columns as usize, rows as usize, &vertices, p);
            match (slot, expected) {
                (None, None) => {}
                (Some(a), Some(b)) => {
                    for ch in 0..3 {
                        assert!(
                            (a[ch] - b[ch]).abs() < 1e-4,
                            "serie {series} muestra {k}: {a:?} != {b:?}"
                        );
                    }
                }
                _ => panic!(
                    "serie {series} muestra {k} p={p:?}: obtenido {:?} esperado {:?}",
                    slot, expected
                ),
            }
        }
    }
}

#[test]
fn mesh_validates_shape_and_degenerate() {
    let vertex = MeshVertex {
        x: 0.0,
        y: 0.0,
        color: [10, 20, 30],
    };
    assert!(MeshShape::new(1, 2, &[vertex; 2]).is_err());
    assert!(MeshShape::new(2, 2, &[vertex; 3]).is_err());
    let mut vertices = [
        MeshVertex {
            x: 0.0,
            y: 0.0,
            color: [255, 0, 0],
        },
        vertex,
        vertex,
        vertex,
    ];
    vertices[3] = MeshVertex {
        x: 1.0,
        y: 1.0,
        color: [0, 255, 0],
    };
    let shape = MeshShape::new(2, 2, &vertices).expect("malla");
    let mut scratch = Scratch::default();
    let mut out = [None, None];
    let t = [0.25, 0.75];
    let run = Run {
        origin: Point::new(0.4, 0.4),
        dir: Point::new(1.0, 0.0),
        t: &t,
    };
    shape.color(&vertices, &run, &mut scratch, &mut out);
    // Los tres vértices de la celda menos (1,1) son colineales: no pinta.
    assert_eq!(out, [None, None]);
}

#[test]
fn box_index_grid_no_omissions() {
    let mut boxes = Vec::new();
    let n = 32usize;
    for y in 0..n {
        for x in 0..n {
            boxes.push(Rect::new(
                x as f64,
                y as f64,
                x as f64 + 1.0,
                y as f64 + 1.0,
            ));
        }
    }
    let index = BoxIndex::new(&boxes);
    let origin = Point::new(-1.0, 7.5);
    let dir = Point::new(1.0, 0.001);
    let mut seen = vec![false; boxes.len()];
    index.query(origin, dir, 0.0, 100.0, |i| {
        assert!(!seen[i]);
        seen[i] = true;
    });
    for (i, rect) in boxes.iter().enumerate() {
        let hit = line_hits_rect_independent(origin, dir, 0.0, 100.0, rect);
        if hit {
            assert!(seen[i], "caja {i} omitida");
        }
    }
}

fn line_hits_rect_independent(
    origin: Point,
    dir: Point,
    t_min: f64,
    t_max: f64,
    rect: &Rect,
) -> bool {
    let mut ts = vec![t_min, t_max, 0.0];
    if dir.x != 0.0 {
        ts.push((rect.x0() - origin.x) / dir.x);
        ts.push((rect.x1() - origin.x) / dir.x);
    }
    if dir.y != 0.0 {
        ts.push((rect.y0() - origin.y) / dir.y);
        ts.push((rect.y1() - origin.y) / dir.y);
    }
    ts.into_iter()
        .filter(|&t| t >= t_min && t <= t_max && t.is_finite())
        .any(|t| rect.contains(Point::new(origin.x + dir.x * t, origin.y + dir.y * t)))
}

#[test]
fn fill_rotated_rays_through_vertices_far_origin_match_reference() {
    struct Case {
        points: [Point; 3],
        origin: Point,
        dir: Point,
        vertex_t: f64,
        span: f64,
    }
    let cases = [
        // Coordenadas pequeñas: la recta pasa a pocos ulp de dos vértices y es
        // casi paralela a la arista que los une; el origen está a ~1e6.
        Case {
            points: [
                Point::new(-0.3888119021858527, 0.8901754495471499),
                Point::new(4.144792431553047, 4.113884904945647),
                Point::new(3.16221202692606, 0.6959885884070833),
            ],
            origin: Point::new(-877479.2550590335, -623947.895337633),
            dir: Point::new(0.8149711969966437, 0.5795014651110537),
            vertex_t: 1076704.8002250793,
            span: 8.0,
        },
        // Coordenadas cerca de 1e6: la resta de las componentes de la arista
        // pierde precisión y el denominador antiguo cambiaba de escala o de signo.
        Case {
            points: [
                Point::new(1000000.0079118458, 1000000.919268982),
                Point::new(999998.5496498185, 999997.6071141544),
                Point::new(1000000.7823246715, 999998.601217415),
            ],
            origin: Point::new(1174155.3344111391, 1395560.4240781902),
            dir: Point::new(-0.40295017500849634, -0.9152219165102101),
            vertex_t: 432204.2663404936,
            span: 8.0,
        },
        Case {
            points: [
                Point::new(999999.801134549, 1000000.2725726584),
                Point::new(999998.8541659609, 1000000.5174180316),
                Point::new(999999.1523087772, 999999.7168413355),
            ],
            origin: Point::new(7957175.878768396, -798826.4200186253),
            dir: Point::new(-0.9681618532209579, 0.2503250406326946),
            vertex_t: 7185963.849420589,
            span: 5.0,
        },
    ];
    for (case_index, case) in cases.iter().enumerate() {
        let edges = [
            (case.points[0], case.points[1]),
            (case.points[1], case.points[2]),
            (case.points[2], case.points[0]),
        ];
        let mut builder = crate::scene::PathBuilder::new();
        builder.move_to(case.points[0]);
        builder.line_to(case.points[1]);
        builder.line_to(case.points[2]);
        builder.close();
        let shape = FillShape::new(builder.finish().segments()).expect("forma");
        let samples = 21usize;
        let t: Vec<f64> = (0..samples)
            .map(|i| case.vertex_t - case.span + 2.0 * case.span * i as f64 / (samples - 1) as f64)
            .collect();
        let run = Run {
            origin: case.origin,
            dir: case.dir,
            t: &t,
        };
        let xs = case.points.map(|p| p.x);
        let ys = case.points.map(|p| p.y);
        let min_x = xs[0].min(xs[1]).min(xs[2]);
        let max_x = xs[0].max(xs[1]).max(xs[2]);
        let min_y = ys[0].min(ys[1]).min(ys[2]);
        let max_y = ys[0].max(ys[1]).max(ys[2]);
        for rule in [FillRule::NonZero, FillRule::EvenOdd] {
            let flags = covered_flags(&shape, &run, rule);
            let mut inside_box = 0usize;
            let mut checked = 0usize;
            for (i, &flag) in flags.iter().enumerate() {
                let p = run.point(i);
                let in_box = p.x >= min_x && p.x <= max_x && p.y >= min_y && p.y <= max_y;
                if in_box {
                    inside_box += 1;
                } else {
                    assert!(
                        !flag,
                        "caso {case_index}, regla {rule:?}, muestra {i} fuera de la caja: p={p:?}"
                    );
                }
                let distance = edges
                    .iter()
                    .map(|&(a, b)| distance_segment(p, a, b))
                    .fold(f64::INFINITY, f64::min);
                if distance <= 1e-5 {
                    continue;
                }
                checked += 1;
                let winding = winding_number(&edges, p);
                let expected = match rule {
                    FillRule::NonZero => winding != 0,
                    FillRule::EvenOdd => winding & 1 != 0,
                };
                assert_eq!(
                    flag, expected,
                    "caso {case_index}, regla {rule:?}, muestra {i}: p={p:?}, vueltas={winding}"
                );
            }
            assert!(inside_box > 0 && inside_box < samples);
            assert!(checked > 0);
        }
    }
}

#[test]
fn fill_tiny_direction_huge_sample_parameters() {
    let mut builder = crate::scene::PathBuilder::new();
    builder.move_to(Point::new(13.2, 10.0));
    builder.line_to(Point::new(14.8, 10.0));
    builder.line_to(Point::new(14.8, 20.0));
    builder.line_to(Point::new(13.2, 20.0));
    builder.close();
    let shape = FillShape::new(builder.finish().segments()).expect("forma");
    let t = [1.3e18, 1.4e18, 1.5e18];
    let run = Run {
        origin: Point::new(0.0, 14.0),
        dir: Point::new(1e-17, 0.0),
        t: &t,
    };
    assert_eq!(
        covered_flags(&shape, &run, FillRule::NonZero),
        vec![false, true, false]
    );
}

#[test]
fn stroke_dash_boundary_at_a_join_uses_caps_not_join() {
    let segments = make_segments(&[(
        vec![
            Point::new(0.0, 0.0),
            Point::new(10.0, 0.0),
            Point::new(10.0, 10.0),
        ],
        false,
    )]);
    let miter = style_with(
        2.0,
        LineCap::Butt,
        LineJoin::Miter,
        10.0,
        vec![5.0, 5.0],
        0.0,
    );
    let shape = StrokeShape::new(segments.clone().into_iter(), &miter).expect("trazo");
    // El guion nuevo empieza exactamente en la esquina: no hay inglete,
    // y el extremo Butt del guion nuevo no sobresale hacia abajo.
    assert!(!point_covered(&shape, Point::new(10.8, -0.8)));
    let rounded = style_with(
        2.0,
        LineCap::Round,
        LineJoin::Miter,
        10.0,
        vec![5.0, 5.0],
        0.0,
    );
    let rounded_shape = StrokeShape::new(segments.into_iter(), &rounded).expect("trazo");
    assert!(point_covered(&rounded_shape, Point::new(10.0, -0.5)));
}

/// Un `Scratch` reutilizado no arrastra cruces del trazado anterior: el
/// relleno solo borra las muestras que toca.
#[test]
#[allow(clippy::single_range_in_vec_init)]
fn a_reused_scratch_covers_like_a_fresh_one() {
    let square = |x0: f64, x1: f64| {
        let points = [(x0, -1.0), (x1, -1.0), (x1, 1.0), (x0, 1.0)].map(|(x, y)| Point::new(x, y));
        let mut segments = vec![Segment::Move(points[0])];
        segments.extend(points[1..].iter().map(|&p| Segment::Line(p)));
        FillShape::new(segments.into_iter()).expect("cuadrado")
    };
    let t: Vec<f64> = (0..100).map(|i| f64::from(i) + 0.5).collect();
    let run = Run {
        origin: Point::new(0.0, 0.0),
        dir: Point::new(1.0, 0.0),
        t: &t,
    };
    let mut scratch = Scratch::default();
    let mut out = Vec::new();
    // Uno que cruza el final de la fila, uno fuera y uno pequeño dentro.
    let cases: [(f64, f64, &[std::ops::Range<usize>]); 4] = [
        (60.0, 200.0, &[60..100]),
        (-50.0, -10.0, &[]),
        (10.0, 20.0, &[10..20]),
        (-5.0, 5.0, &[0..5]),
    ];
    for (x0, x1, expected) in cases {
        square(x0, x1).cover(&run, FillRule::NonZero, &mut scratch, &mut out);
        assert_eq!(out, expected, "cuadrado de {x0} a {x1}");
    }
}
