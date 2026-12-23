//! Pruebas diferenciales del intérprete directo frente al lector general.
//!
//! Cada caso genera al azar un contenido con los operadores que el directo
//! acepta, lo parte en varios flujos por puntos al azar (también dentro de
//! una pieza léxica) y lo dibuja con bloques diminutos, para que el estado
//! cruce muchos bloques y la suposición del estado inicial falle a menudo.
//! El dibujo final, en flujo o por la escena si el flujo se abandona, debe
//! ser idéntico byte a byte al del lector general, con 1, 4 y 10 hilos.

use super::{
    BandLayout, GlyphBBoxes, Measurer, SIMPLE_BAND_HEIGHT, StreamBands, StreamTuning,
    assemble_bands, draw_prepared, prepare_chunk, render_streaming_tuned,
};
use crate::content::parallel::{Measure, last_stream_phases};
use crate::document::Document;
use crate::image::Image;
use crate::pages::{PageInfo, PageTree};
use crate::view::View;

const THREADS: [usize; 3] = [1, 4, 10];
const SIDE: u32 = 96;

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }

    fn pick<'s>(&mut self, items: &[&'s str]) -> &'s str {
        items[self.below(items.len() as u64) as usize]
    }

    /// Número entre `lo` y `hi`, escrito de varias maneras.
    fn num(&mut self, lo: f64, hi: f64) -> String {
        let v = lo + (hi - lo) * (self.below(10_000) as f64 / 10_000.0);
        match self.below(6) {
            0 => format!("{}", v.round() as i64),
            1 => format!("{v:.1}"),
            2 => format!("{v:.3}"),
            3 if v.abs() < 1.0 => format!("{v:.2}").replace("0.", "."),
            4 if v >= 0.0 => format!("+{v:.2}"),
            _ => format!("{v:.2}"),
        }
    }

    fn unit(&mut self) -> String {
        self.num(0.0, 1.0)
    }
}

/// Perfil de un caso: qué se mezcla en el contenido.
#[derive(Clone, Copy)]
struct Profile {
    /// Más operadores de estado y texto que cruzan bloques.
    stateful: bool,
    /// Operadores que el directo no conoce.
    unknown: bool,
    /// Comentarios y cadenas con operadores, saltos de línea, `%` y
    /// paréntesis: donde un corte descuidado dibuja mal.
    syntax: bool,
}

struct Gen {
    rng: Rng,
    out: String,
    splits: Vec<usize>,
    profile: Profile,
    depth: usize,
    in_text: bool,
    in_path: bool,
    /// Por nivel de `q`: hay guiones o giro, y el flujo no sabe trazar.
    styled: Vec<bool>,
    /// Caso con `sc` sin fijar antes el espacio y trazos que no son
    /// rectángulos: casi siempre acaba fuera del flujo.
    loose: bool,
    /// El trazado abierto solo tiene rectángulos: el flujo sabe trazarlo.
    rects_only: bool,
}

impl Gen {
    /// Escribe un operador con sus operandos y anota dónde se puede partir
    /// el contenido entre flujos: entre piezas léxicas, también entre
    /// operandos, nunca dentro de una cadena.
    fn op(&mut self, text: &str) {
        let start = self.out.len();
        self.out.push_str(text);
        self.out.push(if self.rng.chance(80) { ' ' } else { '\n' });
        if !text.contains(['(', '<', '[']) {
            let inner = text.match_indices(' ').map(|(i, _)| start + i + 1);
            self.splits.extend(inner);
        }
        self.splits.push(self.out.len());
    }

    fn point(&mut self) -> String {
        format!(
            "{} {}",
            self.rng.num(-20.0, 220.0),
            self.rng.num(-20.0, 170.0)
        )
    }

    fn path_piece(&mut self) {
        if !self.in_path || self.rng.chance(20) {
            if !self.in_path {
                self.rects_only = true;
            }
            let op = if self.rng.chance(60) {
                let (p, w, h) = (
                    self.point(),
                    self.rng.num(2.0, 80.0),
                    self.rng.num(2.0, 60.0),
                );
                format!("{p} {w} {h} re")
            } else {
                self.rects_only = false;
                format!("{} m {} l", self.point(), self.point())
            };
            self.op(&op);
            self.in_path = true;
            return;
        }
        self.rects_only = false;
        // `v` justo tras un corte de bloque, con el trazado abierto, hace
        // ceder al directo: se usa poco para que la mayoría llegue al final.
        let op = match self.rng.below(40) {
            0..=1 => format!("{} {} {} c", self.point(), self.point(), self.point()),
            2 => format!("{} {} v", self.point(), self.point()),
            3..=4 => format!("{} {} y", self.point(), self.point()),
            5..=6 => "h".to_string(),
            // Racha de `l`, con los separadores que prueba el atajo del léxico.
            7..=14 => {
                let mut run = format!("{} l", self.point());
                for _ in 0..=self.rng.below(6) {
                    let gap = self.rng.pick(&[" ", "\n", "\r\n", "  ", " %l\n", "\t"]);
                    run = format!("{run}{gap}{} l", self.point());
                }
                run
            }
            _ => format!("{} l", self.point()),
        };
        self.op(&op);
    }

    fn paint(&mut self) {
        // Trazar algo que no sean rectángulos abandona el flujo: se hace
        // pocas veces, para que la mayoría de casos lleguen al final.
        let plain = self.rects_only && !self.styled.iter().any(|&odd| odd);
        let op = if plain || (self.loose && self.rng.chance(3)) {
            self.rng
                .pick(&["f", "F", "f*", "S", "s", "B", "B*", "b", "b*", "n"])
        } else {
            self.rng.pick(&["f", "F", "f*", "n"])
        };
        self.op(op);
        self.in_path = false;
    }

    fn color(&mut self) {
        let (r, g, b, k) = (
            self.rng.unit(),
            self.rng.unit(),
            self.rng.unit(),
            self.rng.unit(),
        );
        // `sc` sin espacio fijado se supone por el número de operandos; si
        // no cuadra con el espacio real, el directo cede al general.
        let op = match self.rng.below(40) {
            0..=3 => format!("{r} {g} {b} RG"),
            4..=5 => format!("{r} g"),
            6..=7 => format!("{r} G"),
            8..=9 => format!("{r} {g} {b} {k} k"),
            10..=11 => format!("{r} {g} {b} {k} K"),
            12..=13 => format!("/DeviceRGB cs {r} {g} {b} sc"),
            14..=15 => format!("/DeviceGray CS {r} SC"),
            16..=17 => format!("/DeviceCMYK cs {r} {g} {b} {k} scn"),
            18 => "/DeviceRGB CS".to_string(),
            19 if self.loose => format!("{r} {g} {b} scn"),
            20 if self.loose => format!("{r} SCN"),
            _ => format!("{r} {g} {b} rg"),
        };
        self.op(&op);
    }

