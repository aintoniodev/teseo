use crate::content::images::tests::{page, stream};
use crate::error::Error;
use crate::geom::Matrix;
use crate::image::Image;
use crate::render::{Mode, Options, render};
use crate::scene::{ImageData, Scene};
use crate::view::View;
use std::sync::Arc;

const RED: [u8; 3] = [255, 0, 0];
const BLUE: [u8; 3] = [0, 0, 255];
/// Fondo azul y la imagen `/Im` en toda la página.
const FULL: &[u8] = b"0 0 1 rg 0 0 100 100 re f q 100 0 0 100 0 0 cm /Im Do Q";

fn xobject(width: u32, height: u32, bits: u32, extra: &str, data: &[u8]) -> Vec<u8> {
    stream(
        &format!(
            "/Type /XObject /Subtype /Image /Width {width} /Height {height} \
             /BitsPerComponent {bits} {extra}"
        ),
        data,
    )
}

fn red(extra: &str) -> Vec<u8> {
    let extra = format!("/ColorSpace /DeviceRGB {extra}");
    xobject(2, 2, 8, &extra, &RED.repeat(4))
}

/// `image` es el objeto 5 y `mask`, el 6.
fn scene(content: &[u8], image: Vec<u8>, mask: Vec<u8>) -> Result<Scene, Error> {
    let resources = "<< /XObject << /Im 5 0 R >> /ExtGState << /A << /ca 0.5 >> >> >>";
    page(content, resources, &[image, mask])
}

fn draw(scene: &Scene, mode: Mode) -> Image {
    let view = View {
        width: 100,
        height: 100,
        page_to_pixel: Matrix::new(1.0, 0.0, 0.0, -1.0, 0.0, 100.0),
    };
    render(scene, &view, &Options { mode }).expect("dibujo")
}

fn near(image: &Image, x: usize, y: usize, expected: [u8; 3]) {
    let at = (y * 100 + x) * 3;
    let got = &image.rgb[at..at + 3];
    assert!(
        got.iter().zip(expected).all(|(&a, b)| a.abs_diff(b) <= 2),
        "({x}, {y}): {got:?} y se esperaba {expected:?}"
    );
}

/// Comprueba los puntos en los dos modos.
fn check(scene: &Scene, points: &[(usize, usize, [u8; 3])]) {
    for mode in [Mode::exact(16), Mode::Fast] {
        let image = draw(scene, mode);
        for &(x, y, color) in points {
            near(&image, x, y, color);
        }
    }
}

fn gray(width: u32, height: u32, bits: u32, extra: &str, data: &[u8]) -> Vec<u8> {
    let extra = format!("/ColorSpace /DeviceGray {extra}");
    xobject(width, height, bits, &extra, data)
}

#[test]
fn soft_mask_of_another_size_and_depth() {
    // Tres columnas de 4 bits: opaca, a un tercio y transparente.
    let mask = gray(3, 1, 4, "", &[0xf5, 0x00]);
    let built = scene(FULL, red("/SMask 6 0 R"), mask).unwrap();
    check(
        &built,
        &[(10, 50, RED), (50, 50, [85, 0, 170]), (90, 50, BLUE)],
    );
}

#[test]
fn soft_mask_decode_inverts_and_state_alpha_multiplies() {
    let content = b"0 0 1 rg 0 0 100 100 re f q /A gs 100 0 0 100 0 0 cm /Im Do Q";
    let mask = gray(1, 2, 8, "/Decode [1 0]", &[0, 255]);
    let built = scene(content, red("/SMask 6 0 R"), mask).unwrap();
    check(&built, &[(50, 25, [128, 0, 128]), (50, 75, BLUE)]);
}

#[test]
fn soft_mask_with_matte_undoes_the_blend() {
    // Rojo al 50 % sobre fondo negro se guarda como 128.
    let extra = "/ColorSpace /DeviceRGB /SMask 6 0 R";
    let image = xobject(2, 2, 8, extra, &[128, 0, 0].repeat(4));
    let mask = gray(2, 2, 8, "/Matte [0 0 0]", &[128; 4]);
    let built = scene(FULL, image, mask).unwrap();
    let ImageData::Masked { rgb, .. } = &built.images[0].data else {
        panic!("sin máscara")
    };
    assert_eq!(rgb[..3], [255, 0, 0]);
}

#[test]
fn color_key_uses_raw_indices() {
    let space = "/ColorSpace [/Indexed /DeviceRGB 2 <00ff00 ff0000 ffffff>] /Mask [2 2]";
    let image = xobject(4, 1, 4, space, &[0x12, 0x01]);
    let built = scene(FULL, image, stream("", b"")).unwrap();
    check(
        &built,
        &[
            (10, 50, RED),
            (35, 50, BLUE),
            (60, 50, [0, 255, 0]),
            (85, 50, RED),
        ],
    );
}

