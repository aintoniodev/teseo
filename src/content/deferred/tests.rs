pub(crate) use crate::content::images::tests::{file, stream};
use crate::content::{ParallelOptions, build_scene, build_scene_for, build_scene_with_options_for};
use crate::document::Document;
use crate::pages::PageTree;
use crate::scene::{ImageData, Scene};
use crate::view::View;

/// Flate con bloques sin comprimir: basta para probar lo que lee.
pub(crate) fn zlib(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x78, 0x01];
    let mut chunks = data.chunks(65535).peekable();
    while let Some(chunk) = chunks.next() {
        out.push(u8::from(chunks.peek().is_none()));
        let len = chunk.len() as u16;
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(chunk);
    }
    let sum = crate::flate::adler32_update(1, data);
    out.extend_from_slice(&sum.to_be_bytes());
    out
}

fn image(width: usize, height: usize, rest: &str, data: &[u8]) -> Vec<u8> {
    let dict = format!(
        "/Type /XObject /Subtype /Image /Width {width} /Height {height} \
         /Filter /FlateDecode {rest}"
    );
    stream(&dict, &zlib(data))
}

/// Gris de un bit: seis veces menos datos que en memoria como RGB.
fn bilevel(side: usize) -> Vec<u8> {
    let data = vec![0x55u8; side.div_ceil(8) * side];
    image(
        side,
        side,
        "/BitsPerComponent 1 /ColorSpace /DeviceGray",
        &data,
    )
}

/// La página de 100 puntos con las imágenes en los objetos 5, 6…
fn pdf(content: &str, count: usize, extras: &[Vec<u8>]) -> Document {
    let names: String = (0..count)
        .map(|i| format!("/I{i} {} 0 R ", i + 5))
        .collect();
    let resources = format!("<< /XObject << {names}>> >>");
    Document::from_bytes(file("", content.as_bytes(), &resources, extras)).unwrap()
}

/// La página a 1000 px: diez píxeles por punto.
fn scene(doc: &Document) -> Scene {
    scene_at(doc, 1000)
}

fn scene_at(doc: &Document, side: u32) -> Scene {
    let page = PageTree::open(doc).unwrap().page(doc, 1).unwrap();
    build_scene_for(doc, &page, &View::new(&page, side)).unwrap()
}

fn sizes(scene: &Scene) -> Vec<u32> {
    scene.images.iter().map(|i| i.width).collect()
}

fn draw(name: usize, side: u32, x: u32) -> String {
    format!("q {side} 0 0 {side} {x} 0 cm /I{name} Do Q\n")
}

#[test]
fn exact_scenes_keep_every_sample() {
    let doc = pdf(&draw(0, 100, 0), 1, &[bilevel(8000)]);
    let page = PageTree::open(&doc).unwrap().page(&doc, 1).unwrap();
    assert_eq!(sizes(&build_scene(&doc, &page).unwrap()), [8000]);
}

#[test]
fn the_order_does_not_change_the_size() {
    let content = draw(0, 30, 0) + &draw(1, 30, 30) + &draw(2, 30, 60);
    let extras = [bilevel(6000), bilevel(6000), bilevel(6000)];
    let sizes = sizes(&scene(&pdf(&content, 3, &extras)));
    assert_eq!(sizes, [sizes[0]; 3]);
}

/// Un trozo aceptado parte en dos los que se rehacen: cada uno empezaba de
/// cero su cuenta.
#[test]
fn threads_do_not_change_the_sizes() {
    let content = draw(0, 30, 0) + &draw(1, 30, 30) + &"0 0 1 1 re f\n".repeat(40);
    let content = content + &draw(2, 30, 60);
    let extras = [bilevel(6000), bilevel(6000), bilevel(6000)];
    let doc = pdf(&content, 3, &extras);
    let page = PageTree::open(&doc).unwrap().page(&doc, 1).unwrap();
    let serial = sizes(&scene(&doc));
    for threads in [1, 2, 3, 10] {
        let options = ParallelOptions {
            chunk_bytes: 128,
            threads,
        };
        let view = View::new(&page, 1000);
        let scene = build_scene_with_options_for(&doc, &page, options, &view).unwrap();
        assert_eq!(sizes(&scene), serial, "{threads}");
    }
}

fn masked(scene: &Scene, index: usize) -> (&[u8], &[u8]) {
    let ImageData::Masked { rgb, alpha } = &scene.images[index].data else {
        panic!("sin máscara");
    };
    (rgb, &alpha.data)
}

