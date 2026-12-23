use super::{Group, Input, PendingImage};
pub(crate) use crate::content::images::tests::{file, stream};
use crate::content::{ParallelOptions, build_scene, build_scene_for, build_scene_with_options_for};
use crate::document::Document;
use crate::jpx::tests::{BASE, Setup, codestream};
use crate::pages::PageTree;
use crate::scene::{ImageData, Scene};
use crate::syntax::ObjRef;
use crate::view::View;
use std::sync::Arc;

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
            if (i % SIDE + i / SIDE).is_multiple_of(2) {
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
            if (i % SIDE + i / SIDE).is_multiple_of(2) {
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
                predictor: None,
                cut: Default::default(),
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
    let soft = image(
        2,
        2,
        "/BitsPerComponent 8 /ColorSpace /DeviceGray",
        &[255; 4],
    );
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

/// Tablero de un píxel: 1,28 millones de rectángulos con 1600 de lado, así
/// que dos no caben en los de la página.
fn checker_stencil(phase: usize) -> Vec<u8> {
    let data: Vec<u8> = (0..1600)
        .flat_map(|y: usize| {
            [if (y + phase).is_multiple_of(2) {
                0x55u8
            } else {
                0xaa
            }; 200]
        })
        .collect();
    image(1600, 1600, "/ImageMask true", &data)
}

fn pixels(scene: &Scene, view: &View) -> Vec<u8> {
    let options = crate::render::Options {
        mode: crate::render::Mode::Fast,
    };
    crate::render::render(scene, view, &options).unwrap().rgb
}

/// La mayor diferencia con la escena exacta, construida con `threads` hilos.
fn off_exact(doc: &Document, threads: usize) -> u8 {
    let page = PageTree::open(doc).unwrap().page(doc, 1).unwrap();
    let view = View::new(&page, 1000);
    let options = ParallelOptions {
        chunk_bytes: 64,
        threads,
    };
    let scene = build_scene_with_options_for(doc, &page, options, &view).unwrap();
    let exact = build_scene(doc, &page).unwrap();
    let (ours, theirs) = (pixels(&scene, &view), pixels(&exact, &view));
    ours.iter()
        .zip(&theirs)
        .map(|(a, b)| a.abs_diff(*b))
        .max()
        .unwrap()
}

/// Un formulario reutilizado enseña la plantilla igual de fina en la colocación
/// grande, se pinte antes o después que la pequeña.
#[test]
fn a_reused_form_keeps_its_stencil_sharp_in_any_order() {
    let form = stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 1 1] \
         /Resources << /XObject << /B 7 0 R >> >>",
        b"/B Do",
    );
    let extras = [checker_stencil(0), form, checker_stencil(1)];
    let first = "q 10 0 0 10 0 90 cm /I0 Do Q\n";
    let small = "q 10 0 0 10 20 90 cm /I1 Do Q\n";
    let large = "q 80 0 0 80 0 0 cm /I1 Do Q\n";
    for content in [[first, small, large], [first, large, small]] {
        let doc = pdf(&content.concat(), 2, &extras);
        let off = off_exact(&doc, 1);
        assert!(off <= 3, "{off} {content:?}");
    }
}

/// Las que no caben en rectángulos no bajan del doble de lo dibujado, con
/// cualquier corte.
#[test]
fn stencils_over_budget_keep_twice_the_drawn_size() {
    let filler = "0 0 1 1 re f\n".repeat(40);
    let content = draw(0, 80, 0) + &filler + &draw(1, 80, 10) + &filler + &draw(2, 80, 20);
    let extras = [checker_stencil(0), checker_stencil(1), checker_stencil(0)];
    let doc = pdf(&content, 3, &extras);
    for threads in [1, 3, 10] {
        let off = off_exact(&doc, threads);
        assert!(off <= 3, "{threads}: {off}");
    }
}

