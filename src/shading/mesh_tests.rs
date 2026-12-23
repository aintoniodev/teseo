//! Pruebas de extremo a extremo de los sombreados de tipos 2, 4, 6 y 7 y de
//! los patrones de sombreado: PDF construido en la prueba, escena y dibujo.

use super::tessellate::fill_coons_interior;
use crate::content::build_scene;
use crate::document::Document;
use crate::error::Error;
use crate::geom::Point;
use crate::image::Image;
use crate::pages::PageTree;
use crate::render::{Mode, Options, render};
use crate::view::View;

const RED: [u8; 3] = [255, 0, 0];
const BLUE: [u8; 3] = [0, 0, 255];
const WHITE: [u8; 3] = [255, 255, 255];

fn stream(dictionary: &str, data: &[u8]) -> Vec<u8> {
    let mut out = format!("<< {dictionary} /Length {} >>\nstream\n", data.len()).into_bytes();
    out.extend_from_slice(data);
    out.extend_from_slice(b"\nendstream");
    out
}

/// Página de 100×100 a un píxel por unidad; los objetos extra empiezan en el 5.
fn draw(resources: &str, content: &str, extra: &[Vec<u8>], mode: Mode) -> Result<Image, Error> {
    let mut objects = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources << {resources} >> /Contents 4 0 R >>"
        )
        .into_bytes(),
        stream("", content.as_bytes()),
    ];
    objects.extend_from_slice(extra);
    let mut pdf = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (i, body) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        pdf.extend_from_slice(body);
        pdf.extend_from_slice(b"\nendobj\n");
    }
    let xref = pdf.len();
    pdf.extend_from_slice(format!("xref\n0 {}\n", objects.len() + 1).as_bytes());
    pdf.extend_from_slice(b"0000000000 65535 f \n");
    for offset in offsets {
        pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    let size = objects.len() + 1;
    pdf.extend_from_slice(
        format!("trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").as_bytes(),
    );
    let doc = Document::from_bytes(pdf)?;
    let page = PageTree::open(&doc)?.page(&doc, 1)?;
    let scene = build_scene(&doc, &page)?;
    render(&scene, &View::new(&page, 100), &Options { mode })
}

/// Color del píxel que contiene el punto `(x, y)` de la página.
fn pixel(image: &Image, x: u32, y: u32) -> [u8; 3] {
    let start = ((99 - y) * image.width + x) as usize * 3;
    image.rgb[start..start + 3].try_into().expect("píxel")
}

#[track_caller]
fn near(image: &Image, x: u32, y: u32, expected: [u8; 3]) {
    let got = pixel(image, x, y);
    assert!(
        got.iter().zip(expected).all(|(a, b)| a.abs_diff(b) <= 4),
        "en ({x}, {y}) hay {got:?} y se esperaba {expected:?}"
    );
}

/// Dibuja `/Sh sh` en los dos modos y comprueba los puntos.
#[track_caller]
fn check_shade(shading: Vec<u8>, extra: &[Vec<u8>], points: &[(u32, u32, [u8; 3])]) {
    let mut objects = vec![shading];
    objects.extend_from_slice(extra);
    for mode in [Mode::Fast, Mode::exact(4)] {
        let image = draw("/Shading << /Sh 5 0 R >>", "/Sh sh", &objects, mode).unwrap();
        for &(x, y, color) in points {
            near(&image, x, y, color);
        }
    }
}

fn shade_error(shading: Vec<u8>) -> Error {
    // Como patrón: `sh` omite un sombreado roto y sigue.
    let pattern = b"<< /Type /Pattern /PatternType 2 /Shading 6 0 R >>".to_vec();
    let content = "/Pattern cs /P scn 0 0 100 100 re f";
    let objects = [pattern, shading];
    draw("/Pattern << /P 5 0 R >>", content, &objects, Mode::Fast).unwrap_err()
}

