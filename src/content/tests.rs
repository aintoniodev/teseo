use crate::content::build_scene;
use crate::document::Document;
use crate::error::Error;
use crate::pages::PageTree;
use crate::scene::{
    Blend, FillRule, GlyphId, ImageData, LineCap, LineJoin, NodeId, Op, Paint, Scene, Segment,
};

fn classic(objects: &[Vec<u8>]) -> Vec<u8> {
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (i, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref_off = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n", objects.len() + 1).as_bytes());
    out.extend_from_slice(b"0000000000 65535 f \n");
    for off in offsets {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{}\n%%EOF\n",
            objects.len() + 1,
            xref_off
        )
        .as_bytes(),
    );
    out
}

fn build_with(
    page_extra: &str,
    resources: &str,
    contents: &[Blob],
    extra_objects: &[Blob],
) -> Result<Scene, Error> {
    let contents_ref = if contents.len() == 1 {
        "4 0 R".to_string()
    } else {
        let refs: Vec<String> = (0..contents.len())
            .map(|i| format!("{} 0 R", 4 + i))
            .collect();
        format!("[{}]", refs.join(" "))
    };
    let mut objects: Vec<Vec<u8>> = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources {resources} /Contents {contents_ref} {page_extra} >>"
        )
        .into_bytes(),
    ];
    for c in contents {
        let bytes: &[u8] = c;
        let mut body = format!("<< /Length {} >>\nstream\n", bytes.len()).into_bytes();
        body.extend_from_slice(bytes);
        body.extend_from_slice(b"\nendstream");
        objects.push(body);
    }
    for extra in extra_objects {
        let body: &[u8] = extra;
        objects.push(body.to_vec());
    }
    let doc = Document::from_bytes(classic(&objects))?;
    let tree = PageTree::open(&doc)?;
    let page = tree.page(&doc, 1)?;
    build_scene(&doc, &page)
}

struct Blob(Vec<u8>);
impl<'a> From<&'a str> for Blob {
    fn from(s: &'a str) -> Self {
        Blob(s.as_bytes().to_vec())
    }
}
impl<'a> From<&'a [u8]> for Blob {
    fn from(b: &'a [u8]) -> Self {
        Blob(b.to_vec())
    }
}
impl std::ops::Deref for Blob {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.0
    }
}

fn scene(content: &str, resources: &str, extras: &[&str]) -> Result<Scene, Error> {
    let contents = [Blob::from(content)];
    let extra: Vec<Blob> = extras.iter().map(|s| Blob::from(*s)).collect();
    build_with("", resources, &contents, &extra)
}

fn stream_body(dict: &str, data: &str) -> String {
    format!(
        "<< {dict} /Length {} >>\nstream\n{data}\nendstream",
        data.len()
    )
}

#[test]
fn path_and_fill_basics() {
    let s = scene(
        "5 5 m 20 5 l 20 15 10 15 10 10 c 5 5 5 5 1 1 v 2 2 3 3 4 4 y h W n 0 0 10 10 re f* S",
        "<< >>",
        &[],
    )
    .unwrap();
    assert_eq!(s.nodes.len(), 1);
    // El último S no tiene trazado tras f*, pero W n dejó un recorte.
    assert_eq!(s.clips.len(), 1, "solo el W n del principio");
    assert_eq!(s.nodes[0].ops.len(), 1);
    let Op::Fill {
        path,
        rule,
        paint,
        state,
        ..
    } = &s.nodes[0].ops[0]
    else {
        panic!();
    };
    assert_eq!(*rule, FillRule::EvenOdd);
    assert_eq!(*paint, Paint::Rgb([0.0, 0.0, 0.0]));
    assert!(s.states[state.index()].clip.is_some());
    let segs: Vec<Segment> = s.paths.get(*path).unwrap().segments().collect();
    assert_eq!(segs.len(), 5, "el re del relleno");
    let clip = &s.clips[0];
    let clip_segs: Vec<Segment> = s.paths.get(clip.path).unwrap().segments().collect();
    assert!(matches!(clip_segs[0], Segment::Move(_)));
    assert!(matches!(clip_segs[1], Segment::Line(_)));
    assert!(matches!(clip_segs[2], Segment::Cubic(_, _, _)));
    assert!(matches!(clip_segs[3], Segment::Cubic(_, _, _)));
    assert!(matches!(clip_segs[4], Segment::Cubic(_, _, _)));
    assert_eq!(clip_segs.last(), Some(&Segment::Close));
}

#[test]
fn paint_uses_clip_before_operator() {
    let s = scene("0 0 5 5 re 0 0 10 10 re W f 0 0 1 1 re f", "<< >>", &[]).unwrap();
    let ops = &s.nodes[0].ops;
    assert_eq!(ops.len(), 2);
    let Op::Fill { state: first, .. } = ops[0] else {
        panic!();
    };
    let Op::Fill { state: second, .. } = ops[1] else {
        panic!();
    };
    assert!(s.states[first.index()].clip.is_none());
    assert!(s.states[second.index()].clip.is_some());
    // El recorte usa el trazado con dos rectángulos.
    let clip_id = s.states[second.index()].clip.unwrap();
    let clip = &s.clips[clip_id.index()];
    assert_eq!(clip.rule, FillRule::NonZero);
    assert_eq!(
        s.paths.get(clip.path).unwrap().segments().count(),
        10,
        "dos rectángulos: 4 vértices y cierre cada uno"
    );
}

#[test]
fn rect_operator_preserves_order_and_negative_size() {
    let s = scene("10 20 -5 -7 re f", "<< >>", &[]).unwrap();
    let Op::Fill { path, .. } = s.nodes[0].ops[0] else {
        panic!();
    };
    let segs: Vec<Segment> = s.paths.get(path).unwrap().segments().collect();
    assert_eq!(segs.len(), 5);
    assert_eq!(segs[0], Segment::Move(crate::Point::new(10.0, 20.0)));
    assert_eq!(segs[1], Segment::Line(crate::Point::new(5.0, 20.0)));
    assert_eq!(segs[2], Segment::Line(crate::Point::new(5.0, 13.0)));
    assert_eq!(segs[3], Segment::Line(crate::Point::new(10.0, 13.0)));
    assert_eq!(segs[4], Segment::Close);
}

#[test]
fn fill_stroke_and_close_variants() {
    let s = scene(
        "0 0 m 10 0 l 10 10 l B 0 0 m 10 10 l b* 0 0 m 5 5 l s",
        "<< >>",
        &[],
    )
    .unwrap();
    let ops = &s.nodes[0].ops;
    assert_eq!(ops.len(), 5, "B da dos operaciones, b* dos y s una");
    assert!(matches!(
        ops[0],
        Op::Fill {
            rule: FillRule::NonZero,
            ..
        }
    ));
    assert!(matches!(ops[1], Op::Stroke { .. }));
    let Op::Fill { path: p0, .. } = &ops[0] else {
        panic!()
    };
    let Op::Stroke { path: p1, .. } = &ops[1] else {
        panic!()
    };
    assert_eq!(p0, p1);
    assert!(matches!(
        ops[2],
        Op::Fill {
            rule: FillRule::EvenOdd,
            ..
        }
    ));
    assert!(matches!(ops[3], Op::Stroke { .. }));
    let Op::Fill { path: pf, .. } = &ops[2] else {
        panic!()
    };
    assert!(matches!(
        s.paths.get(*pf).unwrap().segments().last(),
        Some(Segment::Close)
    ));
}