/// Las repeticiones de una plantilla cuentan una vez: se rellenan todas.
#[test]
fn repeated_stencils_count_once() {
    let content = draw(0, 40, 0) + &draw(0, 40, 40) + &draw(0, 40, 20);
    let doc = pdf(&content, 1, &[bars_stencil()]);
    let scene = scene(&doc);
    assert!(scene.images.is_empty());
    assert_eq!(scene.paths.len(), 1);
}

/// Franjas verticales: 200 rectángulos anchos en 1600 columnas.
fn bars_stencil() -> Vec<u8> {
    image(1600, 1600, "/ImageMask true", &[0x0fu8; 200 * 1600])
}

/// Con más de un rectángulo por píxel dibujado va como máscara; la dispersa,
/// en rectángulos.
#[test]
fn dense_stencils_become_masks_and_sparse_ones_do_not() {
    let content = draw(0, 40, 0) + &draw(1, 40, 40);
    let doc = pdf(&content, 2, &[checker_stencil(0), bars_stencil()]);
    let scene = scene(&doc);
    assert_eq!(scene.images.len(), 1);
    let (_, alpha) = masked(&scene, 0);
    assert!(alpha.len() >= 800 * 800);
    assert_eq!(scene.paths.len(), 1);
}

/// Un escaneado gris de 1 bit se lee al doble de lo dibujado aunque quepa.
#[test]
fn a_bilevel_scan_is_read_at_twice_the_drawn_size() {
    let doc = pdf(&draw(0, 100, 0), 1, &[bilevel(4000)]);
    assert_eq!(sizes(&scene(&doc)), [2000]);
    let small = pdf(&draw(0, 100, 0), 1, &[bilevel(2500)]);
    assert_eq!(sizes(&scene(&small)), [2500]);
}

/// La matriz del patrón cuenta para lo que se dibuja dentro de su celda.
#[test]
fn a_pattern_cell_is_measured_with_its_matrix() {
    let cell = stream(
        "/Type /Pattern /PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 1 1] \
         /XStep 1 /YStep 1 /Matrix [80 0 0 80 0 0] /Resources << /XObject << /I 6 0 R >> >>",
        b"/I Do",
    );
    let extras = [cell, bilevel(8)];
    let resources = "<< /Pattern << /P 5 0 R >> >>";
    let content = b"/Pattern cs /P scn 0 0 80 80 re f";
    let doc = Document::from_bytes(file("", content, resources, &extras)).unwrap();
    let page = PageTree::open(&doc).unwrap().page(&doc, 1).unwrap();
    let scene = build_scene(&doc, &page).unwrap();
    let drawn = super::drawn_sizes(&scene, &View::new(&page, 1000), &|_| false);
    assert_eq!(drawn, [(800.0, 800.0)]);
}

/// Una máscara que comparten imágenes de distinto tamaño se lee una vez, al
/// mayor, y se cuenta una vez: la grande no pierde nada por las demás.
#[test]
fn a_shared_soft_mask_is_read_once() {
    let soft = "/BitsPerComponent 8 /ColorSpace /DeviceGray /SMask 5 0 R";
    let mask = "/BitsPerComponent 8 /ColorSpace /DeviceGray";
    let side = 2000;
    let samples = vec![128u8; side * side];
    let mut extras = vec![image(side, side, mask, &samples)];
    let images = 40;
    extras.extend((0..images).map(|_| image(side, side, soft, &samples)));
    let mut content = draw(1, 100, 0);
    for i in 1..images {
        content += &draw(i + 1, 10, i as u32);
    }
    let scene = scene(&pdf(&content, images + 1, &extras));
    let alpha = |at: usize| match &scene.images[at].data {
        ImageData::Masked { alpha, .. } => alpha.clone(),
        _ => panic!("sin máscara"),
    };
    assert!(alpha(0).width == side as u32, "{}", alpha(0).width);
    for at in 1..images {
        assert!(std::sync::Arc::ptr_eq(&alpha(0).data, &alpha(at).data));
    }
}

