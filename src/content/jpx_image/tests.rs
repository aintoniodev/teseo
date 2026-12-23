use crate::color::cmyk;
use crate::content::image_budget::Shrink;
use crate::content::images::tests::{file, page, stream};
use crate::content::resources::{ImageInput, parse_image_source};
use crate::content::{build_scene, build_scene_for};
use crate::document::Document;
use crate::jpx::tests::{BASE, Setup, codestream};
use crate::pages::PageTree;
use crate::scene::{ImageData, ImageSource, Scene};
use crate::syntax::ObjRef;
use crate::view::View;

const FULL: &[u8] = b"q 100 0 0 100 0 0 cm /Im Do Q";

/// Un flujo de 2 x 2 con un valor constante en cada componente.
fn flat(values: &[i32]) -> Vec<u8> {
    let setup = Setup {
        size: (2, 2),
        levels: 1,
        components: values.len(),
        colour: false,
        ..BASE
    };
    let planes: Vec<Vec<i32>> = values.iter().map(|&v| vec![v; 4]).collect();
    codestream(&setup, &planes)
}

fn object(extra: &str, data: &[u8]) -> Vec<u8> {
    let dict =
        format!("/Type /XObject /Subtype /Image /Width 2 /Height 2 /Filter /JPXDecode {extra}");
    stream(&dict, data)
}

/// El primer píxel y su alfa, si la imagen tiene máscara.
fn first_pixel(objects: &[Vec<u8>]) -> ([u8; 3], Option<u8>) {
    let resources = "<< /XObject << /Im 5 0 R >> >>";
    let scene: Scene = page(FULL, resources, objects).expect("escena");
    let (rgb, alpha) = scene.images[0].decoded().expect("muestras");
    assert!(!matches!(scene.images[0].data, ImageData::Flate { .. }));
    ([rgb[0], rgb[1], rgb[2]], alpha.map(|a| a.data[0]))
}

#[test]
fn colour_space_comes_from_the_file() {
    let (rgb, alpha) = first_pixel(&[object("", &flat(&[200, 100, 50]))]);
    assert_eq!((rgb, alpha), ([200, 100, 50], None));
    let (gray, _) = first_pixel(&[object("", &flat(&[77]))]);
    assert_eq!(gray, [77, 77, 77]);
}

#[test]
fn declared_colour_space_wins_unless_it_asks_for_missing_channels() {
    let cmyk = object("/ColorSpace /DeviceCMYK", &flat(&[0, 255, 255, 0]));
    assert_eq!(first_pixel(&[cmyk]).0, [237, 29, 36]);
    let short = object("/ColorSpace /DeviceCMYK", &flat(&[200, 100, 50]));
    assert_eq!(first_pixel(&[short]).0, [200, 100, 50]);
}

#[test]
fn opacity_in_the_data_is_used_only_when_asked() {
    let data = flat(&[128, 100, 0, 128]);
    let ignored = object("/ColorSpace /DeviceRGB", &data);
    assert_eq!(first_pixel(&[ignored]), ([128, 100, 0], None));
    let straight = object("/ColorSpace /DeviceRGB /SMaskInData 1", &data);
    assert_eq!(first_pixel(&[straight]), ([128, 100, 0], Some(128)));
    let blended = object("/ColorSpace /DeviceRGB /SMaskInData 2", &data);
    assert_eq!(first_pixel(&[blended]), ([255, 199, 0], Some(128)));
    // Con `/Matte`, `c = m + (c' - m) / a`.
    let matte = object(
        "/ColorSpace /DeviceRGB /SMaskInData 2 /Matte [0 1 0]",
        &data,
    );
    assert_eq!(first_pixel(&[matte]), ([255, 0, 0], Some(128)));
}

#[test]
fn a_mask_without_image_mask_may_be_jpx() {
    let image = object("/ColorSpace /DeviceRGB /Mask 6 0 R", &flat(&[9, 8, 7]));
    let mask = object("", &flat(&[64]));
    assert_eq!(first_pixel(&[image, mask]), ([9, 8, 7], Some(64)));
}