#[test]
fn color_key_applies_before_decode() {
    // La muestra 10 de 16 bits se ve casi blanca por `/Decode`, y se oculta.
    let extra = "/Decode [1 0] /Mask [0 20]";
    let image = gray(2, 1, 16, extra, &[0, 10, 255, 255]);
    let built = scene(FULL, image, stream("", b"")).unwrap();
    check(&built, &[(25, 50, BLUE), (75, 50, [0, 0, 0])]);
}

#[test]
fn explicit_mask_of_another_size() {
    let mask = stream(
        "/Type /XObject /Subtype /Image /ImageMask true /Width 4 /Height 2 /Decode [1 0]",
        &[0b1010_0000, 0b0000_0000],
    );
    let built = scene(FULL, red("/Mask 6 0 R"), mask).unwrap();
    check(
        &built,
        &[(12, 25, RED), (37, 25, BLUE), (62, 25, RED), (12, 75, BLUE)],
    );
}

/// Ruido reproducible.
fn noise(len: usize, mut seed: u32) -> Vec<u8> {
    (0..len)
        .map(|_| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (seed >> 16) as u8
        })
        .collect()
}

#[test]
fn fast_agrees_with_exact() {
    // Reducida, ampliada y girada, con rejillas que no coinciden.
    for (size, mask_size, matrix) in [
        (64, 23, "41.3 0 0 37.7 9.4 11.2"),
        (7, 11, "83.5 0 0 90.1 6.3 4.8"),
        (19, 31, "55 33 -30 61 38 3"),
    ] {
        let extra = "/ColorSpace /DeviceRGB /SMask 6 0 R";
        let image = xobject(size, size, 8, extra, &noise((size * size * 3) as usize, 7));
        let alpha = noise((mask_size * mask_size) as usize, 99);
        let mask = gray(mask_size, mask_size, 8, "", &alpha);
        let content = format!("0.2 0.6 0.9 rg 0 0 100 100 re f q {matrix} cm /Im Do Q");
        let built = scene(content.as_bytes(), image, mask).unwrap();
        let exact = draw(&built, Mode::exact(256));
        let fast = draw(&built, Mode::Fast);
        let mut diff: Vec<u8> = exact
            .rgb
            .iter()
            .zip(&fast.rgb)
            .map(|(a, b)| a.abs_diff(*b))
            .collect();
        diff.sort_unstable();
        let mean = diff.iter().map(|&d| f64::from(d)).sum::<f64>() / diff.len() as f64;
        let p99 = diff[diff.len() * 99 / 100];
        assert!(mean <= 1.0 && p99 <= 8, "{matrix}: media {mean}, p99 {p99}");
    }
}

#[test]
fn soft_mask_replaces_the_state_mask_and_color_key_keeps_it() {
    // La máscara del estado es un grupo vacío: negro, no deja ver nada.
    let resources = "<< /XObject << /Im 5 0 R >> /ExtGState << /S << /SMask \
         << /S /Luminosity /G 7 0 R >> >> >> >>";
    let content = b"0 0 1 rg 0 0 100 100 re f q /S gs 100 0 0 100 0 0 cm /Im Do Q";
    let group = stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 100 100] \
         /Group << /S /Transparency /CS /DeviceGray >>",
        b"",
    );
    for (entry, expected) in [("/SMask 6 0 R", RED), ("/Mask [0 0 0 0 0 0]", BLUE)] {
        let extras = [red(entry), gray(1, 1, 8, "", &[255]), group.clone()];
        let built = page(content, resources, &extras).unwrap();
        check(&built, &[(50, 50, expected)]);
    }
}

#[test]
fn images_sharing_a_mask_share_its_plane() {
    let resources = "<< /XObject << /A 5 0 R /B 6 0 R /C 7 0 R >> >>";
    let extras = [
        red("/SMask 8 0 R"),
        red("/SMask 8 0 R"),
        red("/SMask 9 0 R"),
        gray(4, 4, 8, "", &[255; 16]),
        gray(4, 4, 8, "", &[255; 16]),
    ];
    let built = page(b"/A Do /B Do /C Do", resources, &extras).unwrap();
    let planes: Vec<_> = built
        .images
        .iter()
        .map(|image| match &image.data {
            ImageData::Masked { alpha, .. } => alpha.data.clone(),
            _ => panic!("sin máscara"),
        })
        .collect();
    assert!(Arc::ptr_eq(&planes[0], &planes[1]));
    assert!(!Arc::ptr_eq(&planes[0], &planes[2]));
}
