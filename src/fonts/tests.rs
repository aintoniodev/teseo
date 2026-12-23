//! Fuentes construidas en la propia prueba: programas TrueType, CFF y Type 1,
//! CMap y las cinco clases de fuente dentro de una página.

use super::Program;
use super::cff::CffFont;
use super::cmap::CMap;
use super::load::parse_program;
use super::truetype::TrueTypeFont;
use super::type1::{Type1Font, encrypt};
use super::{type1_cs, type2};
use crate::content::{ParallelOptions, build_scene, build_scene_with_options};
use crate::document::Document;
use crate::error::Error;
use crate::geom::{Matrix, Point, Rect};
use crate::pages::PageTree;
use crate::scene::{Op, Scene};
use crate::syntax::{Obj, ObjRef};

fn be16(out: &mut Vec<u8>, v: i32) {
    out.extend_from_slice(&(v as u16).to_be_bytes());
}

fn be32(out: &mut Vec<u8>, v: usize) {
    out.extend_from_slice(&(v as u32).to_be_bytes());
}

fn words(values: &[i32]) -> Vec<u8> {
    let mut out = Vec::new();
    values.iter().for_each(|&v| be16(&mut out, v));
    out
}

// ---------------------------------------------------------------- TrueType

/// Glifo simple: un rectángulo de `(x, y)` a `(x + w, y + h)`.
fn tt_box(x: i32, y: i32, w: i32, h: i32) -> Vec<u8> {
    let mut g = words(&[1, x, y, x + w, y + h, 3, 0]);
    g.extend_from_slice(&[1; 4]);
    g.extend(words(&[x, w, 0, -w]));
    g.extend(words(&[y, 0, h, 0]));
    g
}

/// Compuesto: el glifo 1 en su sitio y otra copia colgada de su punto 2.
fn tt_matched() -> Vec<u8> {
    let mut g = words(&[-1, 0, 0, 1000, 1000]);
    g.extend(words(&[0x0023, 1, 0, 0]));
    g.extend(words(&[0x0001, 1, 2, 0]));
    g
}

fn format6(first: i32, gids: &[i32]) -> Vec<u8> {
    let mut t = words(&[6, 10 + 2 * gids.len() as i32, 0, first, gids.len() as i32]);
    t.extend(words(gids));
    t
}

/// Formato 4 con un solo carácter y el segmento final obligatorio.
fn format4(code: i32, gid: i32) -> Vec<u8> {
    words(&[
        4,
        32,
        0,
        4,
        4,
        1,
        0,
        code,
        0xffff,
        0,
        code,
        0xffff,
        gid - code,
        1,
        0,
        0,
    ])
}

fn sfnt(tables: &[(&[u8; 4], Vec<u8>)]) -> Vec<u8> {
    let mut out = vec![0, 1, 0, 0];
    out.extend(words(&[tables.len() as i32, 0, 0, 0]));
    let mut offset = 12 + 16 * tables.len();
    for (tag, body) in tables {
        out.extend_from_slice(*tag);
        be32(&mut out, 0);
        be32(&mut out, offset);
        be32(&mut out, body.len());
        offset += body.len();
    }
    tables.iter().for_each(|t| out.extend_from_slice(&t.1));
    out
}

/// Glifos: 0 vacío, 1 caja, 2 caja ancha, 3 compuesto por puntos.
pub(crate) fn truetype(cmaps: &[(i32, i32, Vec<u8>)]) -> Vec<u8> {
    let glyphs = [
        Vec::new(),
        tt_box(100, 0, 200, 300),
        tt_box(0, 0, 500, 100),
        tt_matched(),
    ];
    let mut head = vec![0; 54];
    head[18..20].copy_from_slice(&1000u16.to_be_bytes());
    head[51] = 1;
    let mut maxp = vec![0; 6];
    maxp[5] = glyphs.len() as u8;
    let (mut loca, mut glyf) = (Vec::new(), Vec::new());
    be32(&mut loca, 0);
    for g in &glyphs {
        glyf.extend_from_slice(g);
        be32(&mut loca, glyf.len());
    }
    let mut cmap = words(&[0, cmaps.len() as i32]);
    let mut offset = 4 + 8 * cmaps.len();
    for (platform, encoding, sub) in cmaps {
        cmap.extend(words(&[*platform, *encoding]));
        be32(&mut cmap, offset);
        offset += sub.len();
    }
    cmaps.iter().for_each(|c| cmap.extend_from_slice(&c.2));
    let mut hhea = vec![0; 36];
    hhea[35] = 4;
    let hmtx = words(&[500, 0, 600, 0, 700, 0, 800, 0]);
    sfnt(&[
        (b"cmap", cmap),
        (b"glyf", glyf),
        (b"head", head),
        (b"hhea", hhea),
        (b"hmtx", hmtx),
        (b"loca", loca),
        (b"maxp", maxp),
    ])
}

fn bbox_of(path: &crate::scene::PathData) -> Rect {
    path.bbox().expect("contorno con puntos")
}

fn assert_box(r: Rect, expected: [f64; 4]) {
    let got = [r.x0(), r.y0(), r.x1(), r.y1()];
    for (g, e) in got.iter().zip(expected) {
        assert!((g - e).abs() < 1e-6, "{got:?} != {expected:?}");
    }
}

#[test]
fn truetype_outlines_compound_points_and_cmaps() {
    let cmaps = [
        (3, 1, format4(0x41, 1)),
        (3, 0, format6(0xf041, &[2])),
        (1, 0, format6(0x41, &[3])),
    ];
    let font = TrueTypeFont::parse(truetype(&cmaps)).unwrap();
    assert_box(bbox_of(&font.outline(1).unwrap()), [0.1, 0.0, 0.3, 0.3]);
    // El punto 0 de la segunda copia cae sobre el punto 2 de la primera.
    assert_box(bbox_of(&font.outline(3).unwrap()), [0.1, 0.0, 0.5, 0.6]);
    assert_eq!(font.cmaps.unicode.as_ref().unwrap().get(&0x41), Some(&1));
    assert_eq!(font.cmaps.symbol.as_ref().unwrap().get(&0xf041), Some(&2));
    assert_eq!(font.cmaps.mac.as_ref().unwrap().get(&0x41), Some(&3));
    assert!(font.outline_advance_is(2, 0.7));
    assert!(font.outline(0).unwrap().is_empty());
    assert!(font.outline(4).is_err());
}