/// Coordenada de 8 bits con `Decode` 0 a 255: el byte es la coordenada.
fn mesh(kind: u32, extra: &str, data: &[u8]) -> Vec<u8> {
    stream(
        &format!(
            "/ShadingType {kind} /ColorSpace /DeviceRGB /BitsPerCoordinate 8 /BitsPerComponent 8 \
             /BitsPerFlag 8 /Decode [0 255 0 255 0 1 0 1 0 1] {extra}"
        ),
        data,
    )
}

fn vertex(flag: u8, x: u8, y: u8, color: [u8; 3]) -> Vec<u8> {
    vec![flag, x, y, color[0], color[1], color[2]]
}

/// Parche: bandera, puntos en el orden del flujo y colores.
fn patch(flag: u8, points: &[(u8, u8)], colors: &[[u8; 3]]) -> Vec<u8> {
    let mut out = vec![flag];
    out.extend(points.iter().flat_map(|&(x, y)| [x, y]));
    out.extend(colors.iter().flatten());
    out
}

/// Contorno recto del rectángulo, empezando abajo a la izquierda y subiendo.
fn outline(x0: u8, x1: u8, y0: u8, y1: u8) -> Vec<(u8, u8)> {
    let (dx, dy) = ((x1 - x0) / 3, (y1 - y0) / 3);
    vec![
        (x0, y0),
        (x0, y0 + dy),
        (x0, y0 + 2 * dy),
        (x0, y1),
        (x0 + dx, y1),
        (x0 + 2 * dx, y1),
        (x1, y1),
        (x1, y0 + 2 * dy),
        (x1, y0 + dy),
        (x1, y0),
        (x0 + 2 * dx, y0),
        (x0 + dx, y0),
    ]
}

fn ramp(from: &str, to: &str) -> Vec<u8> {
    format!("<< /FunctionType 2 /Domain [0 1] /C0 [{from}] /C1 [{to}] /N 1 >>").into_bytes()
}

fn axial(extra: &str) -> Vec<u8> {
    format!("<< /ShadingType 2 /ColorSpace /DeviceRGB /Function 6 0 R {extra} >>").into_bytes()
}

#[test]
fn axial_ramp_and_extend() {
    let function = ramp("0 0 0", "1 1 1");
    check_shade(
        axial("/Coords [20 0 80 0]"),
        std::slice::from_ref(&function),
        &[(10, 50, WHITE), (50, 50, [129; 3]), (90, 50, WHITE)],
    );
    check_shade(
        axial("/Coords [20 0 80 0] /Extend [true true]"),
        std::slice::from_ref(&function),
        &[(10, 50, [0; 3]), (90, 50, WHITE), (50, 5, [129; 3])],
    );
    check_shade(
        axial("/Coords [0 20 0 80] /Domain [0.5 1] /Extend [true false]"),
        &[function],
        &[(50, 10, [128; 3]), (50, 50, [192; 3]), (50, 90, WHITE)],
    );
}

#[test]
fn axial_with_one_function_per_component() {
    let shading = b"<< /ShadingType 2 /ColorSpace /DeviceRGB /Coords [0 0 100 100] \
                    /Function [6 0 R 7 0 R 8 0 R] >>"
        .to_vec();
    let functions = [ramp("1", "0"), ramp("0", "0"), ramp("0", "1")];
    check_shade(
        shading,
        &functions,
        &[
            (2, 2, [250, 0, 5]),
            (97, 97, [6, 0, 249]),
            (10, 90, [126, 0, 129]),
        ],
    );
}

#[test]
fn degenerate_axis_and_bad_coords() {
    let function = ramp("0 0 0", "0 0 0");
    check_shade(
        axial("/Coords [5 5 5 5] /Extend [true true]"),
        std::slice::from_ref(&function),
        &[(50, 50, WHITE)],
    );
    let objects = [axial("/Coords [0 0 1]"), function];
    let skipped = draw(
        "/Shading << /Sh 5 0 R >>",
        "/Sh sh 0 0 1 1 re f",
        &objects,
        Mode::Fast,
    );
    assert!(skipped.is_ok());
}