/// Lo que cae fuera de la vista no le quita sitio a lo que se ve; lo que un
/// formulario coloca dentro y fuera se ve.
#[test]
fn images_out_of_view_cost_nothing() {
    let form = stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 100 100] \
         /Resources << /XObject << /A 8 0 R >> >>",
        b"q 100 0 0 100 0 0 cm /A Do Q",
    );
    let extras = [bilevel(8000), bilevel(8000), form, bilevel(8000)];
    let content = draw(0, 100, 0) + &draw(1, 100, 200) + "/I2 Do q 1 0 0 1 -500 0 cm /I2 Do Q";
    let sizes = sizes(&scene(&pdf(&content, 3, &extras)));
    assert_eq!(sizes[1], 1, "{sizes:?}");
    assert!(sizes[0] >= 2000 && sizes[2] >= 2000, "{sizes:?}");
}

/// Con un patrón no hay máscara, pero el trazado se comparte.
#[test]
fn a_patterned_stencil_is_traced_once() {
    let cell = stream(
        "/Type /Pattern /PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 5 5] \
         /XStep 5 /YStep 5 /Resources << >>",
        b"0 g 0 0 2 2 re f",
    );
    let extras = [cell, bars_stencil()];
    let resources = "<< /Pattern << /P 5 0 R >> /XObject << /I 6 0 R >> >>";
    let content = b"/Pattern cs /P scn q 40 0 0 40 0 0 cm /I Do Q q 40 0 0 40 50 0 cm /I Do Q";
    let doc = Document::from_bytes(file("", content, resources, &extras)).unwrap();
    let scene = scene(&doc);
    let paths: Vec<_> = scene.nodes[scene.root.index()]
        .ops
        .iter()
        .filter_map(|op| match *op {
            crate::scene::Op::Fill { path, .. } => Some(path),
            _ => None,
        })
        .collect();
    assert_eq!(paths.len(), 2);
    assert_eq!(paths[0], paths[1]);
}

/// Dos azulejos de la misma escala reparten igual rectángulos y máscaras.
#[test]
fn tiles_of_a_scale_choose_the_same_stencils() {
    let rows: Vec<u8> = (0..256)
        .flat_map(|y: usize| [if y.is_multiple_of(2) { 0x55u8 } else { 0xaa }; 32])
        .collect();
    let checker = image(256, 256, "/ImageMask true", &rows);
    let extras: Vec<_> = (0..5).map(|_| checker.clone()).collect();
    // Cuatro grandes a la izquierda, dispersas, y una pequeña densa a la derecha.
    let mut content: String = (0..4).map(|i| draw(i, 40, 0)).collect();
    content += &draw(4, 2, 95);
    let doc = pdf(&content, 5, &extras);
    let page = PageTree::open(&doc).unwrap().page(&doc, 1).unwrap();
    let kept = |shift: f64| {
        let view = View {
            width: 100,
            height: 1000,
            page_to_pixel: crate::geom::Matrix::new(10.0, 0.0, 0.0, -10.0, -shift, 1000.0),
        };
        let scene = build_scene_for(&doc, &page, &view).unwrap();
        (scene.images.len(), scene.paths.len())
    };
    assert_eq!(kept(0.0), kept(900.0));
}

/// Un JPX gris liso de 64 x 64 con tres niveles, de `components` componentes.
fn jpx(components: usize, extra: &str) -> Vec<u8> {
    let setup = Setup {
        size: (64, 64),
        levels: 3,
        components,
        colour: false,
        ..BASE
    };
    let data = codestream(&setup, &vec![vec![90; 64 * 64]; components]);
    let dict =
        format!("/Type /XObject /Subtype /Image /Width 64 /Height 64 /Filter /JPXDecode {extra}");
    stream(&dict, &data)
}

