use crate::content::images::tests::{page, stream};
use crate::jpx::tests::{BASE, Setup, codestream};
use crate::scene::{ImageData, Scene};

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
    assert_eq!(first_pixel(&[cmyk]).0, [255, 0, 0]);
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