#[test]
fn q_restores_state_and_unused_q_does_not_add_state() {
    let s = scene("q 0.2 0.3 0.4 rg 2 w q Q Q 0 0 1 1 re f", "<< >>", &[]).unwrap();
    assert_eq!(s.states.len(), 1);
    assert_eq!(s.nodes[0].ops.len(), 1);
    let Op::Fill { paint, .. } = &s.nodes[0].ops[0] else {
        panic!();
    };
    assert_eq!(*paint, Paint::Rgb([0.0, 0.0, 0.0]));
    let s = scene("Q Q 0 0 1 1 re f", "<< >>", &[]).unwrap();
    assert_eq!(s.nodes[0].ops.len(), 1);
}

#[test]
fn colors_clamp_and_cmyk_conversion() {
    let s = scene(
        "1.2 -0.3 0.5 rg 0 0 1 1 re f 0 0 0 0.5 k 0 0 1 1 re f 0.2 0.3 0.4 RG 1 w 0 0 5 5 m 5 5 l S",
        "<< >>",
        &[],
    )
    .unwrap();
    let ops = &s.nodes[0].ops;
    let Op::Fill { paint: p1, .. } = &ops[0] else {
        panic!()
    };
    assert_eq!(*p1, Paint::Rgb([1.0, 0.0, 0.5]));
    let Op::Fill { paint: p2, .. } = &ops[1] else {
        panic!()
    };
    assert_eq!(*p2, Paint::Rgb([0.5, 0.5, 0.5]));
    let Op::Stroke {
        paint: p3, style, ..
    } = &ops[2]
    else {
        panic!()
    };
    assert_eq!(*p3, Paint::Rgb([0.2, 0.3, 0.4]));
    assert_eq!(s.strokes[style.index()].width, 1.0);
}

#[test]
fn color_space_operators_and_initial_colors() {
    let s = scene(
        "/DeviceRGB cs 1 0 0 sc 0 0 1 1 re f /DeviceCMYK CS 1 0 1 0 SC 1 w 0 0 5 5 m 5 5 l S /DeviceGray cs 0.5 sc 0 0 1 1 re f",
        "<< >>",
        &[],
    )
    .unwrap();
    let ops = &s.nodes[0].ops;
    let Op::Fill { paint: p1, .. } = &ops[0] else {
        panic!()
    };
    assert_eq!(*p1, Paint::Rgb([1.0, 0.0, 0.0]));
    let Op::Stroke { paint: p2, .. } = &ops[1] else {
        panic!()
    };
    assert_eq!(*p2, Paint::Rgb([0.0, 1.0, 0.0]));
    let Op::Fill { paint: p3, .. } = &ops[2] else {
        panic!()
    };
    assert_eq!(*p3, Paint::Rgb([0.5, 0.5, 0.5]));

    let s = scene("/DeviceRGB cs 0.25 0.5 0.75 sc 0 0 1 1 re f", "<< >>", &[]).unwrap();
    let Op::Fill { paint, .. } = &s.nodes[0].ops[0] else {
        panic!()
    };
    assert_eq!(*paint, Paint::Rgb([0.25, 0.5, 0.75]));
    assert!(scene("/Indexed cs 0 0 1 1 re f", "<< >>", &[]).is_err());
}

#[test]
fn text_metrics_scaling_and_invisible_mode() {
    let font = "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>";
    let resources = "<< /Font << /F1 5 0 R >> >>";
    let s = scene(
        "BT /F1 10 Tf 1 0 0 1 100 200 Tm (A ) Tj ET \
         BT /F1 10 Tf 50 Tz 2 Tc 1 0 0 1 0 0 Tm <4142> Tj ET \
         BT /F1 10 Tf 3 Tr 0 0 Td (A) Tj ET",
        resources,
        &[font],
    )
    .unwrap();
    let ops = &s.nodes[0].ops;
    // A y espacio (sin contorno) del primer Tj; A y B del hex string; modo 3 no pinta.
    assert_eq!(ops.len(), 3, "glifos: {ops:?}");
    let Op::Glyph {
        glyph: g0,
        to_node: m0,
        ..
    } = &ops[0]
    else {
        panic!();
    };
    assert_eq!(*g0, crate::font::glyph_for_code(b'A'));
    // Origen del glifo en (100, 200), escala 10.
    assert!((m0.e - 100.0).abs() < 1e-9);
    assert!((m0.f - 200.0).abs() < 1e-9);
    assert!((m0.a - 10.0).abs() < 1e-9);
    assert!((m0.d - 10.0).abs() < 1e-9);
    let Op::Glyph { to_node: m1, .. } = &ops[1] else {
        panic!();
    };
    // Segundo Tj: origen (0,0), escala horizontal 0.5 y 50/100.
    assert!((m1.a - 5.0).abs() < 1e-9);
    assert!((m1.d - 10.0).abs() < 1e-9);
    // Avance de A (667/1000 em) más Tc 2 y Th 0.5: (6.67 + 2) * 0.5 = 4.335.
    let Op::Glyph { to_node: m2, .. } = &ops[2] else {
        panic!();
    };
    assert!((m2.e - 4.335).abs() < 1e-9, "e={}", m2.e);
}

#[test]
fn widths_override_and_text_leading_quote_operators() {
    let font =
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /FirstChar 65 /Widths [1000] >>";
    let resources = "<< /Font << /F1 5 0 R >> >>";
    let s = scene(
        "BT /F1 10 Tf 12 TL 1 0 0 1 0 0 Tm (A) Tj T* (A) Tj 5 3 (A) \" ET",
        resources,
        &[font],
    )
    .unwrap();
    let ops = &s.nodes[0].ops;
    assert_eq!(ops.len(), 3);
    let origins: Vec<(f64, f64)> = ops
        .iter()
        .map(|op| match op {
            Op::Glyph { to_node, .. } => (to_node.e, to_node.f),
            _ => panic!(),
        })
        .collect();
    // A con Widths=1000 avanza 10. T* vuelve al origen de línea y baja 12;
    // la " fija Tw=5, Tc=3 y baja otra vez.
    assert!((origins[1].0 - 0.0).abs() < 1e-9);
    assert!((origins[1].1 + 12.0).abs() < 1e-9);
    assert!((origins[2].1 + 24.0).abs() < 1e-9);
    let s2 = scene(
        "BT /F1 10 Tf 1 0 0 1 0 0 Tm (A) Tj 5 3 (A A) \" ET",
        resources,
        &[font],
    )
    .unwrap();
    let origins2: Vec<(f64, f64)> = s2.nodes[0]
        .ops
        .iter()
        .map(|op| match op {
            Op::Glyph { to_node, .. } => (to_node.e, to_node.f),
            _ => panic!(),
        })
        .collect();
    // La " vuelve a la línea siguiente (misma línea, leading 0) y fija Tw=5, Tc=3:
    // el primer A avanza 10 + 3 (Tw no cuenta en código 65); el espacio avanza
    // 2.78 + 3 + 5; el segundo A empieza tras ambos.
    assert!(origins2[0].0.abs() < 1e-9);
    assert!(origins2[1].0.abs() < 1e-9);
    let a_advance = 10.0 + 3.0;
    let space_advance = 2.78 + 3.0 + 5.0;
    assert!((origins2[2].0 - (a_advance + space_advance)).abs() < 1e-9);
}

