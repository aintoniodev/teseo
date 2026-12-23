use super::*;

/// Flujo zlib sin comprimir, en bloques almacenados.
pub(super) fn zlib_stored(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x78, 0x01];
    let mut chunks = data.chunks(0xffff).peekable();
    while let Some(chunk) = chunks.next() {
        let len = chunk.len() as u16;
        out.push(u8::from(chunks.peek().is_none()));
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(chunk);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &byte in data {
        a = (a + u32::from(byte)) % 65521;
        b = (b + a) % 65521;
    }
    out.extend_from_slice(&((b << 16) | a).to_be_bytes());
    out
}

/// Imagen de 40×40 con un punto de usuario por píxel.
pub(super) fn view() -> View {
    View {
        width: 40,
        height: 40,
        page_to_pixel: Matrix {
            a: 1.0,
            b: 0.0,
            c: 0.0,
            d: -1.0,
            e: 0.0,
            f: 40.0,
        },
    }
}

/// Puntos en rejilla de medio punto, de `side` por lado.
fn grid(x0: f64, y0: f64, side: usize) -> String {
    let mut out = String::new();
    for j in 0..side {
        for i in 0..side {
            let (x, y) = (x0 + i as f64 * 0.5, y0 + j as f64 * 0.5);
            // Varias formas del mismo número y separadores distintos.
            let sep = if (i + j) % 3 == 0 { "\n" } else { " " };
            out.push_str(&format!("{x:.1} +{y} m{sep}{x:.2} {y:.3} l{sep}S\n"));
        }
    }
    out
}

/// Página con dos colores, recorte, trampa de extremo cuadrado y una cápsula.
fn content() -> String {
    let mut text =
        String::from("1 0 0 1 0 0 cm\nq 2 2 m 30 2 l 30 30 l 2 30 l h W n 1 0 0 RG 1 w 1 J\n");
    text.push_str(&grid(0.0, 0.0, 40));
    text.push_str("Q\n/DeviceRGB CS 0 0 1 SC 1 w 1 J\n");
    text.push_str(&grid(12.0, 12.0, 16));
    text.push_str("0 G 8 w 2 J 35 35 m 35 35 l S\n0 J 35 5 m 35 5 l S\n");
    text.push_str("0 1 0 RG 2 w 1 J 4 35 m 20 35 l S\n");
    text
}

pub(super) fn pixel(image: &[u8], x: usize, y: usize) -> [u8; 3] {
    let at = (y * 40 + x) * 3;
    [image[at], image[at + 1], image[at + 2]]
}

/// Lo dibuja entregando los trozos de `size` bytes en el orden dado.
pub(super) fn draw_chunked(text: &str, size: usize, reverse: bool) -> Option<Vec<u8>> {
    let canvas = Canvas::new(40, 40);
    let run = Run::new(&canvas, view().page_to_pixel);
    let mut chunks: Vec<(u64, &[u8])> = text
        .as_bytes()
        .chunks(size)
        .enumerate()
        .map(|(i, c)| ((i * size) as u64, c))
        .collect();
    if reverse {
        chunks.reverse();
    }
    for (at, data) in chunks {
        run.chunk(at, data);
    }
    run.finish()
}

#[test]
fn dots_paint_in_order_with_clip_caps_and_capsules() {
    let raw = zlib_stored(content().as_bytes());
    let image = render(&[&raw], &view()).expect("la ruta lo sabe dibujar");
    let rgb = &image.rgb;
    assert_eq!(pixel(rgb, 8, 40 - 9), [255, 0, 0]);
    assert_eq!(pixel(rgb, 15, 40 - 15), [0, 0, 255], "lo posterior tapa");
    assert_eq!(pixel(rgb, 32, 40 - 10), [255, 255, 255], "recortado");
    assert_eq!(
        pixel(rgb, 35, 40 - 35),
        [255, 255, 255],
        "extremo cuadrado sin largo"
    );
    assert_eq!(
        pixel(rgb, 35, 40 - 5),
        [255, 255, 255],
        "extremo plano sin largo"
    );
    assert_eq!(pixel(rgb, 10, 40 - 35), [0, 255, 0], "cápsula");
}