    fn style(&mut self) {
        let op = match self.rng.below(7) {
            0 => format!("{} J", self.rng.below(3)),
            1 => format!("{} j", self.rng.below(3)),
            2 => format!("{} M", self.rng.num(1.0, 12.0)),
            3 if self.rng.chance(30) => {
                self.mark_styled();
                let (on, off) = (self.rng.num(1.0, 9.0), self.rng.num(1.0, 9.0));
                format!("[{on} {off}] {} d", self.rng.num(0.0, 4.0))
            }
            3 | 4 => "[] 0 d".to_string(),
            5 => format!("{} i /Perceptual ri", self.rng.num(0.0, 2.0)),
            _ => format!("{} w", self.rng.num(0.3, 6.0)),
        };
        self.op(&op);
    }

    fn mark_styled(&mut self) {
        if let Some(top) = self.styled.last_mut() {
            *top = true;
        }
    }

    fn save_restore(&mut self) {
        if self.depth > 0 && self.rng.chance(50) {
            self.op("Q");
            self.depth -= 1;
            self.styled.pop();
        } else if self.depth < 6 {
            self.op("q");
            self.depth += 1;
            let top = self.styled.last().copied().unwrap_or(false);
            self.styled.push(top);
        }
    }

    fn transform(&mut self) {
        let op = match self.rng.below(3) {
            0 => format!(
                "1 0 0 1 {} {} cm",
                self.rng.num(-30.0, 30.0),
                self.rng.num(-30.0, 30.0)
            ),
            1 => {
                let scale = self.rng.num(0.5, 1.5);
                format!("{scale} 0 0 {scale} 0 0 cm")
            }
            _ if self.rng.chance(30) => {
                self.mark_styled();
                format!(".9 .3 -.3 .9 {} 0 cm", self.rng.num(-10.0, 10.0))
            }
            _ => format!("1 0 0 -1 0 {} cm", self.rng.num(100.0, 150.0)),
        };
        self.op(&op);
    }

    /// Comentario con operadores que dibujarían algo si se leyeran.
    fn comment(&mut self) {
        let text = self.rng.pick(&[
            "% 1 0 0 rg 0 0 200 150 re f ",
            "% ( sin cerrar 0 g 10 10 90 90 re f ",
            "%q 3 w 0 0 m 200 150 l S Q ) ",
            "% <AB 0 0 200 150 re f ",
        ]);
        self.out.push_str(text);
        self.out.push(if self.rng.chance(50) { '\r' } else { '\n' });
        self.splits.push(self.out.len());
    }

    fn string(&mut self) -> String {
        let variants = if self.profile.syntax { 9 } else { 5 };
        match self.rng.below(variants) {
            5 => "(0 0 200 150 re f\n0 g S % f )".to_string(),
            6 => "(a (b (0 0 m f) c) re f \\) n \\( h % (x) S )".to_string(),
            7 => "(% 1 0 0 rg\r\n0 0 9 9 re f)".to_string(),
            8 => "( l f S n re h \\\n f g G w )".to_string(),
            0 => "(a\\(b\\)c\\101 x)".to_string(),
            1 => "<48 656C6c6F2>".to_string(),
            2 => "(line\nbreak)".to_string(),
            _ => format!("(Teseo {})", self.rng.below(1000)),
        }
    }

    fn text_param(&mut self) {
        let op = match self.rng.below(8) {
            0 => format!("{} Tc", self.rng.num(-1.0, 3.0)),
            1 => format!("{} Tw", self.rng.num(-1.0, 5.0)),
            2 => format!("{} Tz", self.rng.num(50.0, 150.0)),
            3 => format!("{} TL", self.rng.num(5.0, 20.0)),
            4 => format!("{} Ts", self.rng.num(-3.0, 3.0)),
            5 => format!("{} Tr", if self.rng.chance(80) { 0 } else { 3 }),
            6 => format!("/F{} {} Tf", 1 + self.rng.below(2), self.rng.num(4.0, 24.0)),
            _ => format!("/F1 {} Tf", self.rng.num(6.0, 14.0)),
        };
        self.op(&op);
    }

    fn text_show(&mut self) {
        let s = self.string();
        let op = match self.rng.below(9) {
            0 => format!("{} Td {s} Tj", self.point()),
            1 => format!(
                "{} {} TD",
                self.rng.num(-5.0, 30.0),
                self.rng.num(-20.0, 5.0)
            ),
            2 => format!("1 0 0 1 {} Tm", self.point()),
            3 => "T*".to_string(),
            4 => format!("[{s} -{} (x) 200 {s}] TJ", self.rng.below(400)),
            5 => format!("{s} '"),
            6 => format!(
                "{} {} {s} \"",
                self.rng.num(0.0, 2.0),
                self.rng.num(0.0, 1.0)
            ),
            _ => format!("{s} Tj"),
        };
        self.op(&op);
    }

    fn text(&mut self) {
        if !self.in_text {
            self.op("BT");
            self.in_text = true;
        }
        match self.rng.below(10) {
            0..=3 => self.text_param(),
            4..=8 => self.text_show(),
            _ => {
                self.op("ET");
                self.in_text = false;
            }
        }
    }

    fn marked(&mut self) {
        let op = self.rng.pick(&[
            "/Tag BMC",
            "EMC",
            "/Tag /Props BDC",
            "/Tag MP",
            "/Tag /Props DP",
        ]);
        self.op(op);
    }

    fn unknown(&mut self) {
        let op = self.rng.pick(&[
            "W n",
            "W* n",
            "/G0 gs",
            "2 Tr",
            "/Missing Do",
            "1 0 0 1 0 0 d1",
        ]);
        self.op(op);
    }

    fn piece(&mut self) {
        let roll = self.rng.below(100);
        let state = if self.profile.stateful { 25 } else { 0 };
        match roll {
            _ if self.profile.unknown && roll < 1 => self.unknown(),
            0..=34 => self.path_piece(),
            35..=49 => self.paint(),
            50..=59 => self.color(),
            60..=64 => self.save_restore(),
            65..=67 => self.transform(),
            68..=73 => self.style(),
            74..=95 => self.text(),
            _ => self.marked(),
        }
        if self.profile.syntax && self.rng.chance(4) {
            self.comment();
        }
        if self.rng.below(100) < state {
            match self.rng.below(5) {
                0 => self.save_restore(),
                1 => self.transform(),
                2 => self.style(),
                3 => self.color(),
                _ => self.text(),
            }
        }
    }
}