#[test]
fn tj_array_numbers_adjust_position() {
    let font = "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>";
    let resources = "<< /Font << /F1 5 0 R >> >>";
    let s = scene(
        "BT /F1 10 Tf 1 0 0 1 0 0 Tm [(A) -250 (B)] TJ ET",
        resources,
        &[font],
    )
    .unwrap();
    let ops = &s.nodes[0].ops;
    assert_eq!(ops.len(), 2);
    let Op::Glyph { to_node: m1, .. } = &ops[1] else {
        panic!()
    };
    // Avance de A 6.67; el ajuste -250 resta -(-250/1000*10) = +2.5.
    assert!((m1.e - (6.67 + 2.5)).abs() < 1e-9, "e={}", m1.e);
}

#[test]
fn unsupported_text_and_fonts() {
    let resources = "<< /Font << /F1 5 0 R >> >>";
    let font = "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>";
    assert!(scene("BT /F1 10 Tf 1 Tr (A) Tj ET", resources, &[font]).is_err());
    assert!(scene("BT /F1 10 Tf 2 Tr (A) Tj ET", resources, &[font]).is_err());
    let courier = "<< /Type /Font /Subtype /Type1 /BaseFont /Courier >>";
    assert!(scene("BT /F1 10 Tf (A) Tj ET", resources, &[courier]).is_err());
    let embedded = "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /FontDescriptor 6 0 R >>";
    let desc = "<< /Type /FontDescriptor /FontName /Helvetica /FontFile3 7 0 R >>";
    let file = "<< /Length 1 >>\nstream\nx\nendstream";
    assert!(scene("BT /F1 10 Tf (A) Tj ET", resources, &[embedded, desc, file]).is_err());
    let mac = "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /MacRomanEncoding >>";
    assert!(scene("BT /F1 10 Tf (A) Tj ET", resources, &[mac]).is_err());
}

#[test]
fn forms_matrix_bbox_group_and_state_inheritance() {
    let resources = "<< /XObject << /F 5 0 R >> >>";
    let form = stream_body(
        "/Type /XObject /Subtype /Form /BBox [0 0 10 20] /Matrix [2 0 0 3 5 7]",
        "0 0 5 5 re f",
    );
    let s = scene(
        "1 0 0 1 100 200 cm /F Do 2 0 0 2 0 0 cm /F Do",
        resources,
        &[&form],
    )
    .unwrap();
    let ops = &s.nodes[0].ops;
    assert_eq!(ops.len(), 2);
    let (n0, m0, st0) = match ops[0] {
        Op::Child {
            node,
            to_node,
            state,
        } => (node, to_node, state),
        _ => panic!(),
    };
    assert_eq!(
        s.nodes[n0.index()].bbox,
        Some(crate::Rect::new(0.0, 0.0, 10.0, 20.0))
    );
    // Matrix del formulario seguida de la CTM del Do.
    assert!((m0.a - 2.0).abs() < 1e-9);
    assert!((m0.d - 3.0).abs() < 1e-9);
    assert!((m0.e - 105.0).abs() < 1e-9);
    assert!((m0.f - 207.0).abs() < 1e-9);
    let Op::Child { state: st1, .. } = ops[1] else {
        panic!()
    };
    assert_eq!(st0, st1);
    // Sin grupo: Child solo lleva recorte.
    let state = &s.states[st0.index()];
    assert_eq!(state.blend, Blend::Normal);
    assert_eq!(state.fill_alpha, 1.0);
    assert!(state.soft_mask.is_none());

    // Grupo en la página.
    let s = build_with(
        "/Group << /S /Transparency /I true /K false >>",
        resources,
        &[Blob::from("0 0 1 1 re f")],
        &[],
    )
    .unwrap();
    assert_eq!(
        s.nodes[0].group,
        Some(crate::scene::Group {
            isolated: true,
            knockout: false
        })
    );
}

#[test]
fn form_without_group_inherits_colors_and_transparency() {
    let resources = "<< /XObject << /F 5 0 R >> /ExtGState << /G0 6 0 R >> >>";
    let form = stream_body(
        "/Type /XObject /Subtype /Form /BBox [0 0 10 10]",
        "0 0 5 5 re f",
    );
    let gs = "<< /Type /ExtGState /ca 0.5 /BM /Multiply >>";
    let s = scene(
        "0.9 0.1 0.2 rg q /G0 gs /F Do Q 0 0 1 1 re f",
        resources,
        &[&form, gs],
    )
    .unwrap();
    let Op::Child {
        node,
        state: child_state,
        ..
    } = s.nodes[0].ops[0]
    else {
        panic!()
    };
    let child_state = &s.states[child_state.index()];
    assert_eq!(child_state.blend, Blend::Normal);
    assert_eq!(child_state.fill_alpha, 1.0);
    assert!(child_state.soft_mask.is_none());
    let Op::Fill { paint, state, .. } = &s.nodes[node.index()].ops[0] else {
        panic!()
    };
    assert_eq!(*paint, Paint::Rgb([0.9, 0.1, 0.2]));
    let inner = &s.states[state.index()];
    assert_eq!(inner.blend, Blend::Multiply);
    assert_eq!(inner.fill_alpha, 0.5);
    // Formulario sin grupo bajo otro alfa crea otro nodo.
    let s2 = scene(
        "q /G0 gs /F Do Q /F Do",
        resources,
        &[&form, "<< /Type /ExtGState /ca 0.2 >>"],
    )
    .unwrap();
    let ids: Vec<NodeId> = s2.nodes[0]
        .ops
        .iter()
        .map(|op| match op {
            Op::Child { node, .. } => *node,
            _ => panic!(),
        })
        .collect();
    assert_ne!(ids[0], ids[1]);
}

#[test]
fn grouped_form_resets_transparency_and_is_shared() {
    let resources = "<< /XObject << /F 5 0 R >> /ExtGState << /G0 6 0 R /G1 7 0 R >> >>";
    let form = stream_body(
        "/Type /XObject /Subtype /Form /BBox [0 0 10 10] /Group << /S /Transparency /I true >>",
        "0 0 5 5 re f",
    );
    let gs0 = "<< /Type /ExtGState /ca 0.5 /BM /Multiply >>";
    let gs1 = "<< /Type /ExtGState /ca 0.3 /BM /Screen >>";
    let s = scene(
        "q /G0 gs /F Do Q q /G1 gs /F Do Q",
        resources,
        &[&form, gs0, gs1],
    )
    .unwrap();
    let ids: Vec<NodeId> = s.nodes[0]
        .ops
        .iter()
        .map(|op| match op {
            Op::Child { node, .. } => *node,
            _ => panic!(),
        })
        .collect();
    assert_eq!(ids[0], ids[1]);
    let Op::Fill { state, .. } = s.nodes[ids[0].index()].ops[0] else {
        panic!()
    };
    let inner = &s.states[state.index()];
    assert_eq!(inner.blend, Blend::Normal);
    assert_eq!(inner.fill_alpha, 1.0);
    // El Child con grupo sí lleva mezcla y alfa.
    let Op::Child { state: c0, .. } = s.nodes[0].ops[0] else {
        panic!()
    };
    let Op::Child { state: c1, .. } = s.nodes[0].ops[1] else {
        panic!()
    };
    assert_eq!(s.states[c0.index()].blend, Blend::Multiply);
    assert_eq!(s.states[c0.index()].fill_alpha, 0.5);
    assert_eq!(s.states[c1.index()].blend, Blend::Screen);
    assert_eq!(s.states[c1.index()].fill_alpha, 0.3);
}