impl TrueTypeFont {
    fn outline_advance_is(&self, gid: usize, em: f64) -> bool {
        (self.advance(gid) - em).abs() < 1e-9
    }
}

// --------------------------------------------------------------------- CFF

fn index(items: &[Vec<u8>]) -> Vec<u8> {
    let mut out = words(&[items.len() as i32]);
    if items.is_empty() {
        return out;
    }
    out.push(4);
    let mut offset = 1;
    be32(&mut out, offset);
    for item in items {
        offset += item.len();
        be32(&mut out, offset);
    }
    items.iter().for_each(|i| out.extend_from_slice(i));
    out
}

/// Charstring Type 2: enteros y operadores.
fn t2(tokens: &[T]) -> Vec<u8> {
    let mut out = Vec::new();
    for token in tokens {
        match token {
            T::N(n) => {
                out.push(28);
                be16(&mut out, *n);
            }
            T::Op(op) => out.push(*op),
        }
    }
    out
}

#[derive(Clone, Copy)]
enum T {
    N(i32),
    Op(u8),
}
use T::{N, Op as O};

fn dict_entry(out: &mut Vec<u8>, values: &[usize], op: &[u8]) {
    for &v in values {
        out.push(29);
        be32(out, v);
    }
    out.extend_from_slice(op);
}

/// CFF con los SID `sids` para los glifos 1.. y sus subrutinas.
fn cff(glyphs: &[Vec<u8>], sids: &[i32], local: &[Vec<u8>], global: &[Vec<u8>]) -> Vec<u8> {
    let head = vec![1, 0, 4, 4];
    let names = index(&[b"F".to_vec()]);
    let strings = index(&[b"extra".to_vec()]);
    let gsubrs = index(global);
    let charstrings = index(glyphs);
    let mut charset = vec![0];
    charset.extend(words(sids));
    let mut private = Vec::new();
    // Las subrutinas locales van justo tras el diccionario privado de 6 bytes.
    dict_entry(&mut private, &[6], &[19]);
    let top_len = index(&[vec![0; 23]]).len();
    let at_charstrings = head.len() + names.len() + top_len + strings.len() + gsubrs.len();
    let at_charset = at_charstrings + charstrings.len();
    let at_private = at_charset + charset.len();
    let mut top = Vec::new();
    dict_entry(&mut top, &[at_charset], &[15]);
    dict_entry(&mut top, &[at_charstrings], &[17]);
    dict_entry(&mut top, &[private.len(), at_private], &[18]);
    let top = index(&[top]);
    let parts = [
        head,
        names,
        top,
        strings,
        gsubrs,
        charstrings,
        charset,
        private,
    ];
    let mut out = parts.concat();
    out.extend(index(local));
    out
}

const RMOVE: u8 = 21;
const RLINE: u8 = 5;
const ENDCHAR: u8 = 14;

/// Cuadrado de 100 desde `(x, y)`, sin `endchar`.
fn t2_square(x: i32, y: i32) -> Vec<T> {
    vec![
        N(x),
        N(y),
        O(RMOVE),
        N(100),
        N(0),
        N(0),
        N(100),
        N(-100),
        N(0),
        O(RLINE),
    ]
}

fn run_cff(data: Vec<u8>, gid: usize) -> Result<type2::Glyph, Error> {
    let font = CffFont::parse(data)?;
    type2::run(&font, gid, Matrix::scale(0.001, 0.001))
}

#[test]
fn type2_subrs_hints_width_and_flex() {
    // Anchura 50, dos pares de hints, máscara y subrutinas local y global.
    let glyph = t2(&[
        N(50),
        N(0),
        N(10),
        N(20),
        N(10),
        O(18),
        O(19),
        O(0xc0),
        N(-107),
        O(10),
        N(-107),
        O(29),
        O(ENDCHAR),
    ]);
    let mut local = t2_square(10, 20);
    local.push(O(11));
    let mut global = t2_square(300, 0);
    global.push(O(11));
    let data = cff(
        &[t2(&[O(ENDCHAR)]), glyph],
        &[34],
        &[t2(&local)],
        &[t2(&global)],
    );
    let out = run_cff(data, 1).unwrap();
    assert_eq!(out.width, Some(50.0));
    assert_box(bbox_of(&out.path), [0.01, 0.02, 0.41, 0.22]);

    let flex = t2(&[
        N(0),
        N(0),
        O(RMOVE),
        N(10),
        N(10),
        N(20),
        N(30),
        N(40),
        N(10),
        N(10),
        O(12),
        O(34),
        O(ENDCHAR),
    ]);
    let out = run_cff(cff(&[flex], &[], &[], &[]), 0).unwrap();
    assert_eq!(out.path.points.len(), 7);
    let end = *out.path.points.last().unwrap();
    assert!((end.x - 0.11).abs() < 1e-9 && end.y.abs() < 1e-9, "{end:?}");
}

#[test]
fn type2_seac_and_names() {
    let mut base = t2_square(0, 0);
    base.push(O(ENDCHAR));
    let accent = base.clone();
    // `endchar` con dx, dy, código de A (65) y de acute (194).
    let composed = t2(&[N(200), N(300), N(65), N(194), O(ENDCHAR)]);
    let glyphs = [t2(&[O(ENDCHAR)]), t2(&base), t2(&accent), composed];
    let data = cff(&glyphs, &[34, 125, 391], &[], &[]);
    let font = CffFont::parse(data.clone()).unwrap();
    assert_eq!(font.gid_for_name(b"acute"), Some(2));
    assert_eq!(font.gid_for_name(b"extra"), Some(3));
    let out = run_cff(data, 3).unwrap();
    assert_box(bbox_of(&out.path), [0.0, 0.0, 0.3, 0.4]);
}