/// Contenido al azar y los puntos por los que se puede partir en flujos.
fn generate(seed: u64, profile: Profile) -> (Vec<u8>, Vec<usize>) {
    let mut rng = Rng::new(seed);
    let count = 100 + rng.below(900) as usize;
    let loose = rng.chance(25);
    let mut generator = Gen {
        loose,
        styled: vec![false],
        rng,
        // Con una fuente desde el principio, ningún `Q` deja el texto sin ella.
        out: "/F1 10 Tf ".to_string(),
        splits: Vec::new(),
        profile,
        depth: 0,
        in_text: false,
        in_path: false,
        rects_only: true,
    };
    for _ in 0..count {
        generator.piece();
    }
    (generator.out.into_bytes(), generator.splits)
}

fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for &byte in data {
        a = (a + u32::from(byte)) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

/// zlib con bloques guardados, partidos en trozos al azar.
fn zlib_stored(data: &[u8], rng: &mut Rng) -> Vec<u8> {
    let mut out = vec![0x78, 0x01];
    let mut rest = data;
    loop {
        let take = rest.len().min(1 + rng.below(3000) as usize);
        let (chunk, tail) = rest.split_at(take);
        out.push(u8::from(tail.is_empty()));
        let len = chunk.len() as u16;
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(chunk);
        rest = tail;
        if rest.is_empty() {
            break;
        }
    }
    out.extend_from_slice(&adler32(data).to_be_bytes());
    out
}

fn classic_pdf(objects: &[Vec<u8>]) -> Vec<u8> {
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (i, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n", objects.len() + 1).as_bytes());
    out.extend_from_slice(b"0000000000 65535 f \n");
    for offset in offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    let size = objects.len() + 1;
    out.extend_from_slice(
        format!("trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").as_bytes(),
    );
    out
}

/// PDF de una página con el contenido partido en flujos por algunos de los
/// puntos `splits`. `damage` estropea el último flujo comprimido.
fn page_pdf(content: &[u8], splits: &[usize], rng: &mut Rng, damage: bool) -> Vec<u8> {
    let mut cuts: Vec<usize> = Vec::new();
    if !splits.is_empty() {
        for _ in 0..rng.below(4) {
            cuts.push(splits[rng.below(splits.len() as u64) as usize]);
        }
    }
    cuts.sort_unstable();
    cuts.dedup();
    cuts.retain(|&cut| cut > 0 && cut < content.len());
    let parts = cuts.len() + 1;
    cuts.insert(0, 0);
    cuts.push(content.len());
    let first = 6;
    let refs: Vec<String> = (0..parts).map(|i| format!("{} 0 R", first + i)).collect();
    let widths: Vec<String> = (32..127)
        .map(|c| (400 + (c * 7) % 300).to_string())
        .collect();
    let mut objects = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 150] /Contents [{}] /Resources \
             << /Font << /F1 4 0 R /F2 5 0 R >> /ExtGState << /G0 << /ca 0.5 >> >> >> >>",
            refs.join(" ")
        )
        .into_bytes(),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
        format!(
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /FirstChar 32 \
             /LastChar 126 /Widths [{}] >>",
            widths.join(" ")
        )
        .into_bytes(),
    ];
    for (i, window) in cuts.windows(2).enumerate() {
        let mut data = zlib_stored(&content[window[0]..window[1]], rng);
        if damage && i + 1 == parts {
            let at = 2 + rng.below(data.len() as u64 - 2) as usize;
            data[at] ^= 0x5A;
        }
        let mut body = format!(
            "<< /Length {} /Filter /FlateDecode >>\nstream\n",
            data.len()
        )
        .into_bytes();
        body.extend_from_slice(&data);
        body.extend_from_slice(b"\nendstream");
        objects.push(body);
    }
    classic_pdf(&objects)
}

fn raw_contents<'d>(doc: &'d Document, page: &PageInfo) -> Vec<&'d [u8]> {
    page.contents
        .iter()
        .map(|reference| {
            let obj = doc.resolve(*reference).unwrap();
            let stream = obj.as_stream().unwrap().clone();
            doc.raw_stream(&stream).unwrap()
        })
        .collect()
}

/// Referencia: la escena entera del lector general, dibujada de una vez
/// con las mismas bandas que el flujo. `Ok(None)` si esas bandas no saben
/// dibujarla; `Err` si el lector general falla.
fn reference_image(doc: &Document, page: &PageInfo, view: &View) -> Result<Option<Image>, String> {
    let mut scene = crate::content::build_scene(doc, page).map_err(|e| format!("{e:?}"))?;
    let ops = std::mem::take(&mut scene.nodes[0].ops);
    let glyph_bbox = GlyphBBoxes::all_winansi(true).unwrap();
    let count = (view.height as usize).div_ceil(SIMPLE_BAND_HEIGHT);
    let pool = crate::content::parallel::render::new_scene_pool();
    let measurer = Measurer {
        view,
        glyph_bbox: &glyph_bbox,
        layout: BandLayout {
            height: SIMPLE_BAND_HEIGHT,
            count,
        },
    };
    let Some(prepared) = prepare_chunk(scene, ops, None, measurer, &pool, None, None) else {
        return Ok(None);
    };
    let mut bands = StreamBands::new(view, 0, count, 1, SIMPLE_BAND_HEIGHT);
    if !draw_prepared(&mut bands, &prepared, &glyph_bbox, view) {
        return Ok(None);
    }
    Ok(assemble_bands(
        view,
        count,
        SIMPLE_BAND_HEIGHT,
        vec![bands.finish()],
    ))
}

/// Lo que se vio en una tanda de casos.
#[derive(Default, Debug)]
struct Tally {
    cases: usize,
    /// Casos dibujados en flujo por el directo, con un hilo.
    direct: usize,
    /// Casos dibujados en flujo por el general, para comparar.
    general: usize,
    redone: u64,
}

fn same(a: &Image, b: &Image) -> bool {
    a.width == b.width && a.height == b.height && a.rgb == b.rgb
}

/// Comprueba un dibujo en flujo contra la referencia: si sale, debe ser
/// idéntico. Si no sale, el programa dibuja la escena general, la referencia.
fn check_streamed(label: &str, got: Option<&Image>, expected: &Result<Option<Image>, String>) {
    let Some(got) = got else {
        return;
    };
    match expected {
        Ok(Some(expected)) => assert!(same(expected, got), "{label}: el dibujo difiere"),
        Ok(None) => panic!("{label}: dibuja en flujo lo que la referencia no sabe dibujar"),
        Err(e) => panic!("{label}: dibuja en flujo lo que el lector general rechaza: {e}"),
    }
}