/// Magenta por clave en la mitad de los píxeles y verde en el resto: al reducir,
/// lo que queda es verde, no gris.
#[test]
fn a_keyed_color_does_not_bleed_into_its_neighbours() {
    const SIDE: usize = 7000;
    let data: Vec<u8> = (0..SIDE * SIDE)
        .flat_map(|i| {
            if (i % SIDE + i / SIDE) % 2 == 0 {
                [255, 0, 255]
            } else {
                [0, 255, 0]
            }
        })
        .collect();
    let rest = "/BitsPerComponent 8 /ColorSpace /DeviceRGB /Mask [255 255 0 0 255 255]";
    let extras = [image(SIDE, SIDE, rest, &data), bilevel(8000), bilevel(8000)];
    let content = draw(0, 100, 0) + &draw(1, 100, 1) + &draw(2, 100, 2);
    let scene = scene(&pdf(&content, 3, &extras));
    assert!(scene.images[0].width < SIDE as u32);
    let (rgb, alpha) = masked(&scene, 0);
    let middle = alpha.len() / 2 + scene.images[0].width as usize / 2;
    assert!((60..200).contains(&alpha[middle]), "{}", alpha[middle]);
    assert_eq!(rgb[middle * 3..middle * 3 + 3], [0, 255, 0]);
}

/// Lo mismo con `/SMask`: el negro escondido no oscurece el blanco visible.
#[test]
fn hidden_colors_do_not_bleed_through_a_soft_mask() {
    const SIDE: usize = 7000;
    let checker: Vec<u8> = (0..SIDE * SIDE)
        .map(|i| {
            if (i % SIDE + i / SIDE) % 2 == 0 {
                0
            } else {
                255
            }
        })
        .collect();
    let gray = "/BitsPerComponent 8 /ColorSpace /DeviceGray";
    let extras = [
        image(SIDE, SIDE, &format!("{gray} /SMask 6 0 R"), &checker),
        image(SIDE, SIDE, gray, &checker),
        bilevel(8000),
        bilevel(8000),
    ];
    let content = draw(0, 100, 0) + &draw(2, 100, 1) + &draw(3, 100, 2);
    let scene = scene(&pdf(&content, 4, &extras));
    assert!(scene.images[0].width < SIDE as u32);
    let (rgb, alpha) = masked(&scene, 0);
    let middle = alpha.len() / 2 + scene.images[0].width as usize / 2;
    assert!(rgb[middle * 3] > 250, "{}", rgb[middle * 3]);
}

/// Un tramado de un píxel, reducido, sigue siendo un tramado y no negro.
#[test]
fn a_halved_dither_stays_half_painted() {
    let doc = Document::from_bytes(file("", b"", "<< >>", &[])).unwrap();
    let mut dict = crate::syntax::Dict::new();
    for key in [&b"Width"[..], b"Height"] {
        dict.insert(key, crate::syntax::Obj::Int(512));
    }
    let samples: Vec<u8> = (0..512)
        .flat_map(|y| [if y % 2 == 0 { 0x55u8 } else { 0xaa }; 64])
        .collect();
    let (_, rects) =
        crate::content::stencil::path(&doc, &dict, &samples, Some((1 << 21, (30.0, 30.0))))
            .unwrap();
    assert!(rects > 1000, "{rects}");
}

/// Cien imágenes Flate de 1000 px dibujadas a 1000 px no pierden ninguno.
#[test]
fn many_lazy_photos_keep_their_pixels() {
    let data = zlib(&vec![90u8; 1000 * 1000 * 3]);
    let source = crate::source::Source::from(data.clone());
    let mut scene = Scene::new();
    let state = scene.add_state(crate::scene::State::default());
    for i in 0..100 {
        // Cada una en su sitio: ninguna tapa a otra.
        let place = crate::geom::Matrix::new(100.0, 0.0, 0.0, 100.0, f64::from(i) * 0.01, 0.0);
        let to_node = scene.add_matrix(place);
        let image = scene.add_image(crate::scene::ImageSource {
            width: 1000,
            height: 1000,
            interpolate: false,
            data: ImageData::Flate {
                source: source.clone(),
                range: 0..data.len(),
            },
        });
        scene.nodes[0].ops.push(crate::scene::Op::Image {
            image,
            to_node,
            state,
        });
    }
    let view = View {
        width: 1000,
        height: 1000,
        page_to_pixel: crate::geom::Matrix::new(10.0, 0.0, 0.0, -10.0, 0.0, 1000.0),
    };
    let ready = crate::render::fast::stream_image::materialize(&scene, &view)
        .unwrap()
        .unwrap();
    assert_eq!(sizes(&ready), [1000; 100]);
}