#[test]
fn fractal_like_hash_consing_and_depth() {
    // Cadena de 11 formularios agrupados que colocan 5 veces el anterior.
    let mut extras: Vec<String> = Vec::new();
    // Objeto 5: hoja; objetos 6..16: formularios anidados.
    extras.push(stream_body(
        "/Type /XObject /Subtype /Form /BBox [0 0 10 10]",
        "0 0 5 5 re f",
    ));
    let mut prev = 5;
    for i in 0..11 {
        let num = 6 + i;
        let content = (0..5)
            .map(|k| format!("q 0.5 0 0 0.5 {} {} cm /F Do Q", k * 2, k))
            .collect::<Vec<_>>()
            .join(" ");
        extras.push(stream_body(
            &format!(
                "/Type /XObject /Subtype /Form /BBox [0 0 10 10] /Group << /S /Transparency /I true >> /Resources << /XObject << /F {prev} 0 R >> >>"
            ),
            &content,
        ));
        prev = num;
    }
    let resources = format!("<< /XObject << /F {prev} 0 R >> >>");
    let refs: Vec<&str> = extras.iter().map(|s| s.as_str()).collect();
    let s = scene("/F Do", &resources, &refs).unwrap();
    // Raíz + 11 formularios + 1 hoja.
    assert_eq!(s.nodes.len(), 13, "{}", s.nodes.len());
    // Un nodo por nivel repetido: el formulario de nivel superior tiene 5 hijos iguales.
    let Op::Child { node, .. } = s.nodes[0].ops[0] else {
        panic!()
    };
    let child_ops = &s.nodes[node.index()].ops;
    assert_eq!(child_ops.len(), 5);
    let ids: Vec<NodeId> = child_ops
        .iter()
        .map(|op| match op {
            Op::Child { node, .. } => *node,
            _ => panic!(),
        })
        .collect();
    assert!(ids.iter().all(|id| *id == ids[0]));
}

#[test]
fn form_placement_without_inverse_does_not_paint() {
    let resources = "<< /XObject << /F 5 0 R >> >>";
    let form = stream_body(
        "/Type /XObject /Subtype /Form /BBox [0 0 10 10]",
        "0 0 5 5 re f",
    );
    let s = scene("0 0 0 0 0 0 cm /F Do", resources, &[&form]).unwrap();
    assert!(s.nodes[0].ops.is_empty());
    assert_eq!(s.nodes.len(), 1);
}

#[test]
fn soft_mask_matrix_uses_ctm_at_gs_not_at_paint() {
    let resources = "<< /ExtGState << /G0 5 0 R >> >>";
    let mask = stream_body(
        "/Type /XObject /Subtype /Form /BBox [0 0 10 10] /Matrix [2 0 0 2 1 1] /Group << /S /Transparency >>",
        "0 0 5 5 re f",
    );
    let gs = "<< /Type /ExtGState /SMask << /Type /Mask /S /Luminosity /G 6 0 R /BC [0 0 0] /TR /Identity >> >>";
    let s = scene(
        "1 0 0 1 10 20 cm /G0 gs 5 0 0 5 0 0 cm 0 0 1 1 re f",
        resources,
        &[gs, &mask],
    )
    .unwrap();
    let Op::Fill { state, .. } = s.nodes[0].ops[0] else {
        panic!()
    };
    let mask = s.states[state.index()].soft_mask.as_ref().unwrap();
    // G.Matrix seguida de la CTM en el gs (10,20), no de la CTM del relleno.
    assert!((mask.to_node.a - 2.0).abs() < 1e-9);
    assert!((mask.to_node.d - 2.0).abs() < 1e-9);
    assert!((mask.to_node.e - 11.0).abs() < 1e-9);
    assert!((mask.to_node.f - 21.0).abs() < 1e-9);
    assert_eq!(s.nodes.len(), 2);
    assert!(s.nodes[mask.node.index()].group.is_some());
}

#[test]
fn inherited_mask_transforms_into_non_group_form_coordinates() {
    let resources = "<< /ExtGState << /G0 5 0 R >> /XObject << /F 7 0 R >> >>";
    let mask = stream_body(
        "/Type /XObject /Subtype /Form /BBox [0 0 10 10] /Group << /S /Transparency >>",
        "0 0 5 5 re f",
    );
    let form = stream_body(
        "/Type /XObject /Subtype /Form /BBox [0 0 10 10]",
        "0 0 5 5 re f",
    );
    let gs = "<< /Type /ExtGState /SMask << /S /Luminosity /G 6 0 R >> >>";
    let s = scene(
        "1 0 0 1 10 0 cm /G0 gs 2 0 0 2 0 0 cm /F Do",
        resources,
        &[gs, &mask, &form],
    )
    .unwrap();
    let Op::Child {
        node,
        state: child_state,
        ..
    } = s.nodes[0].ops[0]
    else {
        panic!()
    };
    let cs = &s.states[child_state.index()];
    assert!(
        cs.soft_mask.is_none(),
        "el Child sin grupo solo lleva recorte"
    );
    let Op::Fill { state, .. } = s.nodes[node.index()].ops[0] else {
        panic!()
    };
    let m = s.states[state.index()].soft_mask.as_ref().unwrap();
    // Máscara en parent: T = translate(10,0). Hijo colocado con M = scale(2). Nuevo T = T then inv(M).
    assert!((m.to_node.a - 0.5).abs() < 1e-9);
    assert!((m.to_node.d - 0.5).abs() < 1e-9);
    assert!(m.to_node.e.abs() < 1e-9);
    // La misma página con otro alfa de máscara... el mismo formulario con otra M produce otra clave.
    let s2 = scene(
        "1 0 0 1 10 0 cm /G0 gs 4 0 0 4 0 0 cm /F Do",
        resources,
        &[gs, &mask, &form],
    )
    .unwrap();
    let n1 = match s.nodes[0].ops[0] {
        Op::Child { node, .. } => node,
        _ => panic!(),
    };
    let n2 = match s2.nodes[0].ops[0] {
        Op::Child { node, .. } => node,
        _ => panic!(),
    };
    // Los NodeId pertenecen a escenas distintas, pero ambos tienen un nodo hijo extra.
    assert_eq!(s.nodes.len(), 3);
    assert_eq!(s2.nodes.len(), 3);
    let _ = (n1, n2);
}