#[test]
fn type2_hostile_programs_fail_cleanly() {
    let endless = t2(&[N(-107), O(10)]);
    let recursion = cff(&[t2(&[N(-107), O(10)])], &[], &[endless], &[]);
    assert!(run_cff(recursion, 0).is_err());
    // Cada nivel llama muchas veces al siguiente: lo corta el tope de pasos.
    let call = |n: i32| [t2(&[N(n), O(29)]).repeat(40), t2(&[O(11)])].concat();
    let mut bombs: Vec<Vec<u8>> = (1..8).map(|level| call(level - 107)).collect();
    bombs.push(t2(&[O(11)]));
    let bomb = cff(&[t2(&[N(-107), O(29)])], &[], &[], &bombs);
    assert!(run_cff(bomb, 0).is_err());
    let overflow = t2(&[N(1)]).repeat(600);
    assert!(run_cff(cff(&[overflow], &[], &[], &[]), 0).is_err());
    let huge_index = t2(&[
        N(1),
        N(32000),
        O(12),
        O(24),
        N(32000),
        O(12),
        O(24),
        O(12),
        O(29),
    ]);
    assert!(run_cff(cff(&[huge_index], &[], &[], &[]), 0).is_err());
    let nested = t2(&[N(0), N(0), N(65), N(65), O(ENDCHAR)]);
    let data = cff(&[t2(&[O(ENDCHAR)]), nested], &[34], &[], &[]);
    assert!(run_cff(data, 1).is_err());
}

// ------------------------------------------------------------------ Type 1

/// Charstring Type 1: los números van siempre en cinco bytes.
fn t1(tokens: &[T]) -> Vec<u8> {
    let mut out = Vec::new();
    for token in tokens {
        match token {
            N(n) => {
                out.push(255);
                be32(&mut out, *n as usize);
            }
            O(op) => out.push(*op),
        }
    }
    out
}

fn type1(glyphs: &[(&str, Vec<u8>)], subrs: &[Vec<u8>], len_iv: usize, hex: bool) -> Vec<u8> {
    let locked = |code: &[u8]| encrypt(&[vec![0; len_iv], code.to_vec()].concat(), 4330);
    let mut private = format!("0000dup /Private 8 dict begin /lenIV {len_iv} def\n").into_bytes();
    private.extend(format!("/Subrs {} array\n", subrs.len()).into_bytes());
    for (i, subr) in subrs.iter().enumerate() {
        let code = locked(subr);
        private.extend(format!("dup {i} {} RD ", code.len()).into_bytes());
        private.extend(code);
        private.extend_from_slice(b" NP\n");
    }
    private.extend_from_slice(b"ND\n2 index /CharStrings 9 dict dup begin\n");
    for (name, glyph) in glyphs {
        let code = locked(glyph);
        private.extend(format!("/{name} {} -| ", code.len()).into_bytes());
        private.extend(code);
        private.extend_from_slice(b" |-\n");
    }
    private.extend_from_slice(b"end\nend\n");
    let mut out = b"%!FontType1\n/FontMatrix [0.001 0 0 0.001 0 0] readonly def\n\
        /Encoding StandardEncoding def\ncurrentfile eexec\n"
        .to_vec();
    let cipher = encrypt(&private, 55665);
    if hex {
        cipher
            .iter()
            .for_each(|b| out.extend(format!("{b:02X}").into_bytes()));
    } else {
        out.extend(cipher);
    }
    out
}

const HSBW: u8 = 13;
const CLOSE: u8 = 9;

fn t1_square(sbx: i32) -> Vec<u8> {
    t1(&[
        N(sbx),
        N(600),
        O(HSBW),
        N(0),
        N(0),
        O(RMOVE),
        N(100),
        O(6),
        N(100),
        O(7),
        N(-100),
        O(6),
        O(CLOSE),
        O(ENDCHAR),
    ])
}

fn run_t1(data: Vec<u8>, name: &str) -> Result<type1_cs::Glyph, Error> {
    let font = Type1Font::parse(data)?;
    let gid = font.gid_for_name(name.as_bytes()).unwrap();
    type1_cs::run(&font, gid, font.matrix)
}

#[test]
fn type1_eexec_leniv_subrs_and_seac() {
    for (len_iv, hex) in [(4, false), (0, true), (7, false)] {
        let subr = t1(&[N(100), O(6), N(100), O(7), O(11)]);
        let by_subr = t1(&[
            N(50),
            N(600),
            O(HSBW),
            N(0),
            N(0),
            O(RMOVE),
            N(0),
            O(10),
            O(CLOSE),
            O(ENDCHAR),
        ]);
        // seac: asb 10, adx 210, ady 300, A y acute.
        let seac = t1(&[
            N(0),
            N(600),
            O(HSBW),
            N(10),
            N(210),
            N(300),
            N(65),
            N(194),
            O(12),
            O(6),
        ]);
        let glyphs = [("A", by_subr), ("acute", t1_square(10)), ("Aacute", seac)];
        let data = type1(&glyphs, &[subr], len_iv, hex);
        let a = run_t1(data.clone(), "A").unwrap();
        assert_eq!(a.width, 600.0);
        assert_box(bbox_of(&a.path), [0.05, 0.0, 0.15, 0.1]);
        let composed = run_t1(data, "Aacute").unwrap();
        assert_box(bbox_of(&composed.path), [0.05, 0.0, 0.31, 0.4]);
    }
}