/// Lo que se repite a mayor tamaño manda, esté antes o después.
#[test]
fn the_largest_use_sets_the_size() {
    let extras = [bilevel(8000), bilevel(8000)];
    let content = draw(0, 100, 0) + &draw(1, 20, 0) + &draw(0, 20, 30);
    let small_last = sizes(&scene(&pdf(&content, 2, &extras)));
    let content = draw(1, 20, 0) + &draw(0, 20, 30) + &draw(0, 100, 0);
    let mut small_first = sizes(&scene(&pdf(&content, 2, &extras)));
    small_first.reverse();
    assert_eq!(small_last, small_first);
    assert!(
        small_last[0] >= 2000 && small_last[1] >= 400,
        "{small_last:?}"
    );
    assert!(small_last[0] > small_last[1], "{small_last:?}");
}

/// A más escala, más detalle: la escena es de la vista con que se construye.
#[test]
fn a_larger_view_keeps_more_detail() {
    let doc = pdf(&draw(0, 100, 0), 1, &[bilevel(8000)]);
    let widths = |side| scene_at(&doc, side).images[0].width;
    assert!(widths(1000) >= 2000);
    assert_eq!(widths(4000), 8000);
}

/// Dentro de un formulario escalado cuenta el tamaño final.
#[test]
fn forms_scale_the_drawn_size() {
    let form = stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 1 1] /Matrix [100 0 0 100 0 0] \
         /Resources << /XObject << /A 6 0 R >> >>",
        b"/A Do",
    );
    let doc = pdf("/I0 Do", 1, &[form, bilevel(10_000)]);
    let width = scene(&doc).images[0].width;
    assert!((2000..10_000).contains(&width), "{width}");
}

/// Debajo de otra opaca en el mismo sitio no se ve nada: apenas se guarda.
#[test]
fn covered_images_cost_nothing() {
    let content = draw(0, 100, 0) + &draw(1, 100, 0) + &draw(2, 100, 0);
    let extras = [bilevel(6000), bilevel(6000), bilevel(6000)];
    let sizes = sizes(&scene(&pdf(&content, 3, &extras)));
    assert_eq!(sizes[..2], [1, 1]);
    assert!(sizes[2] >= 2000);
}

/// La `/SMask` de la imagen sustituye a la del estado también en una
/// anotación, que la lee al momento (ISO 32000-1, tabla 89).
#[test]
fn an_image_soft_mask_replaces_the_state_one_in_annotations() {
    let annot = b"<< /Type /Annot /Subtype /Stamp /Rect [0 0 80 80] /AP << /N 6 0 R >> >>";
    let form = stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 80 80] /Resources << \
         /XObject << /I 7 0 R >> /ExtGState << /G << /SMask << /S /Luminosity /G 9 0 R >> >> >> >>",
        b"/G gs q 80 0 0 80 0 0 cm /I Do Q",
    );
    let soft = image(2, 2, "/BitsPerComponent 8 /ColorSpace /DeviceGray", &[255; 4]);
    let red = image(
        2,
        2,
        "/BitsPerComponent 8 /ColorSpace /DeviceRGB /SMask 8 0 R",
        &[255, 0, 0, 255, 0, 0, 255, 0, 0, 255, 0, 0],
    );
    let black = stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 80 80] \
         /Group << /S /Transparency /CS /DeviceGray >>",
        b"0 g 0 0 80 80 re f",
    );
    let extras = [annot.to_vec(), form, red, soft, black];
    let doc = Document::from_bytes(file("", b"", "<< >> /Annots [5 0 R]", &extras)).unwrap();
    let scene = scene(&doc);
    let masked: Vec<bool> = scene
        .nodes
        .iter()
        .flat_map(|node| &node.ops)
        .filter_map(|op| match *op {
            crate::scene::Op::Image { state, .. } => {
                Some(scene.states[state.index()].soft_mask.is_some())
            }
            _ => None,
        })
        .collect();
    assert_eq!(masked, [false]);
}