/// El hueco pendiente de la imagen del objeto `num`.
fn waiting(doc: &Document, num: u32) -> Arc<PendingImage> {
    let object = doc.resolve(ObjRef { num, r#gen: 0 }).unwrap();
    let shared = Arc::new(object.as_stream().unwrap().clone());
    let image = super::pending(doc, None, Input::Stream(shared), false).unwrap();
    match image.data {
        ImageData::Pending(pending) => pending,
        _ => panic!("no quedó pendiente"),
    }
}

#[test]
fn a_shared_jpx_mask_is_charged_at_its_largest_use() {
    let gray = || {
        image(
            2,
            2,
            "/BitsPerComponent 8 /ColorSpace /DeviceGray /SMask 7 0 R",
            &[9; 4],
        )
    };
    let mask = jpx(1, "/ColorSpace /DeviceGray");
    let doc = pdf("", 3, &[gray(), gray(), mask]);
    let mut groups: Vec<Group> = [(5, 4.0), (6, 32.0)]
        .map(|(num, side)| Group {
            pending: waiting(&doc, num),
            ids: Vec::new(),
            drawn: (side, side),
            mask: None,
            shared: None,
        })
        .into();
    let (full, _) = super::budget::totals(&doc, &mut groups).unwrap();
    // Dos grises de 2 x 2 en RGB y la máscara entera, que pide el segundo.
    assert_eq!(full, 2 * 2 * 2 * 3 + 64 * 64);
}

#[test]
fn the_state_mask_stays_without_an_opacity_channel() {
    let asks = "/ColorSpace /DeviceRGB /SMaskInData 1";
    let doc = pdf("", 2, &[jpx(3, asks), jpx(4, asks)]);
    assert!(!waiting(&doc, 5).soft);
    assert!(waiting(&doc, 6).soft);
}

/// Plantillas y máscaras compartidas vistas de lejos.
mod distant;

/// Una escena cuya máscara pinta la imagen Flate que se le da.
fn masked_by(width: u32, height: u32, data: Vec<u8>, predictor: bool) -> Scene {
    use crate::scene::{ImageSource, Node, Op, SoftMask, State};
    let mut scene = Scene::new();
    let dict = crate::syntax::Lexer::new(b"<< /Predictor 12 /Colors 3 /Columns 2 >>", 0)
        .parse_object()
        .unwrap();
    let crate::syntax::Obj::Dict(parms) = dict else {
        panic!("no es un diccionario");
    };
    let image = scene.add_image(ImageSource {
        width,
        height,
        interpolate: false,
        data: ImageData::Flate {
            range: 0..data.len(),
            source: crate::source::Source::from(data),
            predictor: predictor
                .then(|| crate::filters::Predictor::parse(&parms).unwrap().unwrap()),
            cut: Default::default(),
        },
    });
    let state = scene.add_state(State::default());
    let to_node = scene.add_matrix(crate::geom::Matrix::identity());
    let group = scene.add_node(Node {
        bbox: None,
        group: None,
        ops: vec![Op::Image {
            image,
            to_node,
            state,
        }],
    });
    scene.add_state(State {
        soft_mask: Some(SoftMask {
            node: group,
            to_node: crate::geom::Matrix::identity(),
            params: None,
        }),
        ..State::default()
    });
    scene
}

fn blanked(mut scene: Scene) -> bool {
    super::damaged::Failures::default()
        .settle(&mut scene)
        .unwrap();
    // Comprobarla no la descomprime en la escena.
    assert!(matches!(scene.images[0].data, ImageData::Flate { .. }));
    let mask = scene.states[1].soft_mask.as_ref().unwrap();
    mask.to_node == crate::geom::Matrix::new(0.0, 0.0, 0.0, 0.0, 0.0, 0.0)
}

#[test]
fn a_torn_image_blanks_its_mask_without_being_kept() {
    let cut = |data: Vec<u8>| data[..data.len() / 2].to_vec();
    // Entera, con y sin predictor: la máscara se queda.
    assert!(!blanked(masked_by(2, 2, zlib(&[0; 12]), false)));
    assert!(!blanked(masked_by(2, 2, zlib(&[0; 14]), true)));
    // Cortada con predictor, o con una fila de tipo desconocido.
    assert!(blanked(masked_by(2, 2, cut(zlib(&[0; 14])), true)));
    assert!(blanked(masked_by(2, 2, zlib(&[9; 14]), true)));
    // Cortada y de 270 MB.
    let big = cut(zlib(&[0; 1000]));
    assert!(blanked(masked_by(10000, 9000, big, false)));
}