#[test]
fn the_matte_of_a_soft_mask_is_undone_in_a_jpx() {
    // Rojo 200 al 50 % sobre fondo blanco quedó guardado como 227.
    let data = flat(&[227, 127, 127]);
    let mask = object(
        "/ColorSpace /DeviceGray /BitsPerComponent 8 /Matte [1 1 1]",
        &flat(&[128]),
    );
    for space in ["/ColorSpace /DeviceRGB /SMask 6 0 R", "/SMask 6 0 R"] {
        let image = object(space, &data);
        let pixel = first_pixel(&[image, mask.clone()]);
        assert_eq!(pixel, ([199, 0, 0], Some(128)));
    }
}

#[test]
fn soft_mask_may_be_jpx() {
    let image = object("/ColorSpace /DeviceRGB /SMask 6 0 R", &flat(&[9, 8, 7]));
    let mask = object("/ColorSpace /DeviceGray /BitsPerComponent 8", &flat(&[64]));
    assert_eq!(first_pixel(&[image, mask]), ([9, 8, 7], Some(64)));
}

/// El flujo dentro de una caja JP2 con las cajas `boxes` en su cabecera.
fn jp2(boxes: &[(&[u8; 4], &[u8])], codestream: &[u8]) -> Vec<u8> {
    let wrap = |kind: &[u8], body: &[u8]| {
        let length = (body.len() as u32 + 8).to_be_bytes();
        [&length[..], kind, body].concat()
    };
    let inner: Vec<u8> = boxes.iter().flat_map(|(k, b)| wrap(*k, b)).collect();
    let signature = wrap(b"jP  ", b"\r\n\x87\n");
    [signature, wrap(b"jp2h", &inner), wrap(b"jp2c", codestream)].concat()
}

#[test]
fn palette_maps_indices_to_colour() {
    // Dos entradas de tres columnas de 8 bits.
    let pclr = [0, 2, 3, 7, 7, 7, 0, 0, 0, 10, 20, 30];
    let cmap = [0, 0, 1, 0, 0, 0, 1, 1, 0, 0, 1, 2];
    let data = jp2(&[(b"pclr", &pclr), (b"cmap", &cmap)], &flat(&[1]));
    assert_eq!(first_pixel(&[object("", &data)]).0, [10, 20, 30]);
    // Con `Indexed` en el PDF manda la tabla del PDF.
    let indexed = object("/ColorSpace [/Indexed /DeviceRGB 1 <000000 405060>]", &data);
    assert_eq!(first_pixel(&[indexed]).0, [0x40, 0x50, 0x60]);
}

#[test]
fn sycc_and_lab_of_the_file_become_rgb() {
    let colr = |space: u8| [1, 0, 0, 0, 0, 0, space];
    let ycc = jp2(&[(b"colr", &colr(18))], &flat(&[100, 128, 200]));
    assert_eq!(first_pixel(&[object("", &ycc)]).0, [201, 49, 100]);
    // Con los parámetros por omisión, a* y b* valen cero en 128 y 96.
    for (lightness, grey) in [(255, 255), (0, 0)] {
        let lab = jp2(&[(b"colr", &colr(14))], &flat(&[lightness, 128, 96]));
        let (rgb, _) = first_pixel(&[object("", &lab)]);
        assert!(rgb.iter().all(|&v| v.abs_diff(grey) <= 1), "{rgb:?}");
    }
}

/// Un JPX gris liso de 64 x 64 con tres niveles: se reconstruye a 64, 32, 16
/// u 8 píxeles de lado.
fn levelled() -> Vec<u8> {
    let setup = Setup {
        size: (64, 64),
        levels: 3,
        components: 1,
        colour: false,
        ..BASE
    };
    let data = codestream(&setup, &[vec![90; 64 * 64]]);
    stream(
        "/Type /XObject /Subtype /Image /Width 64 /Height 64 /Filter /JPXDecode",
        &data,
    )
}

/// Lados de las imágenes de una página de 100 puntos, dibujada a `side`
/// píxeles, que pinta la del objeto 5 a cada tamaño de `drawn`.
fn sides(drawn: &[u32], side: Option<u32>) -> Vec<u32> {
    let content: String = drawn
        .iter()
        .map(|d| format!("q {d} 0 0 {d} 0 0 cm /Im Do Q "))
        .collect();
    let resources = "<< /XObject << /Im 5 0 R >> >>";
    let bytes = file("", content.as_bytes(), resources, &[levelled()]);
    let doc = Document::from_bytes(bytes).unwrap();
    let page = PageTree::open(&doc).unwrap().page(&doc, 1).unwrap();
    let scene = match side {
        Some(side) => build_scene_for(&doc, &page, &View::new(&page, side)),
        None => build_scene(&doc, &page),
    };
    scene.unwrap().images.iter().map(|i| i.width).collect()
}

