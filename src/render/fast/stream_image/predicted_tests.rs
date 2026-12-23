//! La imagen con predictor que la lectura entera rechazaría se dibuja como la
//! misma sin él. El tope se baja para no reservar gigas.

use super::{materialize_exact, materialize_within};
use crate::content::resources::{ImageInput, flate_range, large_predicted};
use crate::document::Document;
use crate::geom::Matrix;
use crate::render::{self, Mode, Options};
use crate::scene::{ImageData, ImageSource, Op, Scene, State};
use crate::source::Source;
use crate::syntax::{Obj, ObjRef};
use crate::view::View;

const SIDE: u32 = 90;
const BYTES: u64 = (SIDE * SIDE * 3) as u64;

fn pixels() -> Vec<u8> {
    (0..BYTES as u32)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 21) as u8)
        .collect()
}

/// Las filas con el filtro `Up`, `Sub` o ninguno.
fn filtered(data: &[u8]) -> Vec<u8> {
    let row = SIDE as usize * 3;
    let mut out = Vec::new();
    for (y, line) in data.chunks(row).enumerate() {
        let tag = [2, 1, 0][y % 3];
        out.push(tag);
        for (x, &byte) in line.iter().enumerate() {
            let guess = match tag {
                2 if y > 0 => data[(y - 1) * row + x],
                1 if x >= 3 => line[x - 3],
                _ => 0,
            };
            out.push(byte.wrapping_sub(guess));
        }
    }
    out
}

fn zlib_stored(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x78, 0x01, 1];
    let len = data.len() as u16;
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&(!len).to_le_bytes());
    out.extend_from_slice(data);
    out.extend_from_slice(&crate::flate::adler32_update(1, data).to_be_bytes());
    out
}