#[test]
fn the_direct_reader_draws_embedded_truetype_but_not_substitutes() {
    let content = "BT /F1 9 Tf 2 50 Td (Sustituida) Tj ET\n".repeat(40);
    let packed = zlib_stored(content.as_bytes(), &mut Rng::new(1));
    let mut stream = format!(
        "<< /Filter /FlateDecode /Length {} >>\nstream\n",
        packed.len()
    )
    .into_bytes();
    stream.extend_from_slice(&packed);
    stream.extend_from_slice(b"\nendstream");
    let page = "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents 4 0 R \
                /Resources << /Font << /F1 5 0 R >> >> >>";
    let program = include_bytes!("../../../../assets/liberation-sans/LiberationSans-Regular.ttf");
    let mut file = format!("<< /Length {} >>\nstream\n", program.len()).into_bytes();
    file.extend_from_slice(program);
    file.extend_from_slice(b"\nendstream");
    let fonts = [
        ("/Type1 /BaseFont /Helvetica", true),
        ("/Type1 /BaseFont /Times-BoldItalic", false),
        // Incrustada: la dibuja el directo con sus contornos, no con los de la
        // Helvetica incluida, diga lo que diga su nombre.
        ("/TrueType /BaseFont /Helvetica /FontDescriptor 6 0 R", true),
    ];
    for (font, expected) in fonts {
        let pdf = classic_pdf(&[
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            page.into(),
            stream.clone(),
            format!("<< /Type /Font /Subtype {font} >>").into_bytes(),
            b"<< /Type /FontDescriptor /FontName /Helvetica /Flags 32 /FontFile2 7 0 R >>".to_vec(),
            file.clone(),
        ]);
        let doc = Document::from_bytes(pdf).unwrap();
        let tree = PageTree::open(&doc).unwrap();
        let page = tree.page(&doc, 1).unwrap();
        let view = View::new(&page, SIDE);
        let tuning = StreamTuning {
            threads: 1,
            direct: true,
            block: 1 << 20,
            min_ops: 0,
            early_min_ops: 0,
            ..StreamTuning::default()
        };
        let raws = raw_contents(&doc, &page);
        let (_, direct) = render_streaming_tuned(&doc, &page, &raws, &view, tuning);
        assert_eq!(direct, expected, "{font}");
    }
}

/// Compara el directo con la escena general en un caso, con bloques de
/// tamaño al azar y todos los umbrales a cero.
fn check_case(
    seed: u64,
    profile: Profile,
    mutate: impl Fn(&mut Vec<u8>, &mut Rng) -> bool,
) -> Tally {
    let mut rng = Rng::new(seed ^ 0xD1CE);
    let (mut content, mut splits) = generate(seed, profile);
    let damage = mutate(&mut content, &mut rng);
    if content.len() != splits.last().copied().unwrap_or(0) {
        // Contenido retocado: los puntos de corte ya no valen.
        splits.clear();
    }
    let pdf = page_pdf(&content, &splits, &mut rng, damage);
    let doc = Document::from_bytes(pdf).unwrap();
    let tree = PageTree::open(&doc).unwrap();
    let page = tree.page(&doc, 1).unwrap();
    let view = View::new(&page, SIDE);
    let raws = raw_contents(&doc, &page);
    let expected = reference_image(&doc, &page, &view);
    let base = StreamTuning {
        threads: 1,
        direct: false,
        block: 1 << 20,
        min_ops: 0,
        early_min_ops: 0,
        ..StreamTuning::default()
    };
    let (general, _) = render_streaming_tuned(&doc, &page, &raws, &view, base);
    check_streamed(
        &format!("semilla {seed}, general"),
        general.as_ref(),
        &expected,
    );
    let block = 16 + rng.below(1500) as usize;
    let mut tally = Tally {
        cases: 1,
        general: usize::from(general.is_some()),
        ..Tally::default()
    };
    let mut drawn = false;
    for threads in THREADS {
        let tuning = StreamTuning {
            threads,
            direct: true,
            block,
            ..base
        };
        let (got, direct) = render_streaming_tuned(&doc, &page, &raws, &view, tuning);
        tally.redone += last_stream_phases().redone;
        let label =
            format!("semilla {seed}, {threads} hilos, bloques de {block}, directo {direct}");
        check_streamed(&label, got.as_ref(), &expected);
        // Lo que se dibuja con un hilo se dibuja con cualquier número.
        assert!(got.is_some() || !drawn, "{label}: no se dibuja en flujo");
        drawn |= threads == 1 && got.is_some();
        if threads == 1 && direct && got.is_some() {
            tally.direct += 1;
        }
    }
    tally
}

fn run_cases(
    seeds: std::ops::Range<u64>,
    profile: Profile,
    mutate: impl Fn(&mut Vec<u8>, &mut Rng) -> bool + Copy,
) -> Tally {
    let mut total = Tally::default();
    for seed in seeds {
        let tally = check_case(seed, profile, mutate);
        total.cases += tally.cases;
        total.direct += tally.direct;
        total.general += tally.general;
        total.redone += tally.redone;
    }
    eprintln!("{total:?}");
    total
}

fn intact(_: &mut Vec<u8>, _: &mut Rng) -> bool {
    false
}

#[test]
fn direct_matches_general_on_random_content() {
    let profile = Profile {
        stateful: false,
        unknown: false,
        syntax: false,
    };
    let tally = run_cases(0..60, profile, intact);
    assert!(
        tally.direct * 2 >= tally.cases,
        "el directo se usó poco: {tally:?}"
    );
}

#[test]
fn direct_matches_general_with_state_across_blocks() {
    let profile = Profile {
        stateful: true,
        unknown: false,
        syntax: false,
    };
    let tally = run_cases(1000..1060, profile, intact);
    assert!(
        tally.direct * 2 >= tally.cases,
        "el directo se usó poco: {tally:?}"
    );
    assert!(tally.redone > 0, "ningún bloque se repitió: {tally:?}");
}

#[test]
fn direct_falls_back_on_unknown_operators() {
    let profile = Profile {
        stateful: true,
        unknown: true,
        syntax: false,
    };
    run_cases(2000..2050, profile, intact);
}

#[test]
fn direct_matches_general_with_strings_and_comments() {
    let profile = Profile {
        stateful: true,
        unknown: false,
        syntax: true,
    };
    let tally = run_cases(4000..4120, profile, intact);
    assert!(tally.direct > 0, "el directo no se usó: {tally:?}");
}

/// Recorta el contenido, mete basura o estropea el flujo comprimido.
fn malform(content: &mut Vec<u8>, rng: &mut Rng) -> bool {
    match rng.below(5) {
        0 => {
            let at = rng.below(content.len() as u64) as usize;
            content.truncate(at);
        }
        1 => {
            let at = rng.below(content.len() as u64) as usize;
            let junk = rng.pick(&["] ", "(open ", "<4G> ", "/ ", "1 2 re ", "{ ", "Q Q Q "]);
            content.splice(at..at, junk.bytes());
        }
        2 => return true,
        3 => content.extend_from_slice(b" 1 2 3"),
        _ => {
            let at = rng.below(content.len() as u64) as usize;
            content[at] = b"()[]<>%/"[rng.below(8) as usize];
        }
    }
    false
}