#[test]
fn direct_shading_pattern_is_read_and_cached() {
    let resources = "<< /Pattern << /P << /Type /Pattern /PatternType 2 /Matrix [2 0 0 1 1 0] /Shading 5 0 R >> >> >>";
    let shading = "<< /ShadingType 1 /ColorSpace /DeviceRGB /Domain [0 1 0 1] /Function 6 0 R >>";
    let func = stream_body(
        "/FunctionType 4 /Domain [0 1 0 1] /Range [0 1 0 1 0 1]",
        "{ pop pop 1 0 0 }",
    );
    let s = scene(
        "/Pattern cs /P scn 0 0 10 10 re f /Pattern cs /P scn 10 0 0 10 0 0 cm 0 0 5 5 re f",
        resources,
        &[shading, &func],
    )
    .unwrap();
    let ops = &s.nodes[0].ops;
    assert_eq!(ops.len(), 2);
    let Op::Shade {
        shading: sh0,
        to_node,
        state,
    } = &ops[0]
    else {
        panic!()
    };
    assert!((to_node.a - 2.0).abs() < 1e-9);
    assert!((to_node.e - 1.0).abs() < 1e-9);
    assert!(s.states[state.index()].clip.is_some());
    let Op::Shade { shading: sh1, .. } = &ops[1] else {
        panic!()
    };
    assert_eq!(sh0, sh1);
    assert_eq!(s.shadings.len(), 1);

    // Un patrón de mosaico directo no es un flujo indirecto.
    let direct_tiling = "<< /Pattern << /P << /Type /Pattern /PatternType 1 /PaintType 1 /TilingType 2 /BBox [0 0 10 10] /XStep 10 /YStep 10 >> >> >>";
    assert!(matches!(
        scene("/Pattern cs /P scn 0 0 1 1 re f", direct_tiling, &[]),
        Err(Error::Invalid(_))
    ));
}

#[test]
fn pattern_to_node_uses_pattern_matrix_not_ctm() {
    let pattern = stream_body(
        "/Type /Pattern /PatternType 1 /PaintType 1 /TilingType 2 /BBox [0 0 10 10] /XStep 10 /YStep 10 /Matrix [2 0 0 1 3 4] /Resources << >>",
        "0 0 5 5 re f",
    );
    // Preferimos probar también un patrón dentro de un formulario colocado con cm.
    let form = stream_body(
        "/Type /XObject /Subtype /Form /BBox [0 0 10 10] /Resources << /Pattern << /P 5 0 R >> >>",
        "/Pattern cs /P scn 0 0 10 10 re f",
    );
    let page_res = "<< /XObject << /F 6 0 R >> >>";
    let s = scene("3 0 0 3 100 200 cm /F Do", page_res, &[&pattern, &form]).unwrap();
    let Op::Child { node, .. } = s.nodes[0].ops[0] else {
        panic!()
    };
    let Op::Fill { paint, .. } = &s.nodes[node.index()].ops[0] else {
        panic!()
    };
    let Paint::Tiling {
        cell,
        to_node,
        bbox,
        x_step,
        y_step,
    } = paint
    else {
        panic!()
    };
    let (cell, to_node, bbox, x_step, y_step) = (*cell, *to_node, *bbox, *x_step, *y_step);
    assert!((to_node.a - 2.0).abs() < 1e-9);
    assert!((to_node.e - 3.0).abs() < 1e-9);
    assert_eq!(bbox, crate::Rect::new(0.0, 0.0, 10.0, 10.0));
    assert_eq!((x_step, y_step), (10.0, 10.0));
    assert_eq!(s.nodes[cell.index()].ops.len(), 1);
    assert_eq!(s.nodes.len(), 3);
    // XStep cero es inválido.
    let bad = stream_body(
        "/Type /Pattern /PatternType 1 /PaintType 1 /TilingType 2 /BBox [0 0 10 10] /XStep 0 /YStep 10 /Resources << >>",
        "0 0 5 5 re f",
    );
    assert!(
        scene(
            "/Pattern cs /P scn 0 0 1 1 re f",
            "<< /Pattern << /P 5 0 R >> >>",
            &[&bad]
        )
        .is_err()
    );
}

#[test]
fn uncolored_pattern_color_is_in_node_key() {
    let resources = "<< /ColorSpace << /PCS [/Pattern /DeviceRGB] >> /Pattern << /P 5 0 R >> >>";
    let pattern = stream_body(
        "/Type /Pattern /PatternType 1 /PaintType 2 /TilingType 2 /BBox [0 0 10 10] /XStep 10 /YStep 10 /Resources << >>",
        "0 0 5 5 re f",
    );
    let s = scene(
        "/PCS cs 1 0 0 /P scn 0 0 10 10 re f /PCS cs 0 1 0 /P scn 0 0 10 10 re f",
        resources,
        &[&pattern],
    )
    .unwrap();
    let cells: Vec<NodeId> = s.nodes[0]
        .ops
        .iter()
        .map(|op| match op {
            Op::Fill {
                paint: Paint::Tiling { cell, .. },
                ..
            } => *cell,
            _ => panic!(),
        })
        .collect();
    assert_ne!(cells[0], cells[1]);
    let Op::Fill { paint: p0, .. } = &s.nodes[cells[0].index()].ops[0] else {
        panic!()
    };
    let Op::Fill { paint: p1, .. } = &s.nodes[cells[1].index()].ops[0] else {
        panic!()
    };
    assert_eq!(*p0, Paint::Rgb([1.0, 0.0, 0.0]));
    assert_eq!(*p1, Paint::Rgb([0.0, 1.0, 0.0]));
}

#[test]
fn shading_pattern_clips_with_path_and_rejects_stroke_text() {
    let resources = "<< /Pattern << /P 5 0 R >> /Shading << /S 6 0 R >> >>";
    let pattern = "<< /Type /Pattern /PatternType 2 /Matrix [2 0 0 1 1 0] /Shading 6 0 R >>";
    let shading = "<< /ShadingType 1 /ColorSpace /DeviceRGB /Domain [0 1 0 1] /Function 7 0 R >>";
    let func = stream_body(
        "/FunctionType 4 /Domain [0 1 0 1] /Range [0 1 0 1 0 1]",
        "{ pop pop 1 0 0 }",
    );
    let s = scene(
        "/Pattern cs /P scn 4 0 0 4 0 0 cm 0 0 10 10 re f /S sh",
        resources,
        &[pattern, shading, &func],
    )
    .unwrap();
    let ops = &s.nodes[0].ops;
    assert_eq!(ops.len(), 2);
    let Op::Shade {
        shading: sh,
        to_node,
        state,
    } = &ops[0]
    else {
        panic!()
    };
    assert!((to_node.a - 2.0).abs() < 1e-9);
    assert!((to_node.e - 1.0).abs() < 1e-9);
    let clip_id = s.states[state.index()].clip.unwrap();
    let clip = &s.clips[clip_id.index()];
    assert_eq!(clip.to_node.a, 4.0, "el recorte sí usa la CTM actual");
    let Op::Shade { shading: sh2, .. } = &ops[1] else {
        panic!()
    };
    assert_eq!(sh, sh2);
    assert_eq!(s.shadings.len(), 1);

    assert!(
        scene(
            "/Pattern cs /P SCN 0 0 1 1 re S",
            resources,
            &[pattern, shading, &func]
        )
        .is_err()
    );
    let font = "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>";
    let txt_res = "<< /Pattern << /P 5 0 R >> /Font << /F1 8 0 R >> >>";
    assert!(
        scene(
            "BT /F1 10 Tf /Pattern cs /P scn (A) Tj ET",
            txt_res,
            &[pattern, shading, &func, font]
        )
        .is_err()
    );
}