#[test]
fn free_triangles_follow_the_flags() {
    // Cuadrado con un triángulo nuevo y otro que comparte lado (bandera 2),
    // más una tira lateral con bandera 1.
    let mut data = [
        vertex(0, 10, 10, RED),
        vertex(0, 50, 10, RED),
        vertex(0, 50, 50, RED),
        vertex(2, 10, 50, RED),
    ]
    .concat();
    data.extend(vertex(0, 60, 10, BLUE));
    data.extend(vertex(0, 90, 10, BLUE));
    data.extend(vertex(0, 90, 50, BLUE));
    data.extend(vertex(1, 60, 50, BLUE));
    check_shade(
        mesh(4, "", &data),
        &[],
        &[
            (40, 20, RED),
            (20, 40, RED),
            (80, 20, BLUE),
            (70, 45, BLUE),
            (55, 30, WHITE),
            (30, 70, WHITE),
        ],
    );
}

#[test]
fn free_triangle_interpolates_the_colors() {
    let data = [
        vertex(0, 0, 0, RED),
        vertex(0, 100, 0, BLUE),
        vertex(0, 0, 100, RED),
    ]
    .concat();
    check_shade(mesh(4, "", &data), &[], &[(50, 10, [126, 0, 129])]);
}

#[test]
fn an_indexed_mesh_interpolates_in_its_base_space() {
    // Paleta rojo, verde, azul: entre los índices 0 y 2 no asoma el verde.
    let data = [[0u8, 0, 0, 0], [0, 100, 0, 2], [0, 0, 100, 0]].concat();
    let shading = stream(
        "/ShadingType 4 /ColorSpace [/Indexed /DeviceRGB 2 <FF0000 00FF00 0000FF>] \
         /BitsPerCoordinate 8 /BitsPerComponent 8 /BitsPerFlag 8 /Decode [0 255 0 255 0 255]",
        &data,
    );
    check_shade(shading, &[], &[(50, 10, [126, 0, 129])]);
}

#[test]
fn truncated_mesh_paints_what_is_complete() {
    let mut data = [
        vertex(0, 0, 0, RED),
        vertex(0, 100, 0, RED),
        vertex(0, 0, 100, RED),
    ]
    .concat();
    data.extend([1, 100, 100, 0]);
    check_shade(mesh(4, "", &data), &[], &[(20, 20, RED), (80, 80, WHITE)]);
    for bad in [&data[..11], &[], &[1, 0, 0, 0, 0, 0]] {
        assert!(matches!(
            shade_error(mesh(4, "", bad)),
            Error::Invalid(message) if message.contains("sin datos")
        ));
    }
}

#[test]
fn mesh_with_odd_bit_widths_and_gray_function() {
    // 2 bits de bandera, 12 de coordenada y 4 de parámetro: 30 bits por
    // vértice, con relleno hasta el byte.
    let mut data = Vec::new();
    for (x, y, t) in [(0u64, 0u64, 0u64), (4095, 0, 15), (0, 4095, 0)] {
        let bits = (x << 16 | y << 4 | t) << 2;
        data.extend_from_slice(&(bits as u32).to_be_bytes());
    }
    let shading = stream(
        "/ShadingType 4 /ColorSpace /DeviceGray /BitsPerFlag 2 /BitsPerCoordinate 12 \
         /BitsPerComponent 4 /Decode [0 100 0 100 0 1] /Function 6 0 R",
        &data,
    );
    // Función escalonada: negro hasta t = 0,5 y gris claro a partir de ahí.
    let program = b"{ 0.5 lt { 0 } { 0.8 } ifelse }";
    let function = stream("/FunctionType 4 /Domain [0 1] /Range [0 1]", program);
    check_shade(
        shading,
        &[function],
        &[(30, 10, [0; 3]), (70, 10, [204; 3])],
    );
}