/// El lado al que se lee la imagen de 64 dibujada a `drawn` píxeles en una
/// página que no cabe entera.
fn coarse_side(drawn: f64) -> u32 {
    let doc = Document::from_bytes(file("", b"", "<< >>", &[levelled()])).unwrap();
    let object = doc.resolve(ObjRef { num: 5, r#gen: 0 }).unwrap();
    let stream = object.as_stream().unwrap();
    let shrink = Shrink {
        budgeted: false,
        coarse: true,
        ..Shrink::new((drawn, drawn), 1.0)
    };
    let input = ImageInput::Stream(stream);
    let image = parse_image_source(&doc, &stream.dict, input, Some(shrink)).unwrap();
    image.width
}

#[test]
fn only_a_page_that_does_not_fit_reads_a_lower_resolution() {
    // Si cabe, entera: la banda baja no es el promedio de la imagen.
    assert_eq!(sides(&[4], Some(100)), [64]);
    assert_eq!(sides(&[4], None), [64]);
    // Si no, nunca por debajo del doble de lo dibujado.
    assert_eq!(coarse_side(4.0), 8);
    assert_eq!(coarse_side(8.0), 16);
    assert_eq!(coarse_side(9.0), 32);
    assert_eq!(coarse_side(50.0), 64);
}

#[test]
fn a_page_over_budget_shrinks_jpx_too() {
    let doc = Document::from_bytes(file("", b"", "<< >>", &[levelled()])).unwrap();
    let object = doc.resolve(ObjRef { num: 5, r#gen: 0 }).unwrap();
    let stream = object.as_stream().unwrap();
    let side = |shrink| {
        let input = ImageInput::Stream(stream);
        let image = parse_image_source(&doc, &stream.dict, input, shrink).unwrap();
        image.decoded().unwrap().0.len() / 3
    };
    // Con factor menor que uno se promedia hasta lo que toque.
    assert_eq!(side(Some(Shrink::new((16.0, 16.0), 1.0))), 32 * 32);
    assert_eq!(side(Some(Shrink::new((16.0, 16.0), 0.25))), 8 * 8);
    assert_eq!(side(Some(Shrink::new((16.0, 16.0), 0.375))), 12 * 12);
    assert_eq!(side(Some(Shrink::unbudgeted((16.0, 16.0)))), 64 * 64);
    assert_eq!(side(None), 64 * 64);
}

#[test]
fn a_shrunk_jpx_keeps_its_opacity() {
    let setup = Setup {
        size: (64, 64),
        levels: 1,
        components: 4,
        colour: false,
        ..BASE
    };
    let planes = [200, 100, 50, 128].map(|v| vec![v; 64 * 64]);
    let data = codestream(&setup, &planes);
    let image = stream(
        "/Type /XObject /Subtype /Image /Width 64 /Height 64 /Filter /JPXDecode \
         /ColorSpace /DeviceRGB /SMaskInData 1",
        &data,
    );
    let doc = Document::from_bytes(file("", b"", "<< >>", &[image])).unwrap();
    let object = doc.resolve(ObjRef { num: 5, r#gen: 0 }).unwrap();
    let stream = object.as_stream().unwrap();
    let shrink = Some(Shrink::new((4.0, 4.0), 1.0));
    let input = ImageInput::Stream(stream);
    let image = parse_image_source(&doc, &stream.dict, input, shrink).unwrap();
    assert_eq!((image.width, image.height), (8, 8));
    let (rgb, alpha) = image.decoded().unwrap();
    assert_eq!(&rgb[..3], [200, 100, 50]);
    let alpha = alpha.unwrap();
    assert_eq!((alpha.width, alpha.data[0]), (8, 128));
}

/// Un JPX gris de 64 x 64 con columnas alternas de `values`, dibujado muy
/// pequeño: la imagen que se guarda, en RGB y alfa.
fn striped(extra: &str, values: [i32; 2], data: impl Fn(Vec<u8>) -> Vec<u8>) -> ImageSource {
    let setup = Setup {
        size: (64, 64),
        levels: 3,
        components: 1,
        colour: false,
        ..BASE
    };
    let plane = (0..64 * 64).map(|i| values[i % 2]).collect();
    let dict =
        format!("/Type /XObject /Subtype /Image /Width 64 /Height 64 /Filter /JPXDecode {extra}");
    let image = stream(&dict, &data(codestream(&setup, &[plane])));
    let doc = Document::from_bytes(file("", b"", "<< >>", &[image])).unwrap();
    let object = doc.resolve(ObjRef { num: 5, r#gen: 0 }).unwrap();
    let stream = object.as_stream().unwrap();
    let shrink = Some(Shrink {
        coarse: true,
        ..Shrink::unbudgeted((4.0, 4.0))
    });
    let input = ImageInput::Stream(stream);
    parse_image_source(&doc, &stream.dict, input, shrink).unwrap()
}

/// En una máscara de luminosidad el negro CMYK vale cero, también en las filas
/// que convierten otros hilos.
#[test]
fn every_thread_converts_cmyk_as_the_caller_asks() {
    let (width, height) = (64, 4096);
    let setup = Setup {
        size: (width, height),
        levels: 1,
        components: 4,
        colour: false,
        ..BASE
    };
    let planes: Vec<Vec<i32>> = [0, 0, 0, 255].map(|v| vec![v; width * height]).into();
    let dict = format!(
        "/Type /XObject /Subtype /Image /Width {width} /Height {height} \
         /Filter /JPXDecode /ColorSpace /DeviceCMYK"
    );
    let image = stream(&dict, &codestream(&setup, &planes));
    let doc = Document::from_bytes(file("", b"", "<< >>", &[image])).unwrap();
    let object = doc.resolve(ObjRef { num: 5, r#gen: 0 }).unwrap();
    let stream = object.as_stream().unwrap();
    for (formula, black) in [(true, [0; 3]), (false, [35, 31, 32])] {
        let _formula = cmyk::use_device_formula(formula);
        let input = ImageInput::Stream(stream);
        let image = parse_image_source(&doc, &stream.dict, input, None).unwrap();
        let (rgb, _) = image.decoded().unwrap();
        assert!(rgb.as_chunks::<3>().0.iter().all(|p| *p == black));
    }
}

/// Entrada 0 negra, la 200 blanca y las demás rojas.
fn table() -> Vec<[u8; 3]> {
    (0..=200)
        .map(|i| match i {
            0 => [0; 3],
            200 => [255; 3],
            _ => [255, 0, 0],
        })
        .collect()
}

fn only_table_greys(image: &ImageSource) {
    let (rgb, _) = image.decoded().unwrap();
    assert!(
        rgb.as_chunks::<3>()
            .0
            .iter()
            .all(|p| *p == [0; 3] || *p == [255; 3]),
        "{:?}",
        &rgb[..12]
    );
}

#[test]
fn indices_are_never_averaged() {
    let hex: String = table()
        .iter()
        .flatten()
        .map(|v| format!("{v:02x}"))
        .collect();
    let indexed = format!("/ColorSpace [/Indexed /DeviceRGB 200 <{hex}>]");
    only_table_greys(&striped(&indexed, [0, 200], |data| data));
    let mut pclr = vec![0, 201, 3, 7, 7, 7];
    pclr.extend(table().iter().flatten());
    let cmap = [0, 0, 1, 0, 0, 0, 1, 1, 0, 0, 1, 2];
    only_table_greys(&striped("", [0, 200], |data| {
        jp2(&[(b"pclr", &pclr), (b"cmap", &cmap)], &data)
    }));
}

#[test]
fn a_colour_key_uses_the_decoded_samples() {
    let image = striped("/ColorSpace /DeviceGray /Mask [200 200]", [40, 200], |d| d);
    // Se decide a resolución entera: media columna pinta y media no.
    let (rgb, alpha) = image.decoded().expect("muestras");
    let alpha = alpha.expect("máscara de color");
    assert_eq!((image.width, alpha.width), (64, 64));
    assert_eq!((alpha.data[0], alpha.data[1], rgb[0]), (255, 0, 40));
    assert!(!alpha.replaces_soft_mask);
}