#[test]
fn pattern_background_and_shading_errors() {
    let resources = "<< /Pattern << /P 5 0 R >> >>";
    let pattern = "<< /Type /Pattern /PatternType 2 /Shading 6 0 R >>";
    let shading = "<< /ShadingType 1 /ColorSpace /DeviceRGB /Domain [0 1 0 1] /Background [0 0 0] /Function 7 0 R >>";
    let func = stream_body(
        "/FunctionType 4 /Domain [0 1 0 1] /Range [0 1 0 1 0 1]",
        "{ pop pop 1 0 0 }",
    );
    assert!(
        scene(
            "/Pattern cs /P scn 0 0 1 1 re f",
            resources,
            &[pattern, shading, &func]
        )
        .is_err()
    );
}

#[test]
fn images_rgb_gray_and_flate_range() {
    let resources = "<< /XObject << /Im1 5 0 R /Im2 6 0 R /Im3 7 0 R >> >>";
    let rgb = "<< /Type /XObject /Subtype /Image /Width 2 /Height 2 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Length 12 >>\nstream\nabcdefghijkl\nendstream";
    let gray = "<< /Type /XObject /Subtype /Image /Width 2 /Height 1 /ColorSpace /DeviceGray /BitsPerComponent 8 /Length 2 >>\nstream\nab\nendstream";
    let compressed = [0x78u8, 0x01, 0x02, 0x03, 0x04];
    let flate_dict = format!(
        "/Type /XObject /Subtype /Image /Width 2 /Height 2 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter [/FlateDecode] /Decode [0 1 0 1 0 1] /Interpolate true /Length {}",
        compressed.len()
    );
    let mut flate_body = format!("<< {flate_dict} >>\nstream\n").into_bytes();
    flate_body.extend_from_slice(&compressed);
    flate_body.extend_from_slice(b"\nendstream");
    let contents = [Blob::from("q 2 0 0 2 10 20 cm /Im1 Do Q /Im2 Do /Im3 Do")];
    let doc_objects = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources {resources} /Contents 4 0 R >>"
        )
        .into_bytes(),
        {
            let mut b = format!("<< /Length {} >>\nstream\n", contents[0].len()).into_bytes();
            b.extend_from_slice(&contents[0]);
            b.extend_from_slice(b"\nendstream");
            b
        },
        rgb.as_bytes().to_vec(),
        gray.as_bytes().to_vec(),
        flate_body,
    ];
    let doc = Document::from_bytes(classic(&doc_objects)).unwrap();
    let tree = PageTree::open(&doc).unwrap();
    let page = tree.page(&doc, 1).unwrap();
    let s = build_scene(&doc, &page).unwrap();
    assert_eq!(s.images.len(), 3);
    let Op::Image { image, to_node, .. } = s.nodes[0].ops[0] else {
        panic!()
    };
    assert!((to_node.a - 2.0).abs() < 1e-9);
    assert!((to_node.e - 10.0).abs() < 1e-9);
    let img = &s.images[image.index()];
    assert_eq!((img.width, img.height), (2, 2));
    assert!(matches!(img.data, ImageData::Rgb(_)));
    let Op::Image { image: gray_id, .. } = s.nodes[0].ops[1] else {
        panic!()
    };
    let gray_img = &s.images[gray_id.index()];
    match &gray_img.data {
        ImageData::Rgb(bytes) => assert_eq!(&bytes[..], b"aaabbb"),
        _ => panic!(),
    }
    let Op::Image {
        image: flate_id, ..
    } = s.nodes[0].ops[2]
    else {
        panic!()
    };
    let flate_img = &s.images[flate_id.index()];
    assert!(flate_img.interpolate);
    match &flate_img.data {
        ImageData::Flate { source, range } => {
            assert_eq!(&source[range.clone()], &compressed);
        }
        _ => panic!(),
    }
}

#[test]
fn unsupported_operators_and_operands() {
    assert!(matches!(
        scene("BI ID", "<< >>", &[]),
        Err(Error::Unsupported(s)) if s.contains("BI")
    ));
    assert!(matches!(
        scene("/Name foobar", "<< >>", &[]),
        Err(Error::Unsupported(s)) if s.contains("foobar")
    ));
    // BX/EX ignora operadores desconocidos.
    let s = scene("BX /X 1 2 cannot 3 /Y Do2 EX 0 0 1 1 re f", "<< >>", &[]).unwrap();
    assert_eq!(s.nodes[0].ops.len(), 1);
    // Operandos de más se ignoran por delante; de menos es Invalid.
    let s = scene("9 8 0 0 1 1 re f", "<< >>", &[]).unwrap();
    assert_eq!(s.nodes[0].ops.len(), 1);
    assert!(matches!(
        scene("0 0 1 re f", "<< >>", &[]),
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        scene("1 2 3 foobar", "<< >>", &[]),
        Err(Error::Unsupported(_))
    ));
    // Marcadores y compatibilidad no pintan.
    let s = scene(
        "/Tag BMC /Tag << /A 1 >> BDC /P << >> DP /P MP EMC EMC 0 0 1 1 re f",
        "<< >>",
        &[],
    )
    .unwrap();
    assert_eq!(s.nodes[0].ops.len(), 1);
}

#[test]
fn extgstate_fields_and_blend_array() {
    let resources = "<< /ExtGState << /G0 5 0 R >> /Font << /F1 6 0 R >> >>";
    let gs = "<< /Type /ExtGState /LW 3 /LC 1 /LJ 2 /ML 4 /D [[5 2] 1] /ca 0.4 /CA 0.6 /BM [/Unknown /Screen] /Font [6 0 R 12] >>";
    let font = "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>";
    let s = scene(
        "/G0 gs 0 0 5 5 m 5 5 l S BT 1 0 0 1 10 20 Tm (A) Tj ET",
        resources,
        &[gs, font],
    )
    .unwrap();
    let Op::Stroke { style, state, .. } = s.nodes[0].ops[0] else {
        panic!()
    };
    let Op::Glyph { to_node, .. } = &s.nodes[0].ops[1] else {
        panic!()
    };
    assert!((to_node.a - 12.0).abs() < 1e-9);
    assert!((to_node.d - 12.0).abs() < 1e-9);
    let st = &s.strokes[style.index()];
    assert_eq!(st.width, 3.0);
    assert_eq!(st.cap, LineCap::Round);
    assert_eq!(st.join, LineJoin::Bevel);
    assert_eq!(st.miter_limit, 4.0);
    assert_eq!(st.dash, vec![5.0, 2.0]);
    assert_eq!(st.dash_phase, 1.0);
    let sc = &s.states[state.index()];
    assert_eq!(sc.fill_alpha, 0.4);
    assert_eq!(sc.stroke_alpha, 0.6);
    assert_eq!(sc.blend, Blend::Screen);
    assert!(
        scene(
            "/G0 gs",
            "<< /ExtGState << /G0 5 0 R >> >>",
            &["<< /AIS true >>"]
        )
        .is_err()
    );
    assert!(
        scene(
            "/G0 gs",
            "<< /ExtGState << /G0 5 0 R >> >>",
            &["<< /SMask << /S /Alpha /G 0 0 R >> >>"]
        )
        .is_err()
    );
    assert!(
        scene(
            "/G0 gs",
            "<< /ExtGState << /G0 5 0 R >> >>",
            &["<< /SMask << /S /Luminosity /G 5 0 R /TR 7 0 R >> >>"]
        )
        .is_err()
    );
}