#[test]
fn direct_matches_general_on_malformed_content() {
    let profile = Profile {
        stateful: true,
        unknown: false,
        syntax: false,
    };
    run_cases(3000..3060, profile, malform);
}

/// Operadores neutros que dejan cortar el bloque varias veces seguidas.
const FILLER: &str = "0 0 m 1 1 l n 0 0 m 1 1 l n 0 0 m 1 1 l n 0 0 m 1 1 l n ";

/// Rellenos que alargan el trazado abierto en vez de acabarlo.
const LINE_FILLER: &str = "60 12 l 60 14 l 60 16 l 60 18 l 60 20 l ";
const RECT_FILLER: &str = "14 10 2 2 re 18 10 2 2 re 22 10 2 2 re 26 10 2 2 re ";

/// Contenidos en los que un bloque lee un solo campo del estado fijado en
/// un bloque anterior; `{}` marca dónde va el relleno que fuerza el corte,
/// y `{l}` o `{r}` uno que no acaba el trazado abierto.
const FIELD_CASES: [&str; 18] = [
    "BT 1 0 0 1 20 50 Tm {} /F1 10 Tf (AB) Tj ET",
    "BT 14 TL 20 80 Td {} /F1 10 Tf T* (AB) Tj ET",
    "BT 25 TL {} 1 0 0 1 20 90 Tm /F1 10 Tf T* (AB) Tj ET",
    "BT 50 Tz {} 1 0 0 1 20 50 Tm /F1 10 Tf (AB) Tj ET",
    "BT 2 Tc {} 1 0 0 1 20 50 Tm /F1 10 Tf (AB) Tj ET",
    "BT 6 Tw {} 1 0 0 1 20 50 Tm /F1 10 Tf (Ax xC) Tj ET",
    "BT 4 Ts {} 1 0 0 1 20 50 Tm /F1 10 Tf (AB) Tj ET",
    "BT 3 Tr {} 1 0 0 1 20 50 Tm /F1 10 Tf (AB) Tj ET",
    "BT /F2 12 Tf {} 1 0 0 1 20 50 Tm (AB) Tj ET",
    "1 0 0 1 30 20 cm {} 10 10 20 20 re f",
    "q 1 0 0 1 30 20 cm {} Q 10 10 20 20 re f",
    "q {} 1 0 0 1 30 0 cm Q 10 10 20 20 re f",
    "1 0 0 rg {} 10 10 20 20 re f",
    "0 0 1 RG 3 w {} 10 10 40 40 re S",
    "3 w {} 2 J 0 j 10 10 40 40 re S",
    "/DeviceCMYK cs {} .1 .2 .3 .4 sc 10 10 20 20 re f",
    "10 10 m 60 10 l {l} 60 60 l h 0 1 0 rg f",
    "0 0 1 RG 10 10 2 2 re {r} 30 10 2 2 re S",
];

/// Comprueba un contenido escrito a mano con bloques de muchos tamaños.
fn check_content(label: &str, content: &str) {
    check_blocks(label, content, true);
}

/// Con `needs_direct`, exige además que dibuje el directo.
fn check_blocks(label: &str, content: &str, needs_direct: bool) {
    let mut rng = Rng::new(7);
    let pdf = page_pdf(content.as_bytes(), &[], &mut rng, false);
    let doc = Document::from_bytes(pdf).unwrap();
    let tree = PageTree::open(&doc).unwrap();
    let page = tree.page(&doc, 1).unwrap();
    let view = View::new(&page, SIDE);
    let raws = raw_contents(&doc, &page);
    let expected = reference_image(&doc, &page, &view);
    assert!(
        matches!(expected, Ok(Some(_))),
        "{label}: la referencia no se dibuja"
    );
    for block in (4..content.len() + 8).step_by(3) {
        for threads in THREADS {
            let tuning = StreamTuning {
                threads,
                direct: true,
                block,
                min_ops: 0,
                early_min_ops: 0,
                ..StreamTuning::default()
            };
            let (got, direct) = render_streaming_tuned(&doc, &page, &raws, &view, tuning);
            assert!(
                got.is_some() && (direct || !needs_direct),
                "{label}: no se dibuja en flujo"
            );
            let label = format!("{label}, {threads} hilos, bloques de {block}");
            check_streamed(&label, got.as_ref(), &expected);
        }
    }
}

/// La matriz que se supone al empezar un bloque es la del último aceptado.
/// Aquí falla a propósito: un `cm` a mitad, matrices anidadas y `Q` que
/// cierran en otro bloque. El dibujo es el del lector general.
#[test]
fn a_wrong_guess_of_the_matrix_redoes_the_block() {
    // Cada pintado con su color: dos figuras del mismo color que se pisan y
    // caen en bloques distintos se componen en lotes distintos.
    let mut color = 0;
    let mut next = || {
        color += 1;
        let (r, g) = (color % 7, color % 5);
        format!("{0}.{r} .{g} .{1} rg .{g} .{r} .{1} RG", 0, color % 9)
    };
    let mut content = String::from("2 w\n");
    for (i, cm) in ["0.9 0.3 -0.3 0.9 40 0", "1 0 0.4 1 5 5", "0 1 -1 0 190 3"]
        .iter()
        .enumerate()
    {
        content.push_str(&format!("q {cm} cm\n"));
        for k in 0..6 {
            let (x, y) = (k * 22 + i * 3, 20 + i * 30);
            content.push_str(&format!("{} {x} {y} 14 11 re f\n", next()));
        }
        let stroke = "q 1 0 0 1 3 7 cm 10 10 30 20 re 60 10 30 20 re S Q";
        content.push_str(&format!("{} {stroke}\n", next()));
        content.push_str(&format!("{} 50 60 40 25 re f\n", next()));
        let scaled = "0.5 0 0 0.5 20 20 cm 80 80 60 40 re S Q";
        content.push_str(&format!("{} {scaled}\n", next()));
        content.push_str(&format!("{} 15 120 25 18 re f\n", next()));
        // Fuera de todo `q`, donde un bloque se puede aceptar tal como se
        // supuso: cada `cm` deja atrasada la matriz de los que van por delante.
        for k in 0..12 {
            content.push_str("0.97 0.03 -0.03 0.97 2 1 cm\n");
            let x = 12 * k + 4;
            content.push_str(&format!("{} {x} 140 9 7 re f {x} 4 9 7 re f\n", next()));
        }
    }
    let mut rng = Rng::new(7);
    let pdf = page_pdf(content.as_bytes(), &[], &mut rng, false);
    let doc = Document::from_bytes(pdf).unwrap();
    let page = PageTree::open(&doc).unwrap().page(&doc, 1).unwrap();
    let view = View::new(&page, SIDE);
    let raws = raw_contents(&doc, &page);
    let expected = reference_image(&doc, &page, &view);
    assert!(matches!(expected, Ok(Some(_))));
    for block in (8..400).step_by(7) {
        for threads in [1, 2, 3, 10] {
            let tuning = StreamTuning {
                threads,
                direct: true,
                block,
                min_ops: 0,
                early_min_ops: 0,
                ..StreamTuning::default()
            };
            let (got, direct) = render_streaming_tuned(&doc, &page, &raws, &view, tuning);
            assert!(
                direct && got.is_some(),
                "{threads} hilos, bloques de {block}"
            );
            let label = format!("matriz supuesta, {threads} hilos, bloques de {block}");
            check_streamed(&label, got.as_ref(), &expected);
        }
    }
}