#[test]
fn type1_flex_hint_replacement_and_sbw() {
    let call = |args: i32, n: i32| vec![N(args), N(n), O(12), O(16)];
    let mut flex = vec![N(0), N(0), N(500), N(0), O(12), O(7), N(0), N(0), O(RMOVE)];
    flex.extend(call(0, 1));
    // Punto de referencia y los seis de las dos cúbicas.
    for (dx, dy) in [
        (50, 0),
        (-40, 10),
        (20, 10),
        (20, 0),
        (20, 0),
        (20, -10),
        (10, -10),
    ] {
        flex.extend([N(dx), N(dy), O(RMOVE)]);
        flex.extend(call(0, 2));
    }
    flex.extend([N(50), N(100), N(0), N(3), N(0), O(12), O(16)]);
    flex.extend([O(12), O(17), O(12), O(17), O(12), O(33)]);
    // OtherSubr 3: el número de subrutina vuelve con `pop`.
    flex.extend([N(0), N(1), N(3), O(12), O(16), O(12), O(17), O(10)]);
    flex.extend([N(-100), O(6), O(CLOSE), O(ENDCHAR)]);
    let subr = t1(&[N(0), N(-50), O(5), O(11)]);
    let data = type1(&[("A", t1(&flex))], &[subr], 4, false);
    let out = run_t1(data, "A").unwrap();
    assert_eq!(out.width, 500.0);
    // Mover, dos cúbicas, dos líneas y cierre: el flex no parte el contorno.
    assert_eq!(out.path.points.len(), 1 + 6 + 2);
    assert_eq!(out.path.points[6], Point::new(0.1, 0.0));
}

#[test]
fn type1_hostile_programs_fail_cleanly() {
    let endless = t1(&[N(0), O(10)]);
    let glyph = t1(&[N(0), N(600), O(HSBW), N(0), O(10)]);
    let data = type1(&[("A", glyph)], &[endless], 4, false);
    assert!(run_t1(data, "A").is_err());
    let overflow = t1(&[N(1)]).repeat(80);
    assert!(run_t1(type1(&[("A", overflow)], &[], 4, false), "A").is_err());
    let good = type1(&[("A", t1_square(0))], &[], 4, false);
    for cut in (0..good.len()).step_by(7) {
        run_t1_quietly(good[..cut].to_vec());
    }
}

fn run_t1_quietly(data: Vec<u8>) {
    parse_program(data).and_then(|p| p.outline(0)).ok();
}

#[test]
fn damaged_programs_never_panic() {
    let cmaps = [(3, 1, format4(0x41, 1)), (1, 0, format6(0x41, &[3]))];
    let mut square = t2_square(0, 0);
    square.push(O(ENDCHAR));
    let programs = [
        truetype(&cmaps),
        cff(&[t2(&square), t2(&square)], &[34], &[t2(&[O(11)])], &[]),
        type1(&[("A", t1_square(0))], &[t1(&[O(11)])], 4, false),
    ];
    for program in &programs {
        for at in 0..program.len() {
            run_t1_quietly(program[..at].to_vec());
            for value in [0, 0x7f, 0xff] {
                let mut damaged = program.clone();
                damaged[at] = value;
                probe(damaged);
            }
        }
    }
}

fn probe(data: Vec<u8>) {
    let Ok(program) = parse_program(data) else {
        return;
    };
    let count = match &program {
        Program::TrueType(f) => f.num_glyphs,
        Program::Cff(f, _) => f.glyph_count(),
        Program::Type1(_) | Program::Substitute(_) | Program::Fallback(_) => 1,
    };
    for gid in 0..count.min(8) {
        program.outline(gid).ok();
        program.advance(gid).ok();
    }
}

// -------------------------------------------------------------------- CMap

#[test]
fn cmap_mixed_lengths_ranges_and_damage() {
    let text = b"/WMode 1 def\n2 begincodespacerange <00> <7F> <8000> <FFFF> endcodespacerange\n\
        2 begincidrange <8100> <81FF> 500 <20> <7E> 1 endcidrange\n\
        1 begincidchar <41> 900 endcidchar\n";
    let map = CMap::parse(text).unwrap();
    assert!(map.vertical);
    assert_eq!(map.next(&[0x42, 0x41]), (0x42, 1, 35));
    assert_eq!(map.next(&[0x81, 0x05]), (0x8105, 2, 505));
    assert_eq!(map.next(&[0x90, 0x00]), (0x9000, 2, 0));
    assert_eq!(map.next(&[0x81]), (0x81, 1, 0));
    for cut in 0..text.len() {
        CMap::parse(&text[..cut]).ok();
    }
    assert!(CMap::parse(b"/NoExiste-H usecmap").is_err());
    let japanese = CMap::parse(b"/90ms-RKSJ-H usecmap").unwrap();
    assert_eq!(japanese.next(&[0x82, 0xa0, 0x41]), (0x82a0, 2, 843));
    assert_eq!(japanese.next(b"A"), (0x41, 1, 264));
    assert_eq!(CMap::identity(false).next(&[1, 2, 3]), (0x102, 2, 0x102));
}

// ------------------------------------------------------- Fuentes en página

fn stream(dict: &str, data: &[u8]) -> Vec<u8> {
    let mut out = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
    out.extend_from_slice(data);
    out.extend_from_slice(b"\nendstream");
    out
}

/// Página con la fuente `F` en el objeto 5; los extra empiezan en el 6.
fn page(content: &str, font: &str, extra: &[Vec<u8>]) -> Result<Scene, Error> {
    let doc = page_document(content, font, extra)?;
    let tree = PageTree::open(&doc)?;
    let page = tree.page(&doc, 1)?;
    build_scene(&doc, &page)
}