#[test]
fn chunk_size_and_order_do_not_change_the_image() {
    let text = content();
    let whole = draw_chunked(&text, text.len(), false).unwrap();
    for size in [7, 61, 1000, 4097] {
        for reverse in [false, true] {
            assert_eq!(
                draw_chunked(&text, size, reverse).as_ref(),
                Some(&whole),
                "{size} {reverse}"
            );
        }
    }
}

#[test]
fn split_streams_join_with_a_blank() {
    let text = content();
    let cut = text.find(" m ").unwrap() + 400;
    let cut = cut + text[cut..].find(' ').unwrap();
    let (a, b) = (
        zlib_stored(&text.as_bytes()[..cut]),
        zlib_stored(&text.as_bytes()[cut + 1..]),
    );
    let one = render(&[&zlib_stored(text.as_bytes())], &view()).unwrap();
    let two = render(&[&a, &b], &view()).unwrap();
    assert_eq!(one.rgb, two.rgb);
}

#[test]
fn anything_it_cannot_draw_falls_back() {
    let dots = grid(1.0, 1.0, 20);
    for odd in [
        "[2 1] 0 d 1 1 m 9 9 l S",
        "/GS0 gs",
        "1 1 39 39 re B",
        "0 J 0.01 w 1 1 m 9 9 l S",
        "2 0 0 1 0 0 cm 1 1 m 1 1 l S",
        "1 J 0 w 1 1 m 1 1 l S",
        "1 J 0.15 w 1 1 m 9 9 l S",
        "1 J 1 1 m 5 5 l 9 1 l S",
        "0 0 m 9 0 l 5 9 l h W n",
        "Q",
    ] {
        let raw = zlib_stored(format!("1 J\n{dots}\n{odd}\n").as_bytes());
        assert!(render(&[&raw], &view()).is_none(), "{odd}");
    }
}

#[test]
fn a_colour_space_starts_black() {
    for space in ["DeviceGray", "DeviceRGB", "DeviceCMYK"] {
        let text = format!("/{space} CS 1 J 4 w\n{}", "10 10 m 10 10 l S\n".repeat(220));
        let raw = zlib_stored(text.as_bytes());
        let image = render(&[&raw], &view()).expect(space);
        // El negro de CMYK es solo tinta negra: no llega al negro de pantalla.
        let black = if space == "DeviceCMYK" {
            [35, 31, 32]
        } else {
            [0, 0, 0]
        };
        assert_eq!(pixel(&image.rgb, 10, 40 - 10), black, "{space}");
    }
}

#[test]
fn a_chunk_that_never_arrives_gives_the_page_up() {
    let text = content();
    let canvas = Canvas::new(40, 40);
    let run = Run::new(&canvas, view().page_to_pixel);
    run.chunk(100_000, text.as_bytes());
    assert!(run.finish().is_none());
}

