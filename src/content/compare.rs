//! Comparación semántica de escenas, independiente de los identificadores.

use crate::content::state::matrix_bits;
use crate::geom::{Matrix, Point, Rect};
use crate::scene::{
    ClipId, NodeId, Op, Paint, PaintId, PathId, RunGlyph, Scene, Segment, StateId, StrokeStyle,
};

fn matrix_bits_eq(a: &Matrix, b: &Matrix) -> bool {
    matrix_bits(*a) == matrix_bits(*b)
}

fn point_bits_eq(a: Point, b: Point) -> bool {
    a.x.to_bits() == b.x.to_bits() && a.y.to_bits() == b.y.to_bits()
}

fn rect_bits_eq(a: Option<Rect>, b: Option<Rect>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            a.x0().to_bits() == b.x0().to_bits()
                && a.y0().to_bits() == b.y0().to_bits()
                && a.x1().to_bits() == b.x1().to_bits()
                && a.y1().to_bits() == b.y1().to_bits()
        }
        _ => false,
    }
}

fn same_segments(a: &Scene, pa: PathId, b: &Scene, pb: PathId) -> bool {
    let Some(ref_a) = a.paths.get(pa) else {
        return false;
    };
    let Some(ref_b) = b.paths.get(pb) else {
        return false;
    };
    let mut ia = ref_a.segments();
    let mut ib = ref_b.segments();
    loop {
        match (ia.next(), ib.next()) {
            (None, None) => return true,
            (Some(Segment::Move(p)), Some(Segment::Move(q))) if point_bits_eq(p, q) => {}
            (Some(Segment::Line(p)), Some(Segment::Line(q))) if point_bits_eq(p, q) => {}
            (Some(Segment::Cubic(a1, a2, a3)), Some(Segment::Cubic(b1, b2, b3)))
                if point_bits_eq(a1, b1) && point_bits_eq(a2, b2) && point_bits_eq(a3, b3) => {}
            (Some(Segment::Close), Some(Segment::Close)) => {}
            _ => return false,
        }
    }
}

fn same_paint(a: &Scene, pa: PaintId, b: &Scene, pb: PaintId, depth: usize) -> bool {
    if depth > 64 {
        return false;
    }
    match (&a.paints[pa.index()], &b.paints[pb.index()]) {
        (Paint::Rgb(x), Paint::Rgb(y)) => {
            x[0].to_bits() == y[0].to_bits()
                && x[1].to_bits() == y[1].to_bits()
                && x[2].to_bits() == y[2].to_bits()
        }
        (Paint::Tiling(x), Paint::Tiling(y)) => {
            let ta = &a.tilings[x.index()];
            let tb = &b.tilings[y.index()];
            rect_bits_eq(Some(ta.bbox), Some(tb.bbox))
                && matrix_bits_eq(&ta.to_node, &tb.to_node)
                && ta.x_step.to_bits() == tb.x_step.to_bits()
                && ta.y_step.to_bits() == tb.y_step.to_bits()
                && same_node(a, ta.cell, b, tb.cell, depth + 1)
        }
        _ => false,
    }
}

fn same_soft_mask(
    a: &Scene,
    ma: Option<&crate::scene::SoftMask>,
    b: &Scene,
    mb: Option<&crate::scene::SoftMask>,
    depth: usize,
) -> bool {
    match (ma, mb) {
        (None, None) => true,
        (Some(x), Some(y)) => {
            x.params == y.params
                && matrix_bits_eq(&x.to_node, &y.to_node)
                && same_node(a, x.node, b, y.node, depth + 1)
        }
        _ => false,
    }
}

fn same_clip(
    a: &Scene,
    mut ca: Option<ClipId>,
    b: &Scene,
    mut cb: Option<ClipId>,
    depth: usize,
) -> bool {
    if depth > 512 {
        return false;
    }
    loop {
        match (ca, cb) {
            (None, None) => return true,
            (Some(x), Some(y)) => {
                let x = &a.clips[x.index()];
                let y = &b.clips[y.index()];
                if x.rule != y.rule
                    || !same_segments(a, x.path, b, y.path)
                    || !matrix_bits_eq(&x.to_node, &y.to_node)
                {
                    return false;
                }
                ca = x.parent;
                cb = y.parent;
            }
            _ => return false,
        }
    }
}

fn same_state(a: &Scene, sa: StateId, b: &Scene, sb: StateId, depth: usize) -> bool {
    let x = &a.states[sa.index()];
    let y = &b.states[sb.index()];
    x.blend == y.blend
        && x.fill_alpha.to_bits() == y.fill_alpha.to_bits()
        && x.stroke_alpha.to_bits() == y.stroke_alpha.to_bits()
        && same_soft_mask(a, x.soft_mask.as_ref(), b, y.soft_mask.as_ref(), depth)
        && same_clip(a, x.clip, b, y.clip, depth)
}

fn same_stroke(a: &StrokeStyle, b: &StrokeStyle) -> bool {
    a.width.to_bits() == b.width.to_bits()
        && a.cap == b.cap
        && a.join == b.join
        && a.miter_limit.to_bits() == b.miter_limit.to_bits()
        && a.dash_phase.to_bits() == b.dash_phase.to_bits()
        && a.dash.len() == b.dash.len()
        && a.dash
            .iter()
            .zip(&b.dash)
            .all(|(x, y)| x.to_bits() == y.to_bits())
}

