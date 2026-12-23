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