/// PDF cuyo objeto 4 es la imagen; con `encrypted`, cifrado con RC4 (V2 R3 y
/// contraseña vacía).
fn pdf(stream: &[u8], encrypted: bool) -> Vec<u8> {
    let mut image = format!(
        "<< /Type /XObject /Subtype /Image /Width {SIDE} /Height {SIDE} /ColorSpace /DeviceRGB \
         /BitsPerComponent 8 /Filter /FlateDecode /DecodeParms << /Predictor 15 /Colors 3 \
         /Columns {SIDE} >> /Length {} >>\nstream\n",
        stream.len()
    )
    .into_bytes();
    image.extend_from_slice(stream);
    image.extend_from_slice(b"\nendstream");
    let encrypt = "<< /Filter /Standard /V 2 /R 3 /P -44 /O <5aa76885b2e53967c3801bb1f410212158fb76648cfa30dc728b5e1b1a5cfd7b> /U <2bf36702ba5e5c06fbf2c9098bdf2b5d00000000000000000000000000000000> /Length 56 >>";
    let objects: [Vec<u8>; 6] = [
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [] /Count 0 >>".to_vec(),
        b"null".to_vec(),
        image,
        b"null".to_vec(),
        encrypt.as_bytes().to_vec(),
    ];
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (i, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend(format!("{} 0 obj\n", i + 1).into_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    out.extend_from_slice(b"xref\n0 7\n0000000000 65535 f \n");
    for offset in offsets {
        out.extend(format!("{offset:010} 00000 n \n").into_bytes());
    }
    let id = "49ab52b5e611c5dc2d787bc504fa748e";
    let encrypted = if encrypted {
        format!("/Encrypt 6 0 R /ID [<{id}><{id}>]")
    } else {
        String::new()
    };
    out.extend(
        format!("trailer\n<< /Size 7 /Root 1 0 R {encrypted} >>\nstartxref\n{xref}\n%%EOF\n")
            .into_bytes(),
    );
    out
}

/// La imagen del documento, leída por `large_predicted` con ese tope.
fn lazy(doc: &Document, limit: u64) -> Option<ImageData> {
    let Obj::Stream(stream) = doc.resolve(ObjRef { num: 4, r#gen: 0 }).unwrap() else {
        panic!("sin imagen");
    };
    let input = ImageInput::Stream(&stream);
    let found = large_predicted(doc, &stream.dict, &input, (SIDE, SIDE), limit).unwrap();
    found.map(|(stream, predictor)| flate_range(doc, stream, Some(predictor)).unwrap())
}

fn predicted() -> ImageData {
    let doc = Document::from_bytes(pdf(&zlib_stored(&filtered(&pixels())), false)).unwrap();
    lazy(&doc, BYTES - 1).unwrap()
}

fn plain() -> ImageData {
    let z = zlib_stored(&pixels());
    ImageData::Flate {
        range: 0..z.len(),
        source: Source::from(z),
        predictor: None,
        cut: Default::default(),
    }
}

/// La misma imagen dos veces, girada.
fn scene(data: ImageData) -> Scene {
    let mut scene = Scene::new();
    let image = scene.add_image(ImageSource {
        width: SIDE,
        height: SIDE,
        interpolate: false,
        data,
    });
    let state = scene.add_state(State::default());
    for (x, y) in [(20.0, 5.0), (50.0, 30.0)] {
        let turned = Matrix::new(30.0, 14.0, -14.0, 30.0, x, y);
        let to_node = scene.add_matrix(turned);
        let root = scene.root;
        scene.nodes[root.index()].ops.push(Op::Image {
            image,
            to_node,
            state,
        });
    }
    scene
}

fn view() -> View {
    View {
        width: 80,
        height: 80,
        page_to_pixel: Matrix::identity(),
    }
}

fn draw(scene: &Scene, mode: Mode) -> Vec<u8> {
    render::render(scene, &view(), &Options { mode })
        .unwrap()
        .rgb
}

fn rgb(scene: &Scene) -> &[u8] {
    scene.images[0].decoded().unwrap().0
}

#[test]
fn solo_se_desvia_lo_que_la_lectura_entera_rechaza() {
    let doc = Document::from_bytes(pdf(&zlib_stored(&filtered(&pixels())), false)).unwrap();
    assert!(lazy(&doc, BYTES).is_none());
    assert!(lazy(&doc, BYTES - 1).is_some());
}

#[test]
fn cifrada() {
    let z = zlib_stored(&filtered(&pixels()));
    // RC4 cifra y descifra igual: descifrar el texto llano da el cifrado.
    let doc = Document::from_bytes(pdf(&z, true)).unwrap();
    let Obj::Stream(stream) = doc.resolve(ObjRef { num: 4, r#gen: 0 }).unwrap() else {
        panic!("sin imagen");
    };
    let cipher = doc.raw_stream(&stream).unwrap().to_vec();
    assert_ne!(cipher, z);
    let doc = Document::from_bytes(pdf(&cipher, true)).unwrap();
    assert!(doc.is_encrypted());
    let decoded = materialize_exact(&scene(lazy(&doc, 0).unwrap()))
        .unwrap()
        .unwrap();
    assert!(rgb(&decoded) == pixels());
}

#[test]
fn exacto() {
    let mode = Mode::Exact {
        samples: 2,
        seed: 7,
    };
    let got = draw(&scene(predicted()), mode);
    assert!(got == draw(&scene(plain()), mode));
    assert!(got.iter().any(|&v| v != 255));
}

#[test]
fn girada_y_usada_dos_veces() {
    assert!(draw(&scene(predicted()), Mode::Fast) == draw(&scene(plain()), Mode::Fast));
    // Por encima del tope de memoria, las dos se reducen igual.
    for limit in [BYTES, BYTES - 1] {
        let reduced = |data| {
            materialize_within(&scene(data), &view(), limit)
                .unwrap()
                .unwrap()
        };
        let (a, b) = (reduced(predicted()), reduced(plain()));
        assert_eq!(a.images[0].width, b.images[0].width);
        assert!(rgb(&a) == rgb(&b), "tope {limit}");
    }
}