fn same_shading(a: &crate::shading::Shading, b: &crate::shading::Shading) -> bool {
    format!("{a:?}") == format!("{b:?}")
}

fn same_run_glyphs(a: &[RunGlyph], b: &[RunGlyph]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|(x, y)| x.glyph.0 == y.glyph.0 && x.x.to_bits() == y.x.to_bits())
}

fn same_op(a: &Scene, oa: &Op, b: &Scene, ob: &Op, depth: usize) -> bool {
    if depth > 512 {
        return false;
    }
    match (oa, ob) {
        (
            Op::Fill {
                path: pa,
                to_node: ma,
                rule: ra,
                paint: pa_id,
                state: sa,
            },
            Op::Fill {
                path: pb,
                to_node: mb,
                rule: rb,
                paint: pb_id,
                state: sb,
            },
        ) => {
            ra == rb
                && same_segments(a, *pa, b, *pb)
                && matrix_bits_eq(&a.matrices[ma.index()], &b.matrices[mb.index()])
                && same_paint(a, *pa_id, b, *pb_id, depth)
                && same_state(a, *sa, b, *sb, depth)
        }
        (
            Op::Stroke {
                path: pa,
                to_node: ma,
                style: sa_style,
                paint: pa_id,
                state: sa,
            },
            Op::Stroke {
                path: pb,
                to_node: mb,
                style: sb_style,
                paint: pb_id,
                state: sb,
            },
        ) => {
            same_segments(a, *pa, b, *pb)
                && matrix_bits_eq(&a.matrices[ma.index()], &b.matrices[mb.index()])
                && same_stroke(&a.strokes[sa_style.index()], &b.strokes[sb_style.index()])
                && same_paint(a, *pa_id, b, *pb_id, depth)
                && same_state(a, *sa, b, *sb, depth)
        }
        (
            Op::Shade {
                shading: sha,
                to_node: ma,
                state: sa,
            },
            Op::Shade {
                shading: shb,
                to_node: mb,
                state: sb,
            },
        ) => {
            same_shading(&a.shadings[sha.index()], &b.shadings[shb.index()])
                && matrix_bits_eq(&a.matrices[ma.index()], &b.matrices[mb.index()])
                && same_state(a, *sa, b, *sb, depth)
        }
        (
            Op::Image {
                image: ia,
                to_node: ma,
                state: sa,
            },
            Op::Image {
                image: ib,
                to_node: mb,
                state: sb,
            },
        ) => {
            let x = &a.images[ia.index()];
            let y = &b.images[ib.index()];
            x.width == y.width
                && x.height == y.height
                && x.interpolate == y.interpolate
                && same_image_data(&x.data, &y.data)
                && matrix_bits_eq(&a.matrices[ma.index()], &b.matrices[mb.index()])
                && same_state(a, *sa, b, *sb, depth)
        }
        (Op::Glyphs { run: ra, state: sa }, Op::Glyphs { run: rb, state: sb }) => {
            let x = &a.runs[ra.index()];
            let y = &b.runs[rb.index()];
            matrix_bits_eq(&x.to_node, &y.to_node)
                && same_paint(a, x.paint, b, y.paint, depth)
                && same_run_glyphs(
                    &a.glyphs[x.glyphs.start as usize..x.glyphs.end as usize],
                    &b.glyphs[y.glyphs.start as usize..y.glyphs.end as usize],
                )
                && same_state(a, *sa, b, *sb, depth)
        }
        (
            Op::Child {
                node: na,
                to_node: ma,
                state: sa,
            },
            Op::Child {
                node: nb,
                to_node: mb,
                state: sb,
            },
        ) => {
            same_node(a, *na, b, *nb, depth + 1)
                && matrix_bits_eq(&a.matrices[ma.index()], &b.matrices[mb.index()])
                && same_state(a, *sa, b, *sb, depth)
        }
        _ => false,
    }
}

fn same_image_data(a: &crate::scene::ImageData, b: &crate::scene::ImageData) -> bool {
    use crate::scene::ImageData;
    match (a, b) {
        (ImageData::Rgb(x), ImageData::Rgb(y)) => x.as_ref() == y.as_ref(),
        (ImageData::Flate { range: ra, .. }, ImageData::Flate { range: rb, .. }) => ra == rb,
        (ImageData::Masked { rgb: x, alpha: m }, ImageData::Masked { rgb: y, alpha: n }) => {
            x == y
                && (m.width, m.height, m.interpolate, m.replaces_soft_mask)
                    == (n.width, n.height, n.interpolate, n.replaces_soft_mask)
                && m.data == n.data
        }
        _ => false,
    }
}

fn same_node(a: &Scene, na: NodeId, b: &Scene, nb: NodeId, depth: usize) -> bool {
    if depth > 512 {
        return false;
    }
    let x = &a.nodes[na.index()];
    let y = &b.nodes[nb.index()];
    rect_bits_eq(x.bbox, y.bbox)
        && x.group == y.group
        && x.ops.len() == y.ops.len()
        && x.ops
            .iter()
            .zip(&y.ops)
            .all(|(oa, ob)| same_op(a, oa, b, ob, depth))
}

/// Compara lo que dos escenas significan, bit a bit, sin mirar los
/// identificadores de sus tablas.
pub fn same_scene(a: &Scene, b: &Scene) -> bool {
    if a.nodes.is_empty() || b.nodes.is_empty() {
        return a.nodes.is_empty() && b.nodes.is_empty();
    }
    same_node(a, a.root, b, b.root, 0)
}