#[test]
fn path_operators_need_current_point() {
    for content in ["0 0 l", "0 0 1 1 2 2 c", "0 0 1 1 v", "0 0 1 1 y"] {
        let result = scene(content, "<< >>", &[]);
        assert!(
            matches!(result, Err(Error::Invalid(_))),
            "{content} debería ser Invalid"
        );
    }
    // h sin trazado no hace nada.
    let s = scene("h f", "<< >>", &[]).unwrap();
    assert!(s.nodes[0].ops.is_empty());
    // Tras h el punto actual es el inicio del subtrazado y se puede seguir con l.
    let s = scene("2 3 m 4 3 l 4 8 l h 0 1 l f", "<< >>", &[]).unwrap();
    let Op::Fill { path, .. } = s.nodes[0].ops[0] else {
        panic!()
    };
    let segs: Vec<Segment> = s.paths.get(path).unwrap().segments().collect();
    assert_eq!(segs.len(), 5);
    assert_eq!(segs[0], Segment::Move(crate::Point::new(2.0, 3.0)));
    assert_eq!(segs[1], Segment::Line(crate::Point::new(4.0, 3.0)));
    assert_eq!(segs[2], Segment::Line(crate::Point::new(4.0, 8.0)));
    assert_eq!(segs[3], Segment::Close);
    assert_eq!(segs[4], Segment::Line(crate::Point::new(0.0, 1.0)));
}

#[test]
fn fill_stroke_with_transparency_is_unsupported() {
    // Con estado trivial, B sigue dando relleno y trazo sucesivos.
    let trivial = scene("0 0 m 10 0 l 10 10 l B", "<< >>", &[]).unwrap();
    assert_eq!(trivial.nodes[0].ops.len(), 2);
    assert!(matches!(trivial.nodes[0].ops[0], Op::Fill { .. }));
    assert!(matches!(trivial.nodes[0].ops[1], Op::Stroke { .. }));

    let resources = "<< /ExtGState << /G0 5 0 R /G1 6 0 R /G2 7 0 R >> >>";
    let mask = stream_body(
        "/Type /XObject /Subtype /Form /BBox [0 0 10 10] /Group << /S /Transparency >>",
        "0 0 1 1 re f",
    );
    let gs_alpha = "<< /Type /ExtGState /ca 0.5 >>";
    let gs_blend = "<< /Type /ExtGState /BM /Multiply >>";
    let gs_mask = "<< /Type /ExtGState /SMask << /S /Luminosity /G 8 0 R >> >>";
    for op in ["B", "B*", "b", "b*"] {
        for prefix in ["/G0 gs", "/G1 gs", "/G2 gs"] {
            let content = format!("{prefix} 0 0 m 10 0 l 10 10 l {op}");
            let result = scene(
                content.as_str(),
                resources,
                &[gs_alpha, gs_blend, gs_mask, &mask],
            );
            assert!(
                matches!(result, Err(Error::Unsupported(_))),
                "{prefix} {op}"
            );
        }
    }
}

#[test]
fn compatible_blend_name_is_normal() {
    let resources = "<< /ExtGState << /G0 5 0 R /G1 6 0 R >> >>";
    let s = scene(
        "/G0 gs 0 0 1 1 re f /G1 gs 0 0 1 1 re f",
        resources,
        &[
            "<< /Type /ExtGState /BM /Compatible >>",
            "<< /Type /ExtGState /BM [/Compatible] >>",
        ],
    )
    .unwrap();
    for op in &s.nodes[0].ops {
        let Op::Fill { state, .. } = op else { panic!() };
        assert_eq!(s.states[state.index()].blend, Blend::Normal);
    }
}

#[test]
fn extgstate_font_requires_indirect_reference() {
    let resources = "<< /ExtGState << /G0 5 0 R >> /Font << /F1 6 0 R >> >>";
    let font = "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>";
    assert!(matches!(
        scene(
            "/G0 gs BT (A) Tj ET",
            resources,
            &["<< /Type /ExtGState /Font [/F1 12] >>", font]
        ),
        Err(Error::Invalid(_))
    ));
    let s = scene(
        "/G0 gs BT 1 0 0 1 0 0 Tm (A) Tj ET",
        resources,
        &["<< /Type /ExtGState /Font [6 0 R 9] >>", font],
    )
    .unwrap();
    let Op::Glyph { to_node, .. } = &s.nodes[0].ops[0] else {
        panic!()
    };
    assert!((to_node.a - 9.0).abs() < 1e-9);
}

#[test]
fn contents_split_between_operands_and_operator() {
    let contents = [
        Blob::from("0 0 10 10 "),
        Blob::from("re "),
        Blob::from("0.1 0.2 0.3 rg f"),
    ];
    let s = build_with("", "<< >>", &contents, &[]).unwrap();
    let Op::Fill { paint, .. } = &s.nodes[0].ops[0] else {
        panic!()
    };
    assert_eq!(*paint, Paint::Rgb([0.1, 0.2, 0.3]));
    let Op::Fill { path, .. } = &s.nodes[0].ops[0] else {
        panic!()
    };
    assert_eq!(s.paths.get(*path).unwrap().segments().count(), 5);
}

#[test]
fn cycles_and_depth_limits() {
    // Ciclo de formularios.
    let self_form = stream_body(
        "/Type /XObject /Subtype /Form /BBox [0 0 10 10] /Resources << /XObject << /F 5 0 R >> >>",
        "/F Do",
    );
    let e = scene("/F Do", "<< /XObject << /F 5 0 R >> >>", &[&self_form]);
    assert!(matches!(e, Err(Error::Invalid(s)) if s.contains("ciclo")));

    // Ciclo de patrones.
    let self_pat = stream_body(
        "/Type /Pattern /PatternType 1 /PaintType 1 /TilingType 2 /BBox [0 0 10 10] /XStep 10 /YStep 10 /Resources << /Pattern << /P 5 0 R >> >>",
        "/Pattern cs /P scn 0 0 5 5 re f",
    );
    let e = scene(
        "/Pattern cs /P scn 0 0 5 5 re f",
        "<< /Pattern << /P 5 0 R >> >>",
        &[&self_pat],
    );
    assert!(matches!(e, Err(Error::Invalid(s)) if s.contains("ciclo")));

    // Ciclo de máscaras.
    let gs = "<< /SMask << /S /Luminosity /G 6 0 R >> >>";
    let mask_form = stream_body(
        "/Type /XObject /Subtype /Form /BBox [0 0 10 10] /Resources << /ExtGState << /GS 5 0 R >> >>",
        "/GS gs 0 0 5 5 re f",
    );
    let e = scene(
        "/GS gs 0 0 1 1 re f",
        "<< /ExtGState << /GS 5 0 R >> >>",
        &[gs, &mask_form],
    );
    assert!(matches!(e, Err(Error::Invalid(s)) if s.contains("ciclo")));

    // Cadena de 300 formularios permitida; 301 error.
    fn chain_scene(n: usize) -> Result<Scene, Error> {
        let mut extras: Vec<String> = Vec::new();
        for i in 0..n {
            let last = i + 1 == n;
            let dict = if last {
                "/Type /XObject /Subtype /Form /BBox [0 0 10 10]".to_string()
            } else {
                format!(
                    "/Type /XObject /Subtype /Form /BBox [0 0 10 10] /Resources << /XObject << /F {} 0 R >> >>",
                    5 + i + 1
                )
            };
            let content = if last { "0 0 1 1 re f" } else { "/F Do" };
            extras.push(stream_body(&dict, content));
        }
        let refs: Vec<&str> = extras.iter().map(|s| s.as_str()).collect();
        scene("/F Do", "<< /XObject << /F 5 0 R >> >>", &refs)
    }
    let ok = chain_scene(300).unwrap();
    assert_eq!(ok.nodes.len(), 301);
    let too_deep = chain_scene(301);
    assert!(matches!(too_deep, Err(Error::Invalid(s)) if s.contains("niveles")));
}