#[test]
fn coons_patches_share_sides() {
    // Un parche rojo y otro pegado por cada bandera: encima, a la derecha o
    // debajo según el lado compartido.
    let first = patch(0, &outline(30, 60, 30, 60), &[RED; 4]);
    // El píxel (45, 15) queda medio píxel más cerca del azul que los otros dos.
    for (flag, inside, mixed) in [
        (1, (45, 75), [123, 0, 132]),
        (2, (75, 45), [123, 0, 132]),
        (3, (45, 15), [132, 0, 123]),
    ] {
        let mut data = first.clone();
        data.extend(shared_patch(flag));
        // En el centro del parche nuevo, a medio camino del lado heredado
        // (rojo) al lado nuevo (azul).
        check_shade(
            mesh(6, "", &data),
            &[],
            &[(45, 45, RED), (inside.0, inside.1, mixed), (5, 5, WHITE)],
        );
    }
}

/// Parche que continúa el cuadrado `(30..60)²` por el lado de `flag` y acaba
/// en azul.
fn shared_patch(flag: u8) -> Vec<u8> {
    // Puntos 5 a 12: desde el final del lado heredado hasta su principio.
    let points: [(u8, u8); 8] = match flag {
        // Hereda el lado de arriba, de (30,60) a (60,60).
        1 => [
            (60, 70),
            (60, 80),
            (60, 90),
            (50, 90),
            (40, 90),
            (30, 90),
            (30, 80),
            (30, 70),
        ],
        // Hereda el lado derecho, de (60,60) a (60,30).
        2 => [
            (70, 30),
            (80, 30),
            (90, 30),
            (90, 40),
            (90, 50),
            (90, 60),
            (80, 60),
            (70, 60),
        ],
        // Hereda el lado de abajo, de (60,30) a (30,30).
        _ => [
            (30, 20),
            (30, 10),
            (30, 0),
            (40, 0),
            (50, 0),
            (60, 0),
            (60, 10),
            (60, 20),
        ],
    };
    patch(flag, &points, &[BLUE; 2])
}

#[test]
fn coons_patch_with_curved_side_and_four_colors() {
    let mut points = outline(20, 80, 20, 80);
    // El lado de arriba se abomba hacia fuera.
    points[4].1 = 98;
    points[5].1 = 98;
    check_shade(
        mesh(6, "", &patch(0, &points, &[RED; 4])),
        &[],
        &[(50, 90, RED), (25, 90, WHITE), (50, 50, RED)],
    );
    let colors = [RED, RED, BLUE, BLUE];
    check_shade(
        mesh(6, "", &patch(0, &outline(0, 99, 0, 99), &colors)),
        &[],
        &[
            (2, 50, [250, 0, 5]),
            (50, 2, [127, 0, 128]),
            (96, 96, [7, 0, 248]),
        ],
    );
}

#[test]
fn tensor_patch_uses_its_inner_points() {
    let mut points = outline(0, 99, 0, 99);
    points.extend([(33, 33), (33, 66), (66, 66), (66, 33)]);
    let colors = [RED, RED, BLUE, BLUE];
    check_shade(
        mesh(7, "", &patch(0, &points, &colors)),
        &[],
        &[(50, 50, [127, 0, 128])],
    );
    // Los puntos interiores desplazados mueven el centro del degradado.
    let mut moved = outline(0, 99, 0, 99);
    moved.extend([(90, 33), (90, 66), (99, 66), (99, 33)]);
    let data = mesh(7, "", &patch(0, &moved, &colors));
    let image = draw("/Shading << /Sh 5 0 R >>", "/Sh sh", &[data], Mode::Fast).unwrap();
    assert!(
        pixel(&image, 50, 50)[0] > 170,
        "{:?}",
        pixel(&image, 50, 50)
    );
}