#[test]
fn direct_checks_each_inherited_field() {
    for (index, case) in FIELD_CASES.iter().enumerate() {
        let content = case
            .replace("{}", FILLER)
            .replace("{l}", LINE_FILLER)
            .replace("{r}", RECT_FILLER);
        check_content(&format!("caso {index}: {case}"), &content);
    }
}

/// Cadenas y comentarios con operadores, saltos de línea, `%` y paréntesis.
const SYNTAX_CASES: [&str; 5] = [
    "1 0 0 rg 10 10 20 20 re f % 0 0 1 rg 0 0 200 150 re f 0 g n\n60 60 20 20 re f",
    "0 g 5 5 9 9 re f % ( 0 0 200 150 re f (\r 0 0 1 rg 60 60 20 20 re f",
    "BT /F1 10 Tf 20 50 Td (x 0 0 200 150 re f\n0 g S % f l n) Tj ET 9 9 9 9 re f",
    "BT /F1 10 Tf 20 50 Td (a (b (0 0 m f) c) re f \\) n \\( h % f) Tj ET 9 9 9 9 re f",
    "BT /F1 10 Tf 20 50 Td [(% re f\n) -20 (\\\\) 5 (f \\( f)] TJ ET 9 9 9 9 re f",
];

/// Más largos que lo que mira atrás el corte rápido: solo el fin de bloque
/// delata que cayó dentro.
#[test]
fn direct_rejects_cuts_the_look_back_cannot_see() {
    let filler = "0 0 200 150 re f ".repeat(40);
    let comment = format!("1 0 0 rg 9 9 20 20 re f % {filler}\n60 60 20 20 re f");
    check_blocks("comentario largo", &comment, false);
    let string = format!("BT /F1 10 Tf 20 50 Td ({filler}) Tj ET 9 9 9 9 re f");
    check_blocks("cadena larga", &string, false);
}

#[test]
fn direct_never_cuts_inside_strings_or_comments() {
    for (index, case) in SYNTAX_CASES.iter().enumerate() {
        check_blocks(&format!("sintaxis {index}: {case}"), case, false);
    }
}

/// Un comentario que acaba un flujo no se traga el principio del siguiente.
#[test]
fn stream_boundary_ends_a_comment() {
    check_boundary("1 0 0 rg % nota", "10 10 90 90 re f");
}

/// Una cadena abierta no cruza de un flujo a otro: el lector general la
/// rechaza y el flujo no debe dibujarla.
#[test]
fn stream_boundary_rejects_an_open_string() {
    check_boundary("10 10 90 90 re f BT /F1 9 Tf (ab", "c) Tj ET");
}

/// Dibuja `head` y `tail` en dos flujos (o en uno, según la semilla).
fn check_boundary(head: &str, tail: &str) {
    let content = format!("{head}{tail}");
    for seed in 0..12 {
        let mut rng = Rng::new(seed);
        let pdf = page_pdf(content.as_bytes(), &[head.len()], &mut rng, false);
        let doc = Document::from_bytes(pdf).unwrap();
        let tree = PageTree::open(&doc).unwrap();
        let page = tree.page(&doc, 1).unwrap();
        let view = View::new(&page, SIDE);
        let raws = raw_contents(&doc, &page);
        let expected = reference_image(&doc, &page, &view);
        for (direct, threads) in [(false, 1), (false, 4), (true, 1), (true, 4)] {
            let tuning = StreamTuning {
                threads,
                direct,
                block: 1 << 20,
                min_ops: 0,
                early_min_ops: 0,
                ..StreamTuning::default()
            };
            let (got, _) = render_streaming_tuned(&doc, &page, &raws, &view, tuning);
            let label = format!("semilla {seed}, directo {direct}, {threads} hilos");
            check_streamed(&label, got.as_ref(), &expected);
        }
    }
}

/// Manzanas con vértices en mitad de sus lados y polígonos con lados escritos
/// como curvas rectas. `plain` escribe lo mismo solo con `l`.
fn straight_content(plain: bool) -> String {
    let mut rng = Rng::new(15);
    let mut out = String::from("0.5 w 1 j 0.2 0.3 0.4 RG ");
    for i in 0..40 {
        let (x, y) = ((i % 8) as f64 * 12.0 + 1.0, (i / 8) as f64 * 12.0 + 1.0);
        let (x2, y2, xm) = (x + 9.0, y + 9.0, x + 4.5);
        let mid = if plain {
            String::new()
        } else {
            format!("{xm} {y} l ")
        };
        out.push_str(&format!(
            "{x} {y} m {mid}{x2} {y} l {x2} {y2} l {x} {y2} l h\n"
        ));
    }
    out.push_str("S\n");
    for i in 0..60 {
        let (x, y) = ((i % 10) * 9, (i / 10) * 14);
        let points = [
            (x, y),
            (x + 7, y + 1),
            (x + 8, y + 9),
            (x + 4, y + 12),
            (x, y + 7),
        ];
        out.push_str(&format!("0.7 0.1 0.2 rg {x} {y} m "));
        for k in 1..points.len() {
            let ((ax, ay), (bx, by)) = (points[k - 1], points[k]);
            let form = rng.below(4);
            out.push_str(&match if plain { 0 } else { form } {
                1 => format!("{ax} {ay} {bx} {by} {bx} {by} c "),
                2 => format!("{bx} {by} {bx} {by} v "),
                3 => format!("{ax} {ay} {bx} {by} y "),
                _ => format!("{bx} {by} l "),
            });
        }
        out.push_str("h f\n");
    }
    out
}

#[test]
fn straight_curves_and_split_sides_draw_like_lines() {
    let draw = |content: &str, block: usize, threads: usize| {
        let mut rng = Rng::new(1);
        let pdf = page_pdf(content.as_bytes(), &[], &mut rng, false);
        let doc = Document::from_bytes(pdf).unwrap();
        let tree = PageTree::open(&doc).unwrap();
        let page = tree.page(&doc, 1).unwrap();
        let view = View::new(&page, SIDE);
        let raws = raw_contents(&doc, &page);
        let tuning = StreamTuning {
            threads,
            direct: true,
            block,
            min_ops: 0,
            early_min_ops: 0,
            ..StreamTuning::default()
        };
        let (image, direct) = render_streaming_tuned(&doc, &page, &raws, &view, tuning);
        assert!(direct, "bloques de {block}, {threads} hilos");
        image.unwrap()
    };
    let expected = draw(&straight_content(true), 1 << 20, 1);
    let written = straight_content(false);
    for block in (16..400).step_by(7) {
        for threads in THREADS {
            let got = draw(&written, block, threads);
            assert!(got == expected, "bloques de {block}, {threads} hilos");
        }
    }
}