/// Sin margen por delante del turno solo se entrega el trozo más viejo: con
/// las entregas partidas en varios trozos y varios hilos, ninguno puede
/// quedarse esperando a otro que no llega.
#[test]
fn with_no_room_ahead_the_reading_still_ends() {
    // El número de hilos va por entorno: con dos no se llegaba a bloquear.
    let exe = std::env::current_exe().expect("ruta de la prueba");
    for threads in ["2", "4", "10"] {
        let output = std::process::Command::new(&exe)
            .args(["--exact", "render::fast::dots::tests::no_room_ahead_probe"])
            .args(["--ignored", "--nocapture"])
            .env("TESEO_THREADS", threads)
            .output()
            .expect("lanzar la sonda");
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && text.contains("1 passed"),
            "con {threads} hilos: {text}{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
#[ignore = "la lanza `with_no_room_ahead_the_reading_still_ends`"]
fn no_room_ahead_probe() {
    let text = format!("{}{}", content(), grid(0.0, 0.0, 40).repeat(300));
    let raw = zlib_stored(text.as_bytes());
    let canvas = Canvas::new(40, 40);
    let mut run = Run::new(&canvas, view().page_to_pixel);
    run.max_ahead = 0;
    assert!(read_all(&run, &[&raw]));
    let tight = run.finish().expect("sin renuncias");
    let whole = render(&[&raw], &view()).unwrap();
    assert_eq!(tight, whole.rgb);
}

/// Contenidos que antes se dibujaban o no según por dónde cayeran los cortes:
/// muchos operadores por trozo, y tramos de más de un megabyte sin ningún `S`.
fn dense_contents() -> [String; 5] {
    let dots = "10 10 m 10 10 l S\n".repeat(220);
    let start = format!("1 J 4 w {dots}");
    [
        format!("{start}{}", "0 0 0 RG 10 10 m 10 10 l S\n".repeat(320_000)),
        format!("{start}{}20 20 m 20 20 l S\n", "q Q ".repeat(1_500_000)),
        format!(
            "{start}{}20 20 m 20 20 l S\n",
            "1 0 0 RG q 5 w Q\n".repeat(200_000)
        ),
        format!("{start}20{}20 m 20 20 l S\n", " ".repeat(3 << 20)),
        // Cada figura de otra clase abre una racha, y detrás un operador.
        format!(
            "{start}{}20 20 m 20 20 l S\n",
            "90 90 1 1 re f 90 90 m 91 90 l 90 91 l f\n".repeat(20_000) + "1 j "
        ),
    ]
}

#[test]
fn dense_content_does_not_depend_on_the_thread_count() {
    let exe = std::env::current_exe().expect("ruta de la prueba");
    for threads in ["1", "2", "3", "4", "10", "24"] {
        let output = std::process::Command::new(&exe)
            .args(["--exact", "render::fast::dots::tests::dense_probe"])
            .args(["--ignored", "--nocapture"])
            .env("TESEO_THREADS", threads)
            .output()
            .expect("lanzar la sonda");
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && text.contains("1 passed"),
            "con {threads} hilos: {text}{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
#[ignore = "la lanza `dense_content_does_not_depend_on_the_thread_count`"]
fn dense_probe() {
    for (n, text) in dense_contents().iter().enumerate() {
        let raw = zlib_stored(text.as_bytes());
        let image = render(&[&raw], &view()).unwrap_or_else(|| panic!("renuncia en {n}"));
        assert_eq!(pixel(&image.rgb, 10, 40 - 10), [0; 3], "{n}");
        // En el primero no hay segundo punto; en el tercero el color es rojo.
        let second = [[255; 3], [0; 3], [255, 0, 0], [0; 3], [0; 3]][n];
        assert_eq!(pixel(&image.rgb, 20, 40 - 20), second, "{n}");
        // Entero de una vez, o en trozos de un tamaño cualquiera.
        let size = 300_007 + n;
        assert_eq!(
            draw_chunked(text, size, false).as_ref(),
            Some(&image.rgb),
            "{n}"
        );
    }
}

#[test]
fn dots_finer_than_a_sample_still_show() {
    // Rejilla de puntos de 0,08 px: entre varios no cubren ningún centro de
    // muestra en una fila, y uno suelto casi nunca.
    let dots = "10 10 m 10 10 l S\n".repeat(220);
    let text = format!("1 J 0.01 w\n{dots}30.001 30.001 m 30.001 30.001 l S\n");
    let raw = zlib_stored(text.as_bytes());
    let image = render(&[&raw], &view()).expect("también los finísimos");
    for (x, y) in [(10, 30), (30, 9)] {
        let [r, g, b] = pixel(&image.rgb, x, y);
        assert_eq!([r, g, b], [251; 3], "una muestra de 64 en {x},{y}");
    }
    assert_eq!(pixel(&image.rgb, 20, 20), [255; 3]);
}

#[test]
fn a_dense_field_of_tiny_dots_is_solid() {
    let mut text = String::from("1 J 0.15 w\n");
    for j in 0..200 {
        for i in 0..200 {
            let (x, y) = (10.0 + f64::from(i) * 0.05, 10.0 + f64::from(j) * 0.05);
            text.push_str(&format!("{x:.2} {y:.2} m {x:.2} {y:.2} l S\n"));
        }
    }
    let raw = zlib_stored(text.as_bytes());
    let image = render(&[&raw], &view()).expect("también los finísimos");
    assert_eq!(pixel(&image.rgb, 15, 40 - 15), [0; 3]);
    assert_eq!(pixel(&image.rgb, 25, 40 - 15), [255; 3]);
}