#[test]
fn coons_interior_of_a_flat_patch() {
    let mut grid = [[Point::new(0.0, 0.0); 4]; 4];
    for (i, row) in grid.iter_mut().enumerate() {
        for (j, point) in row.iter_mut().enumerate() {
            *point = Point::new(10.0 * i as f64 + 2.0 * j as f64, 7.0 * j as f64);
        }
    }
    let expected = grid;
    for (i, j) in [(1, 1), (1, 2), (2, 1), (2, 2)] {
        grid[i][j] = Point::new(-1.0, -1.0);
    }
    fill_coons_interior(&mut grid);
    for (row, want) in grid.iter().zip(expected) {
        for (a, b) in row.iter().zip(want) {
            assert!((a.x - b.x).abs() < 1e-9 && (a.y - b.y).abs() < 1e-9);
        }
    }
}

#[test]
fn patch_flag_without_a_previous_patch_is_an_error() {
    let data = mesh(6, "", &shared_patch(1));
    assert!(matches!(shade_error(data), Error::Invalid(_)));
    let bad_bits = mesh(6, "", &[]);
    let text = String::from_utf8(bad_bits).unwrap();
    let bad_bits = text
        .replace("/BitsPerFlag 8", "/BitsPerFlag 9")
        .into_bytes();
    assert!(matches!(shade_error(bad_bits), Error::Invalid(_)));
}

/// Dibuja `content` con el patrón `/P`, un sombreado axial de color liso.
fn pattern(extra: &str, shading_extra: &str, content: &str) -> Image {
    let objects = [
        format!(
            "<< /Type /Pattern /PatternType 2 {extra} /Shading << /ShadingType 2 \
             /ColorSpace /DeviceRGB /Coords [0 0 100 0] /Extend [true true] /Function 6 0 R \
             {shading_extra} >> >>"
        )
        .into_bytes(),
        ramp("1 0 0", "1 0 0"),
    ];
    draw("/Pattern << /P 5 0 R >>", content, &objects, Mode::Fast).unwrap()
}

#[test]
fn shading_pattern_matrix_ignores_the_current_matrix() {
    let image = pattern(
        "/Matrix [1 0 0 1 50 0]",
        "/BBox [0 0 20 100]",
        "2 0 0 2 0 0 cm /Pattern cs /P scn 0 0 50 50 re f",
    );
    near(&image, 60, 50, RED);
    near(&image, 40, 50, WHITE);
    near(&image, 80, 50, WHITE);
}

#[test]
fn shading_pattern_strokes_only_the_stroke() {
    let image = pattern("", "", "/Pattern CS /P SCN 10 w 20 20 60 60 re S");
    near(&image, 20, 50, RED);
    near(&image, 50, 80, RED);
    near(&image, 50, 50, WHITE);
    near(&image, 5, 5, WHITE);
}

#[test]
fn shading_pattern_fills_and_strokes_with_background() {
    let background = "/Background [0 0 1] /BBox [0 0 50 100]";
    let image = pattern(
        "",
        background,
        "/Pattern cs /P scn /Pattern CS /P SCN 10 w 20 20 60 60 re B",
    );
    near(&image, 30, 50, RED);
    near(&image, 70, 50, BLUE);
    near(&image, 80, 50, BLUE);
    near(&image, 20, 50, RED);
    near(&image, 95, 50, WHITE);
}

#[test]
fn shading_pattern_applies_its_graphics_state_and_alpha() {
    let half = [255, 128, 128];
    let image = pattern(
        "/ExtGState << /ca 0.5 >>",
        "",
        "/Pattern cs /P scn 0 0 50 50 re f",
    );
    near(&image, 25, 25, half);
    let objects = [
        b"<< /Type /Pattern /PatternType 2 /Shading << /ShadingType 2 /ColorSpace /DeviceRGB \
          /Coords [0 0 100 0] /Function 6 0 R >> >>"
            .to_vec(),
        ramp("1 0 0", "1 0 0"),
    ];
    let image = draw(
        "/Pattern << /P 5 0 R >> /ExtGState << /G << /CA 0.5 >> >>",
        "/G gs /Pattern CS /P SCN 10 w 0 50 m 100 50 l S",
        &objects,
        Mode::Fast,
    )
    .unwrap();
    near(&image, 50, 50, half);
}