/// Dibuja un contenido en flujo con el directo; falla si el flujo no sale.
fn stream_pixels(content: &str, block: usize, threads: usize) -> Image {
    let mut rng = Rng::new(1);
    let pdf = page_pdf(content.as_bytes(), &[], &mut rng, false);
    let doc = Document::from_bytes(pdf).unwrap();
    let tree = PageTree::open(&doc).unwrap();
    let page = tree.page(&doc, 1).unwrap();
    let view = View::new(&page, SIDE);
    let raws = raw_contents(&doc, &page);
    let tuning = StreamTuning {
        threads,
        direct: true,
        block,
        min_ops: 0,
        early_min_ops: 0,
        ..StreamTuning::default()
    };
    let (image, direct) = render_streaming_tuned(&doc, &page, &raws, &view, tuning);
    assert!(direct, "bloques de {block}, {threads} hilos");
    image.expect("el flujo no dibujó la página")
}

/// Color del píxel que cae en el punto `(x, y)` de la página de 200 × 150.
fn pixel_at(image: &Image, x: f64, y: f64) -> [u8; 3] {
    let (px, py) = ((x * 0.48) as usize, ((150.0 - y) * 0.48) as usize);
    let at = (py * image.width as usize + px) * 3;
    [image.rgb[at], image.rgb[at + 1], image.rgb[at + 2]]
}

/// Rejilla de rectángulos con los lados escritos como `re`, como `l`, o como
/// curvas rectas (`c`, `v` e `y`, de las tres formas).
fn rect_grid(style: u64) -> String {
    let mut out = String::from("1.5 w 1 j 0 0 0.5 RG\n");
    for i in 0..60u64 {
        let (x, y) = ((i % 10) as f64 * 19.0 + 3.0, (i / 10) as f64 * 22.0 + 3.0);
        let (x2, y2) = (x + 14.0, y + 17.0);
        let corners = [(x, y), (x2, y), (x2, y2), (x, y2)];
        match style {
            0 => out.push_str(&format!("{x} {y} 14 17 re ")),
            1 => {
                out.push_str(&format!("{x} {y} m "));
                for &(cx, cy) in &corners[1..] {
                    out.push_str(&format!("{cx} {cy} l "));
                }
                out.push_str("h ");
            }
            _ => {
                out.push_str(&format!("{x} {y} m "));
                for k in 1..=4 {
                    let ((ax, ay), (bx, by)) = (corners[k - 1], corners[k % 4]);
                    out.push_str(&match (i as usize + k) % 3 {
                        0 => format!("{ax} {ay} {bx} {by} {bx} {by} c "),
                        1 => format!("{bx} {by} {bx} {by} v "),
                        _ => format!("{ax} {ay} {bx} {by} y "),
                    });
                }
                out.push_str("h ");
            }
        }
    }
    out.push_str("S\n");
    out
}

#[test]
fn a_rectangle_with_straight_bezier_sides_strokes_like_re() {
    let expected = stream_pixels(&rect_grid(0), 1 << 20, 1);
    for style in [1, 2] {
        let content = rect_grid(style);
        for block in [64, 300, 1 << 20] {
            for threads in THREADS {
                let got = stream_pixels(&content, block, threads);
                assert!(
                    got == expected,
                    "estilo {style}, bloques de {block}, {threads} hilos"
                );
            }
        }
    }
}

#[test]
fn a_rectangle_with_a_real_curve_side_draws_through_the_general_stroke() {
    let curved = format!(
        "{}0 0 0 RG 3 w 20 120 m 20 150 60 150 60 120 c S\n",
        rect_grid(2)
    );
    let plain = stream_pixels(&rect_grid(2), 1 << 20, 1);
    let with_curve = stream_pixels(&curved, 1 << 20, 1);
    for block in [64, 700, 1 << 20] {
        for threads in THREADS {
            let got = stream_pixels(&curved, block, threads);
            assert!(got == with_curve, "bloques de {block}, {threads} hilos");
        }
    }
    // Lo más alto de la curva, a 3/4 de su altura sobre la cuerda: ahí solo
    // la curva pinta.
    assert_ne!(
        pixel_at(&plain, 40.0, 142.5),
        pixel_at(&with_curve, 40.0, 142.5)
    );
    assert_eq!(pixel_at(&with_curve, 40.0, 142.5), [0, 0, 0]);
}

#[test]
fn a_dashed_stroke_among_thousands_of_rectangles_keeps_its_dashes_and_its_order() {
    let mut content = String::from("0.9 0.9 0.9 rg 0 0 200 150 re f\n0 1 0 rg\n");
    for i in 0..3000u32 {
        let (x, y) = (f64::from(i % 60) * 3.3, f64::from(i / 60) * 2.9);
        content.push_str(&format!("{x} {y} 0.4 0.4 re f\n"));
    }
    // Rojo (debajo), trazo negro con guiones de 20 y huecos de 20, azul (encima).
    content.push_str("1 0 0 rg 0 70 200 12 re f\n");
    content.push_str("0 0 0 RG 10 w [20 20] 0 d 0 76 m 200 76 l S\n");
    content.push_str("[] 0 d 0 0 1 rg 90 60 20 30 re f\n");
    let first = stream_pixels(&content, 1 << 20, 1);
    // Con guion: negro; con hueco, el rojo de debajo; encima, azul.
    assert_eq!(pixel_at(&first, 10.0, 76.0), [0, 0, 0]);
    assert_eq!(pixel_at(&first, 30.0, 76.0), [255, 0, 0]);
    assert_eq!(pixel_at(&first, 50.0, 76.0), [0, 0, 0]);
    assert_eq!(pixel_at(&first, 100.0, 76.0), [0, 0, 255]);
    for block in [97, 640, 4096] {
        for threads in THREADS {
            let got = stream_pixels(&content, block, threads);
            assert!(got == first, "bloques de {block}, {threads} hilos");
        }
    }
}

#[test]
fn a_stroke_at_the_end_of_the_content_lands_on_top() {
    let mut content = String::from("0.2 0.8 0.2 rg\n");
    for i in 0..2000u32 {
        let (x, y) = (f64::from(i % 50) * 4.0, f64::from(i / 50) * 3.5);
        content.push_str(&format!("{x} {y} 3 3 re f\n"));
    }
    content.push_str("1 J 0.6 0 0 RG 14 w [30 30] 15 d 10 75 m 190 75 l S\n[] 0 d\n");
    let image = stream_pixels(&content, 512, 4);
    assert_eq!(pixel_at(&image, 20.0, 75.0), [153, 0, 0]);
    assert_eq!(pixel_at(&image, 60.0, 75.0), [153, 0, 0]);
}