fn page_document(content: &str, font: &str, extra: &[Vec<u8>]) -> Result<Document, Error> {
    let mut objects = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents 4 0 R \
          /Resources << /Font << /F 5 0 R >> >> >>"
            .to_vec(),
        stream("", content.as_bytes()),
        font.as_bytes().to_vec(),
    ];
    objects.extend_from_slice(extra);
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut table = String::new();
    for (i, body) in objects.iter().enumerate() {
        table.push_str(&format!("{:010} 00000 n \n", out.len()));
        out.extend(format!("{} 0 obj\n", i + 1).into_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    let size = objects.len() + 1;
    out.extend(
        format!(
            "xref\n0 {size}\n0000000000 65535 f \n{table}trailer\n<< /Size {size} /Root 1 0 R >>\n\
             startxref\n{xref}\n%%EOF\n"
        )
        .into_bytes(),
    );
    Document::from_bytes(out)
}

/// Cajas en la página de lo relleno en el nodo raíz.
fn fills(scene: &Scene) -> Vec<Rect> {
    let ops = scene.nodes[0].ops.iter();
    ops.filter_map(|op| match op {
        Op::Fill { path, to_node, .. } => {
            let r = scene.paths.get(*path)?.bbox()?;
            let m = scene.matrices[to_node.index()];
            let a = m.apply(Point::new(r.x0(), r.y0()));
            let b = m.apply(Point::new(r.x1(), r.y1()));
            Some(Rect::new(a.x, a.y, b.x, b.y))
        }
        _ => None,
    })
    .collect()
}

fn truetype_page(content: &str) -> Result<Scene, Error> {
    let cmaps = [(3, 1, format6(0x41, &[1, 2]))];
    page(
        content,
        "<< /Type /Font /Subtype /TrueType /BaseFont /T /FirstChar 65 /Widths [1000 500] \
         /Encoding /WinAnsiEncoding /FontDescriptor 6 0 R >>",
        &[
            b"<< /Type /FontDescriptor /FontName /T /Flags 32 /FontFile2 7 0 R >>".to_vec(),
            stream("", &truetype(&cmaps)),
        ],
    )
}

#[test]
fn simple_font_widths_missing_glyphs_and_render_modes() {
    // `Z` no está en la fuente: avanza `MissingWidth` (0) sin pintar.
    let scene = truetype_page("BT /F 10 Tf 10 20 Td (AZB) Tj ET").unwrap();
    let boxes = fills(&scene);
    assert_eq!(boxes.len(), 2);
    assert_box(boxes[0], [11.0, 20.0, 13.0, 23.0]);
    assert_box(boxes[1], [20.0, 20.0, 25.0, 21.0]);

    let expected = [
        (1, 0),
        (0, 1),
        (1, 1),
        (0, 0),
        (1, 0),
        (0, 1),
        (1, 1),
        (0, 0),
    ];
    for (mode, (filled, stroked)) in expected.into_iter().enumerate() {
        let content = format!("BT /F 10 Tf {mode} Tr (A) Tj ET 0 0 50 50 re f");
        let scene = truetype_page(&content).unwrap();
        let ops = &scene.nodes[0].ops;
        let count = |stroke: bool| {
            let wanted = ops.iter().filter(|op| match op {
                Op::Fill { .. } => !stroke,
                Op::Stroke { .. } => stroke,
                _ => false,
            });
            wanted.count()
        };
        assert_eq!(
            (count(false), count(true)),
            (filled + 1, stroked),
            "Tr {mode}"
        );
        assert_eq!(scene.clips.len(), usize::from(mode >= 4), "Tr {mode}");
    }
}

#[test]
fn composite_truetype_widths_gid_map_and_vertical() {
    let map = [0u8, 0, 0, 2, 0, 1];
    let extra = |gid_map: &str| {
        [
            format!(
                "<< /Type /Font /Subtype /CIDFontType2 /BaseFont /T /DW 2000 \
                 /W [1 [1000] 2 3 500] /FontDescriptor 7 0 R {gid_map} >>"
            )
            .into_bytes(),
            b"<< /Type /FontDescriptor /FontName /T /Flags 4 /FontFile2 8 0 R >>".to_vec(),
            stream("", &truetype(&[])),
            stream("", &map),
        ]
    };
    let font = |encoding: &str| {
        format!(
            "<< /Type /Font /Subtype /Type0 /BaseFont /T /Encoding /{encoding} \
             /DescendantFonts [6 0 R] >>"
        )
    };
    // CID 1 → glifo 2 y CID 2 → glifo 1 según el mapa.
    let content = "BT /F 10 Tf 10 50 Td <00010002> Tj ET";
    let scene = page(content, &font("Identity-H"), &extra("/CIDToGIDMap 9 0 R")).unwrap();
    let boxes = fills(&scene);
    assert_box(boxes[0], [10.0, 50.0, 15.0, 51.0]);
    assert_box(boxes[1], [21.0, 50.0, 23.0, 53.0]);
    // En vertical el origen baja un em (DW2) y el glifo se centra.
    let scene = page(content, &font("Identity-V"), &extra("")).unwrap();
    let boxes = fills(&scene);
    assert_box(boxes[0], [6.0, 41.2, 8.0, 44.2]);
    assert_box(boxes[1], [7.5, 31.2, 12.5, 32.2]);
}

#[test]
fn a_cid_font_without_program_is_drawn_by_character() {
    let descendant = |ordering: &str| {
        format!(
            "<< /Type /Font /Subtype /CIDFontType2 /BaseFont /Arial /DW 1000 /W [65 [2000]] \
             /CIDSystemInfo << /Registry (Adobe) /Ordering ({ordering}) /Supplement 0 >> >>"
        )
        .into_bytes()
    };
    let font = |encoding: &str, to_unicode: &str| {
        format!(
            "<< /Type /Font /Subtype /Type0 /BaseFont /Arial /Encoding /{encoding} \
             {to_unicode} /DescendantFonts [6 0 R] >>"
        )
    };
    let text = "BT /F 10 Tf 10 50 Td <00410041> Tj ET";
    let widths = |scene: &Scene| fills(scene).iter().map(|b| b.x0()).collect::<Vec<_>>();
    // Con `ToUnicode` identidad, el código es el carácter; `W` manda en el avance.
    let identity = font("Identity-H", "/ToUnicode /Identity-H");
    let scene = page(text, &identity, &[descendant("Identity")]).unwrap();
    let at = widths(&scene);
    assert!((at[1] - at[0] - 20.0).abs() < 1e-6, "{at:?}");
    // Con un CMap de Unicode no hace falta `ToUnicode`.
    let unicode = font("UniJIS-UCS2-H", "");
    let scene = page(text, &unicode, &[descendant("Japan1")]).unwrap();
    assert_eq!(fills(&scene).len(), 2);
    // Sin forma de saber qué dice, queda el hueco y la página lo avisa.
    let blind = font("Identity-H", "");
    let scene = page(text, &blind, &[descendant("Identity")]).unwrap();
    assert!(fills(&scene).is_empty());
    assert_eq!(
        scene.warnings(),
        ["2 caracteres sin letra que dibujar: fuentes Arial"]
    );
    // Un espacio no es texto perdido.
    let space = page(
        "BT /F 10 Tf <0020> Tj ET",
        &identity,
        &[descendant("Identity")],
    );
    assert!(space.unwrap().warnings().is_empty());
}

#[test]
fn lost_text_survives_the_parallel_path() {
    let font = "<< /Type /Font /Subtype /Type0 /BaseFont /Arial /Encoding /Identity-H \
                /DescendantFonts [6 0 R] >>";
    let descendant = b"<< /Type /Font /Subtype /CIDFontType2 /BaseFont /Arial >>".to_vec();
    let text = "BT /F 10 Tf 10 50 Td <0041> Tj ET\n".repeat(400);
    let doc = page_document(&text, font, &[descendant]).unwrap();
    let tree = PageTree::open(&doc).unwrap();
    let page = tree.page(&doc, 1).unwrap();
    let options = ParallelOptions {
        threads: 4,
        chunk_bytes: 512,
    };
    let scene = build_scene_with_options(&doc, &page, options).unwrap();
    assert_eq!(scene.lost_text.chars, 400);
}

/// Contornos rellenos de la página.
fn outlines(scene: &Scene) -> Vec<Vec<Point>> {
    let ops = scene.nodes[0].ops.iter();
    ops.filter_map(|op| match op {
        Op::Fill { path, .. } => Some(scene.paths.get(*path)?.points.to_vec()),
        _ => None,
    })
    .collect()
}

#[test]
fn a_code_with_several_letters_draws_them_all() {
    let drawn = |text: &str| {
        let cmap = format!("1 beginbfchar <0001> <{text}> endbfchar");
        let descendant = b"<< /Type /Font /Subtype /CIDFontType2 /BaseFont /Arial >>".to_vec();
        let font = "<< /Type /Font /Subtype /Type0 /BaseFont /Arial /Encoding /Identity-H \
                    /ToUnicode 7 0 R /DescendantFonts [6 0 R] >>";
        let extra = [descendant, stream("", cmap.as_bytes())];
        let scene = page("BT /F 10 Tf 10 50 Td <0001> Tj ET", font, &extra).unwrap();
        outlines(&scene).remove(0)
    };
    // `fi` tiene ligadura en la fuente incluida; `ff`, no.
    assert_eq!(drawn("00660069"), drawn("FB01"));
    let (one, two) = (drawn("0066"), drawn("00660066"));
    assert_eq!(two.len(), 2 * one.len());
    let right = |points: &[Point]| points.iter().fold(0.0f64, |m, p| m.max(p.x));
    // Las dos caben en la anchura del código, un em.
    assert!(right(&two) > right(&two[..one.len()]) && right(&two) <= 1.01);
}

#[test]
fn an_embedded_cid_font_chooses_by_cid_with_a_predefined_cmap() {
    let map = [0u8, 0, 0, 0, 0, 0, 0, 0, 0, 2];
    let program = truetype(&[(3, 1, format4(0x23, 1))]);
    let drawn = |encoding: &str, gid_map: &str, code: &str| {
        let font = format!(
            "<< /Type /Font /Subtype /Type0 /BaseFont /T /Encoding /{encoding} \
             /ToUnicode 10 0 R /DescendantFonts [6 0 R] >>"
        );
        let extra = [
            format!(
                "<< /Type /Font /Subtype /CIDFontType2 /BaseFont /T \
                 /FontDescriptor 7 0 R {gid_map} >>"
            )
            .into_bytes(),
            b"<< /Type /FontDescriptor /FontName /T /Flags 4 /FontFile2 8 0 R >>".to_vec(),
            stream("", &program),
            stream("", &map),
            // Miente: dice `%`, que la fuente no tiene.
            stream("", b"1 beginbfchar <23> <0025> endbfchar"),
        ];
        let content = format!("BT /F 100 Tf 10 10 Td <{code}> Tj ET");
        outlines(&page(&content, &font, &extra).unwrap())
    };
    // `#` es el CID 4 en 90msp: con `CIDToGIDMap` manda el mapa (glifo 2).
    let by_map = drawn("90msp-RKSJ-H", "/CIDToGIDMap 9 0 R", "23");
    assert_eq!(by_map, drawn("Identity-H", "/CIDToGIDMap 9 0 R", "0004"));
    // Sin él, la `cmap` con el carácter del CMap, antes que el `ToUnicode`.
    let by_cmap = drawn("90msp-RKSJ-H", "", "23");
    assert_eq!(by_cmap, drawn("Identity-H", "", "0001"));
    assert_ne!(by_map, by_cmap);
}

#[test]
fn a_cid_cff_without_cmap_is_drawn_by_japan1_cid() {
    let font = |encoding: &str| {
        format!(
            "<< /Type /Font /Subtype /Type0 /BaseFont /F /Encoding /{encoding} \
             /DescendantFonts [6 0 R] >>"
        )
    };
    let extra = [
        b"<< /Type /Font /Subtype /CIDFontType0 /BaseFont /F /FontDescriptor 7 0 R >>".to_vec(),
        b"<< /Type /FontDescriptor /FontName /F /Flags 4 /FontFile3 8 0 R >>".to_vec(),
        stream("", &cid_cff(0)),
    ];
    // `&` es el CID 7 en 90msp, el único glifo con trazo de la fuente.
    let scene = page(
        "BT /F 100 Tf 10 10 Td <26> Tj ET",
        &font("90msp-RKSJ-H"),
        &extra,
    )
    .unwrap();
    let identity = page(
        "BT /F 100 Tf 10 10 Td <0007> Tj ET",
        &font("Identity-H"),
        &extra,
    );
    assert_eq!(outlines(&scene), outlines(&identity.unwrap()));
    assert_eq!(outlines(&scene).len(), 1);
    // Sin CID calculable ni `cmap`, no se adivina.
    let chinese = page("BT /F 100 Tf <0026> Tj ET", &font("UniGB-UCS2-H"), &extra);
    assert!(matches!(chinese, Err(Error::Unsupported(_))));
}

#[test]
fn a_symbolic_truetype_shows_notdef_except_for_the_space() {
    let load = |rest: &str| {
        let font = format!(
            "<< /Type /Font /Subtype /TrueType /BaseFont /T /FontDescriptor 6 0 R {rest} >>"
        );
        let extra = [
            b"<< /Type /FontDescriptor /FontName /T /Flags 4 /FontFile2 7 0 R >>".to_vec(),
            stream("", &truetype(&[(3, 0, format6(0xf041, &[2]))])),
            stream("", b"1 beginbfchar <20> <0020> endbfchar"),
            stream("", b"1 beginbfchar <20> <00E4> endbfchar"),
        ];
        let doc = page_document("", &font, &extra).unwrap();
        let reference = Obj::Ref(ObjRef { num: 5, r#gen: 0 });
        let font = crate::content::resources::parse_font(&doc, &reference).unwrap();
        font.embedded.unwrap()
    };
    let font = load("");
    assert_eq!(font.show(b"A").glyph, Some(2));
    assert_eq!(font.show(b"z").glyph, Some(0));
    // Sin nada que diga qué es, el 32 es un código cualquiera.
    assert_eq!(font.show(b" ").glyph, Some(0));
    assert_eq!(load("/ToUnicode 9 0 R").show(b" ").glyph, Some(0));
    for space in [
        "/ToUnicode 8 0 R",
        "/Encoding /WinAnsiEncoding",
        "/Encoding << /Differences [32 /space] >>",
    ] {
        assert_eq!(load(space).show(b" ").glyph, None, "{space}");
    }
}

#[test]
fn a_name_that_says_nothing_is_looked_up_by_its_text() {
    // `/g2` no está en la lista de Adobe ni hay `post`: el ToUnicode dice que
    // el código 0x41 es la «B», que la `cmap` tiene en el glifo 2. Por código
    // saldría el 1.
    let glyph = |rest: &str| {
        let font = format!(
            "<< /Type /Font /Subtype /TrueType /BaseFont /T /FontDescriptor 6 0 R \
             /Encoding << /Differences [65 /g2] >> {rest} >>"
        );
        let cmap = format6(0x41, &[1, 2]);
        let extra = [
            b"<< /Type /FontDescriptor /FontName /T /Flags 32 /FontFile2 7 0 R >>".to_vec(),
            stream("", &truetype(&[(3, 1, cmap)])),
            stream("", b"1 beginbfchar <41> <0042> endbfchar"),
        ];
        let doc = page_document("", &font, &extra).unwrap();
        let reference = Obj::Ref(ObjRef { num: 5, r#gen: 0 });
        let font = crate::content::resources::parse_font(&doc, &reference).unwrap();
        font.embedded.unwrap().show(b"A").glyph
    };
    assert_eq!(glyph(""), Some(1));
    assert_eq!(glyph("/ToUnicode 8 0 R"), Some(2));
}

#[test]
fn a_damaged_program_leaves_the_substitute() {
    let extra = [
        b"<< /Type /FontDescriptor /FontName /Arial /Flags 32 /FontFile2 7 0 R >>".to_vec(),
        stream("", b"\0\x01\0\0 basura"),
    ];
    let font = "<< /Type /Font /Subtype /TrueType /BaseFont /Arial /FontDescriptor 6 0 R >>";
    let scene = page("BT /F 10 Tf 10 50 Td (A) Tj ET", font, &extra).unwrap();
    assert!(!scene.nodes[0].ops.is_empty());
}

#[test]
fn simple_type1_and_cff_programs_in_a_page() {
    let mut square = t2_square(0, 0);
    square.push(O(ENDCHAR));
    let programs = [
        type1(&[("A", t1_square(0))], &[], 4, false),
        cff(&[t2(&[O(ENDCHAR)]), t2(&square)], &[34], &[], &[]),
    ];
    for program in programs {
        let extra = [
            b"<< /Type /FontDescriptor /FontName /P /Flags 32 /FontFile3 7 0 R >>".to_vec(),
            stream("", &program),
        ];
        let font = "<< /Type /Font /Subtype /Type1 /BaseFont /P /FontDescriptor 6 0 R \
                    /Encoding << /Differences [1 /A] >> >>";
        let scene = page("BT /F 100 Tf 10 10 Td <0101> Tj ET", font, &extra).unwrap();
        let boxes = fills(&scene);
        assert_eq!(boxes.len(), 2);
        assert_box(boxes[0], [10.0, 10.0, 20.0, 20.0]);
        assert!(boxes[1].x0() >= 10.0);
    }
}

fn type3_page(content: &str, proc_body: &str, resources: &str) -> Result<Scene, Error> {
    let font = format!(
        "<< /Type /Font /Subtype /Type3 /FontBBox [0 0 10 10] /FontMatrix [0.1 0 0 0.1 0 0] \
         /CharProcs << /sq 6 0 R >> /Encoding << /Differences [65 /sq] >> \
         /FirstChar 65 /Widths [10] {resources} >>"
    );
    page(content, &font, &[stream("", proc_body.as_bytes())])
}

#[test]
fn type3_procedures_colors_and_recursion() {
    let content = "BT /F 10 Tf 10 10 Td (AA) Tj ET";
    let colored = "10 0 d0 1 0 0 rg 0 0 10 10 re f";
    let scene = type3_page(content, colored, "/Resources << >>").unwrap();
    let children = |s: &Scene| {
        let ops = s.nodes[0].ops.iter();
        ops.filter(|op| matches!(op, Op::Child { .. })).count()
    };
    assert_eq!(children(&scene), 2);
    assert!(
        scene
            .paints
            .contains(&crate::scene::Paint::Rgb([1.0, 0.0, 0.0]))
    );
    // Con `d1` el color propio se ignora; sin recursos, se heredan.
    let uncolored = "10 0 0 0 10 10 d1 1 0 0 rg 0 0 10 10 re f";
    let scene = type3_page(content, uncolored, "").unwrap();
    assert!(
        !scene
            .paints
            .contains(&crate::scene::Paint::Rgb([1.0, 0.0, 0.0]))
    );
    // Un modo de recorte no alcanza a Type 3.
    let scene = type3_page("BT /F 10 Tf 4 Tr (A) Tj ET", colored, "").unwrap();
    assert!(scene.clips.iter().all(|c| c.parent.is_none()));
    assert_eq!(children(&scene), 1);
    let looping = "10 0 d0 BT /F 1 Tf (A) Tj ET";
    assert!(type3_page(content, looping, "").is_err());
}

/// CFF con CID: el glifo 1 es el CID 7 y usa la segunda entrada de `FDArray`,
/// con sus propias subrutinas locales.
fn cid_cff(select_format: u8) -> Vec<u8> {
    let head = vec![1, 0, 4, 4];
    let names = index(&[b"F".to_vec()]);
    let strings = index(&[]);
    let gsubrs = index(&[]);
    let glyph = t2(&[N(-107), O(10), O(ENDCHAR)]);
    let charstrings = index(&[t2(&[O(ENDCHAR)]), glyph]);
    let mut square = t2_square(100, 0);
    square.push(O(11));
    let charset = vec![0, 0, 7];
    let select = match select_format {
        0 => vec![0, 0, 1],
        _ => vec![3, 0, 2, 0, 0, 0, 0, 1, 1, 0, 2],
    };
    let mut private = Vec::new();
    dict_entry(&mut private, &[6], &[19]);
    let local = index(&[t2(&square)]);
    let top_len = index(&[vec![0; 43]]).len();
    let at_charstrings = head.len() + names.len() + top_len + strings.len() + gsubrs.len();
    let at_charset = at_charstrings + charstrings.len();
    let at_select = at_charset + charset.len();
    let at_private = at_select + select.len();
    let at_array = at_private + private.len() + local.len();
    let mut second = Vec::new();
    dict_entry(&mut second, &[private.len(), at_private], &[18]);
    let array = index(&[Vec::new(), second]);
    let mut top = Vec::new();
    dict_entry(&mut top, &[0, 0, 0], &[12, 30]);
    dict_entry(&mut top, &[at_charset], &[15]);
    dict_entry(&mut top, &[at_charstrings], &[17]);
    dict_entry(&mut top, &[at_array], &[12, 36]);
    dict_entry(&mut top, &[at_select], &[12, 37]);
    let top = index(&[top]);
    [
        head,
        names,
        top,
        strings,
        gsubrs,
        charstrings,
        charset,
        select,
        private,
        local,
        array,
    ]
    .concat()
}

#[test]
fn cid_keyed_cff_opentype_and_embedded_cmap() {
    for format in [0, 3] {
        let font = CffFont::parse(cid_cff(format)).unwrap();
        assert_eq!(font.gid_for_cid(7), Some(1));
        assert_eq!(font.gid_for_cid(1), None);
        let out = run_cff(cid_cff(format), 1).unwrap();
        assert_box(bbox_of(&out.path), [0.1, 0.0, 0.2, 0.1]);
    }
    let mut otto = sfnt(&[(b"CFF ", cid_cff(0))]);
    otto[..4].copy_from_slice(b"OTTO");
    let cmap = b"1 begincodespacerange <00> <FF> endcodespacerange\n\
        1 begincidchar <41> 7 endcidchar";
    let extra = [
        b"<< /Type /Font /Subtype /CIDFontType0 /BaseFont /C /FontDescriptor 7 0 R >>".to_vec(),
        b"<< /Type /FontDescriptor /FontName /C /Flags 4 /FontFile3 8 0 R >>".to_vec(),
        stream("/Subtype /OpenType", &otto),
        stream("", cmap),
    ];
    let font = "<< /Type /Font /Subtype /Type0 /BaseFont /C /Encoding 9 0 R \
                /DescendantFonts [6 0 R] >>";
    let scene = page("BT /F 100 Tf 10 10 Td (AB) Tj ET", font, &extra).unwrap();
    let boxes = fills(&scene);
    assert_eq!(boxes.len(), 1);
    assert_box(boxes[0], [20.0, 10.0, 30.0, 20.0]);
    for cut in 0..otto.len() {
        probe(otto[..cut].to_vec());
    }
}

#[test]
fn cmap_format_twelve() {
    let mut sub = words(&[12, 0]);
    [40, 0, 2, 0x41, 0x42, 1, 0x1f600, 0x1f600, 3]
        .iter()
        .for_each(|&v| be32(&mut sub, v));
    let font = TrueTypeFont::parse(truetype(&[(3, 10, sub)])).unwrap();
    let unicode = font.cmaps.unicode.as_ref().unwrap();
    assert_eq!(unicode.get(&0x42), Some(&2));
    assert_eq!(unicode.get(&0x1f600), Some(&3));
}