#[test]
fn shading_sh_shared_and_state() {
    let resources = "<< /Shading << /S 5 0 R >> >>";
    let shading = "<< /ShadingType 1 /ColorSpace /DeviceRGB /Domain [0 1 0 1] /Function 6 0 R >>";
    let func = stream_body(
        "/FunctionType 4 /Domain [0 1 0 1] /Range [0 1 0 1 0 1]",
        "{ pop pop 1 0 0 }",
    );
    let s = scene("/S sh 1 0 0 1 5 5 cm /S sh", resources, &[shading, &func]).unwrap();
    let ops = &s.nodes[0].ops;
    assert_eq!(ops.len(), 2);
    let (a, ma) = match &ops[0] {
        Op::Shade {
            shading, to_node, ..
        } => (*shading, *to_node),
        _ => panic!(),
    };
    let (b, mb) = match &ops[1] {
        Op::Shade {
            shading, to_node, ..
        } => (*shading, *to_node),
        _ => panic!(),
    };
    assert_eq!(a, b);
    assert_eq!(s.shadings.len(), 1);
    assert!((mb.e - 5.0).abs() < 1e-9);
    assert!((ma.e - 0.0).abs() < 1e-9);
}

#[test]
fn metamorphic_equivalent_forms_give_same_geometry() {
    // Mismo dibujo escrito de dos formas: re vs vértices, rg vs cs/scn, cm partido y contenido troceado.
    let a = scene(
        "q 2 0 0 2 10 20 cm 0.2 0.4 0.6 rg 0 0 10 5 re f Q",
        "<< >>",
        &[],
    )
    .unwrap();
    let b = scene(
        "2 0 0 2 10 20 cm 1 0 0 1 0 0 cm /DeviceRGB cs 0.2 0.4 0.6 scn 0 0 m 10 0 l 10 5 l 0 5 l h f",
        "<< >>",
        &[],
    )
    .unwrap();
    type Geometry = Vec<(i64, i64)>;
    type Compared = (Geometry, [u32; 3]);
    let compare = |s: &Scene| -> Vec<Compared> {
        s.nodes[0]
            .ops
            .iter()
            .map(|op| match op {
                Op::Fill {
                    path,
                    to_node,
                    paint,
                    ..
                } => {
                    let points: Vec<(i64, i64)> = s
                        .paths
                        .get(*path)
                        .unwrap()
                        .segments()
                        .map(|seg| match seg {
                            Segment::Move(p) | Segment::Line(p) => {
                                let q = to_node.apply(p);
                                ((q.x * 1e9).round() as i64, (q.y * 1e9).round() as i64)
                            }
                            Segment::Cubic(_, _, p) => {
                                let q = to_node.apply(p);
                                ((q.x * 1e9).round() as i64, (q.y * 1e9).round() as i64)
                            }
                            Segment::Close => (0, 0),
                        })
                        .collect();
                    let color = match paint {
                        Paint::Rgb(c) => [c[0].to_bits(), c[1].to_bits(), c[2].to_bits()],
                        _ => panic!(),
                    };
                    (points, color)
                }
                _ => panic!(),
            })
            .collect()
    };
    assert_eq!(compare(&a), compare(&b));
    let pa = match &a.nodes[0].ops[0] {
        Op::Fill { paint, .. } => paint.clone(),
        _ => panic!(),
    };
    let pb = match &b.nodes[0].ops[0] {
        Op::Fill { paint, .. } => paint.clone(),
        _ => panic!(),
    };
    assert_eq!(pa, pb);
}

#[test]
fn page_root_group_read_from_page_dictionary() {
    let s = build_with(
        "/Group << /S /Transparency /I true /K false >>",
        "<< >>",
        &[Blob::from("0 0 1 1 re f")],
        &[],
    )
    .unwrap();
    assert_eq!(
        s.nodes[0].group,
        Some(crate::scene::Group {
            isolated: true,
            knockout: false
        })
    );
}

#[test]
fn pages_sharing_contents_keep_distinct_groups() {
    let objects = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 100 100] >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /Resources << >> /Contents 5 0 R /Group << /S /Transparency /I true>> >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /Resources << >> /Contents 5 0 R /Group << /S /Transparency /K true >> >>".to_vec(),
        b"<< /Length 13 >>\nstream\n0 0 1 1 re f\nendstream".to_vec(),
    ];
    let doc = Document::from_bytes(classic(&objects)).unwrap();
    let tree = PageTree::open(&doc).unwrap();
    let p1 = tree.page(&doc, 1).unwrap();
    let p2 = tree.page(&doc, 2).unwrap();
    let s1 = build_scene(&doc, &p1).unwrap();
    let s2 = build_scene(&doc, &p2).unwrap();
    assert_eq!(
        s1.nodes[0].group,
        Some(crate::scene::Group {
            isolated: true,
            knockout: false
        })
    );
    assert_eq!(
        s2.nodes[0].group,
        Some(crate::scene::Group {
            isolated: false,
            knockout: true
        })
    );
}

#[test]
fn glyph_ids_advance_without_outline() {
    let font = "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>";
    let resources = "<< /Font << /F1 5 0 R >> >>";
    let s = scene(
        "BT /F1 10 Tf 1 0 0 1 0 0 Tm (  ) Tj (A) Tj ET",
        resources,
        &[font],
    )
    .unwrap();
    let ops = &s.nodes[0].ops;
    assert_eq!(ops.len(), 1);
    let Op::Glyph { glyph, to_node, .. } = &ops[0] else {
        panic!()
    };
    assert_eq!(*glyph, crate::font::glyph_for_code(b'A'));
    // El espacio no tiene contorno pero avanza: 2 * 278/1000 * 10 = 5.56.
    assert!((to_node.e - 5.56).abs() < 1e-9, "e={}", to_node.e);
    assert_eq!(GlyphId::from(0), GlyphId(0));
}