#[test]
fn a_straight_curve_after_a_closed_subpath_draws_the_same_at_any_block_size() {
    // Tras `re` o `h` el constructor no tiene tramo anterior y la curva recta
    // se queda como curva, caiga donde caiga el corte de bloque.
    let mut content = String::from("0.9 0.9 0.9 rg 0 0 200 150 re f\n0 1 0 rg\n");
    for i in 0..3000u32 {
        let (x, y) = (f64::from(i % 60) * 3.3, f64::from(i / 60) * 2.9);
        content.push_str(&format!("{x} {y} 0.4 0.4 re f\n"));
    }
    content.push_str("0 0 0 RG 6 w [7 5] 0 d\n");
    content.push_str("20 20 40 40 re 20 20 20 20 160 20 160 20 c S\n");
    content.push_str("30 90 m 90 90 l 60 130 l h 30 90 30 90 170 110 170 110 c S\n[] 0 d\n");
    let first = stream_pixels(&content, 1 << 20, 1);
    // A 87 de su inicio, la curva recta va por el cuarto de un guion de 7.
    assert_eq!(pixel_at(&first, 107.0, 20.0), [0, 0, 0]);
    for block in [61, 97, 640, 4096] {
        for threads in THREADS {
            let got = stream_pixels(&content, block, threads);
            assert!(got == first, "bloques de {block}, {threads} hilos");
        }
    }
}

/// Página de `rects` rectángulos opacos y un trazo de guiones de 1/50 pt
/// (menos de 1/16 px a esta escala), que da tono en vez de guiones.
fn fine_dash_content(rects: u32) -> String {
    let mut content = String::from("1 1 1 rg 0 0 200 150 re f\n0 1 0 rg\n");
    for i in 0..rects {
        let (x, y) = (f64::from(i % 200), f64::from(i / 200 % 50));
        content.push_str(&format!("{x} {y} 0.3 0.3 re f\n"));
    }
    content.push_str("0 0 0 RG 20 w [0.01 0.01] 0 d 0 75 m 200 75 l S\n");
    content
}

#[test]
fn fine_dashes_keep_their_tone_in_the_subpixel_and_stream_paths() {
    // Con pocos rectángulos va por el camino por bandas: es la referencia.
    let few = stream_pixels(&fine_dash_content(10), 1 << 20, 1);
    let expected = pixel_at(&few, 100.0, 75.0);
    assert!((125..=131).contains(&expected[0]), "{expected:?}");
    let content = fine_dash_content(25_000);
    for (block, threads) in [(1 << 20, 1), (512, 4)] {
        let streamed = stream_pixels(&content, block, threads);
        assert_eq!(pixel_at(&streamed, 100.0, 75.0), expected);
    }
    // Escena entera: más de `MIN_OPS` operaciones.
    let mut rng = Rng::new(1);
    let pdf = page_pdf(content.as_bytes(), &[], &mut rng, false);
    let doc = Document::from_bytes(pdf).unwrap();
    let tree = PageTree::open(&doc).unwrap();
    let page = tree.page(&doc, 1).unwrap();
    let view = View::new(&page, SIDE);
    let scene = crate::content::build_scene(&doc, &page).unwrap();
    let options = crate::render::Options::default();
    let whole = crate::render::fast::render(&scene, &view, &options).unwrap();
    assert_eq!(pixel_at(&whole, 100.0, 75.0), expected);
}

/// Más de 16 384 rectángulos sin pintar: lo ya leído del trazado sale de la
/// sesión en una rejilla aparte, que el pintado del final tiene que recibir.
#[test]
fn an_overflowing_grid_across_blocks_paints_the_same_with_any_thread_count() {
    for paint in ["S", "B"] {
        let mut content = String::from("0.5 w 0 0 0.6 RG 0.7 0.2 0.1 rg\n");
        for i in 0..20_000u32 {
            let (x, y) = (f64::from(i % 100) * 2.0, f64::from(i / 100) * 0.7);
            content.push_str(&format!("{x} {y} 1.2 0.4 re\n"));
        }
        content.push_str(&format!("{paint}\n0 1 0 rg 90 60 20 30 re f\n"));
        let draw = |threads: usize| {
            let mut rng = Rng::new(1);
            let pdf = page_pdf(content.as_bytes(), &[], &mut rng, false);
            let doc = Document::from_bytes(pdf).unwrap();
            let page = PageTree::open(&doc).unwrap().page(&doc, 1).unwrap();
            let view = View::new(&page, SIDE);
            let raws = raw_contents(&doc, &page);
            let tuning = StreamTuning {
                threads,
                direct: true,
                block: 4096,
                min_ops: 0,
                early_min_ops: 0,
                ..StreamTuning::default()
            };
            render_streaming_tuned(&doc, &page, &raws, &view, tuning).0
        };
        let one = draw(1);
        // Con `B`, el relleno no sabe usar la rejilla y la página sale del
        // flujo, con un hilo y con diez.
        assert_eq!(one.is_some(), paint == "S", "{paint}");
        assert!(one == draw(10), "{paint}: 10 hilos difieren de 1");
    }
}

/// Un bloque cuyo reparto por bandas no cabe en el tope no se mide al
/// interpretar: queda para la entrega.
#[test]
fn a_block_with_too_many_band_entries_is_left_to_the_delivery() {
    let glyph_bbox = GlyphBBoxes::all_winansi(true).unwrap();
    for (rects, fits) in [(5_000, true), (12_000, false)] {
        let content = "0 0 200 150 re f\n".repeat(rects);
        let mut rng = Rng::new(1);
        let pdf = page_pdf(content.as_bytes(), &[], &mut rng, false);
        let doc = Document::from_bytes(pdf).unwrap();
        let page = PageTree::open(&doc).unwrap().page(&doc, 1).unwrap();
        // 3000 px de alto son 188 bandas, y cada rectángulo las toca todas.
        let view = View::new(&page, 4000);
        let mut scene = crate::content::build_scene(&doc, &page).unwrap();
        let ops = std::mem::take(&mut scene.nodes[0].ops);
        let measurer = Measurer {
            view: &view,
            glyph_bbox: &glyph_bbox,
            layout: BandLayout {
                height: SIMPLE_BAND_HEIGHT,
                count: (view.height as usize).div_ceil(SIMPLE_BAND_HEIGHT),
            },
        };
        let measured = measurer.measure(&scene, &ops, None);
        assert_eq!(measured.is_some(), fits, "{rects} rectángulos");
    }
}
