//! Contraste al azar entre el camino en serie y el paralelo con trozos
//! diminutos, contenidos válidos y contenidos estropeados (bytes cambiados o
//! recortados).
//!
//! Uso: `content_fuzz [casos] [semilla]`. Por defecto 20 000 casos.

use std::time::Instant;
use teseo::Error;
use teseo::content::{ParallelOptions, build_scene, build_scene_with_options_stats, same_scene};
use teseo::document::Document;
use teseo::pages::PageTree;

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next() % n as u64) as usize
        }
    }

    fn chance(&mut self, num: usize, den: usize) -> bool {
        self.below(den) < num
    }
}

fn classic(objects: &[Vec<u8>]) -> Vec<u8> {
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (i, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref_off = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n", objects.len() + 1).as_bytes());
    out.extend_from_slice(b"0000000000 65535 f \n");
    for off in offsets {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{}\n%%EOF\n",
            objects.len() + 1,
            xref_off
        )
        .as_bytes(),
    );
    out
}

fn make_pdf(contents: &[Vec<u8>]) -> Vec<u8> {
    let n = contents.len();
    let font_num = 4 + n;
    let mut objects: Vec<Vec<u8>> = Vec::new();
    objects.push(b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
    objects.push(b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec());
    let refs = (0..n)
        .map(|i| format!("{} 0 R", 4 + i))
        .collect::<Vec<_>>()
        .join(" ");
    let page = format!(
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] /Resources << /Font << /F1 {font_num} 0 R >> >> /Contents [ {refs} ] >>"
    );
    objects.push(page.into_bytes());
    for data in contents {
        let mut body = format!("<< /Length {} >>\nstream\n", data.len()).into_bytes();
        body.extend_from_slice(data);
        body.extend_from_slice(b"\nendstream");
        objects.push(body);
    }
    objects.push(
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
            .to_vec(),
    );
    classic(&objects)
}

struct Gen<'a> {
    rng: &'a mut Rng,
    out: Vec<u8>,
}

impl Gen<'_> {
    fn sep(&mut self) {
        if self.rng.chance(1, 3) {
            self.out.push(b'\n');
        } else {
            self.out.push(b' ');
        }
    }

    fn op(&mut self, text: &str) {
        self.out.extend_from_slice(text.as_bytes());
        self.sep();
    }

    fn comment(&mut self) {
        let comments = [
            "% q Q Tj Do sh gs cm BT ET /F1 12 Tf (no cierra\n",
            "% 0 0 10 10 re f W n % otro\n",
            "% (parentesis sin cerrar y operador BJ\n",
        ];
        let c = comments[self.rng.below(comments.len())];
        self.out.extend_from_slice(c.as_bytes());
    }

    fn literal_string(&mut self) {
        match self.rng.below(8) {
            0 => self.out.extend_from_slice(b"(hola)"),
            1 => self.out.extend_from_slice(b"(a (b) c)"),
            2 => self.out.extend_from_slice(b"((()))"),
            3 => self.out.extend_from_slice(b"(100% hecho \\(bien\\))"),
            4 => self.out.extend_from_slice(b"(linea\nsiguiente % Tj q Q)"),
            5 => self.out.extend_from_slice(b"(100\\%\\)\\()"),
            6 => self.out.extend_from_slice(b"(barra\\\\ fin)"),
            _ => self.out.extend_from_slice(b"<48 65 6c 6c 6f 0a 25 28 29>"),
        }
    }

    fn text_block(&mut self) {
        self.op("BT");
        self.out
            .extend_from_slice(format!("/F1 {} Tf ", 8 + self.rng.below(12)).as_bytes());
        self.sep();
        if self.rng.chance(1, 2) {
            let tr = if self.rng.chance(1, 2) {
                "0 Tr"
            } else {
                "3 Tr"
            };
            self.op(tr);
        }
        if self.rng.chance(1, 2) {
            self.op("1 Tc 0 Tw 100 Tz 12 TL 2 Ts");
        }
        let x = self.rng.below(50);
        let y = 30 + self.rng.below(200);
        self.op(&format!("1 0 0 1 {x} {y} Tm"));
        let pieces = 1 + self.rng.below(6);
        for _ in 0..pieces {
            match self.rng.below(10) {
                0 => self.op("4 -11 Td"),
                1 => self.op("3 -10 TD"),
                2 => self.op("T*"),
                3 => {
                    let x = self.rng.below(60);
                    let y = 30 + self.rng.below(200);
                    self.op(&format!("1 0 0 1 {x} {y} Tm"));
                }
                4 => {
                    self.out.extend_from_slice(b"[ ");
                    self.literal_string();
                    self.out.extend_from_slice(b" -120 ");
                    self.literal_string();
                    self.out.extend_from_slice(b" 200 <43 44> ] TJ");
                    self.sep();
                }
                5 => {
                    self.literal_string();
                    self.out.extend_from_slice(b" '");
                    self.sep();
                }
                6 => {
                    self.out.extend_from_slice(b"1 2 ");
                    self.literal_string();
                    self.out.extend_from_slice(b" \"");
                    self.sep();
                }
                _ => {
                    if self.rng.chance(1, 4) {
                        self.comment();
                    }
                    self.literal_string();
                    self.out.extend_from_slice(b" Tj");
                    self.sep();
                }
            }
        }
        if self.rng.chance(1, 3) {
            self.comment();
        }
        self.op("ET");
    }

    fn path_block(&mut self) {
        if self.rng.chance(1, 2) {
            let x = self.rng.below(120);
            let y = self.rng.below(120);
            let w = 2 + self.rng.below(60);
            let h = 2 + self.rng.below(60);
            self.op(&format!("{x} {y} {w} {h} re"));
        } else {
            let mut cx = self.rng.below(80) as i64;
            let mut cy = self.rng.below(80) as i64;
            self.op(&format!("{cx} {cy} m"));
            let count = 4 + self.rng.below(20);
            for _ in 0..count {
                match self.rng.below(8) {
                    0 => {
                        cx += self.rng.below(20) as i64 - 10;
                        cy += self.rng.below(20) as i64 - 10;
                        self.op(&format!("{cx} {cy} l"));
                    }
                    1 => {
                        let c1x = cx + self.rng.below(15) as i64 - 7;
                        let c1y = cy + self.rng.below(15) as i64 - 7;
                        let c2x = cx + self.rng.below(15) as i64 - 7;
                        let c2y = cy + self.rng.below(15) as i64 - 7;
                        cx += self.rng.below(20) as i64 - 10;
                        cy += self.rng.below(20) as i64 - 10;
                        self.op(&format!("{c1x} {c1y} {c2x} {c2y} {cx} {cy} c"));
                    }
                    2 => {
                        let c2x = cx + self.rng.below(15) as i64 - 7;
                        let c2y = cy + self.rng.below(15) as i64 - 7;
                        cx += self.rng.below(20) as i64 - 10;
                        cy += self.rng.below(20) as i64 - 10;
                        self.op(&format!("{c2x} {c2y} {cx} {cy} v"));
                    }
                    3 => {
                        let c1x = cx + self.rng.below(15) as i64 - 7;
                        let c1y = cy + self.rng.below(15) as i64 - 7;
                        cx += self.rng.below(20) as i64 - 10;
                        cy += self.rng.below(20) as i64 - 10;
                        self.op(&format!("{c1x} {c1y} {cx} {cy} y"));
                    }
                    4 => {
                        cx += self.rng.below(20) as i64 - 10;
                        cy += self.rng.below(20) as i64 - 10;
                        let w = 2 + self.rng.below(30);
                        let h = 2 + self.rng.below(30);
                        self.op(&format!("{cx} {cy} {w} {h} re"));
                    }
                    5 => self.op("h"),
                    _ => {
                        cx += self.rng.below(20) as i64 - 10;
                        cy += self.rng.below(20) as i64 - 10;
                        self.op(&format!("{cx} {cy} l"));
                    }
                }
            }
        }
        let paint = match self.rng.below(10) {
            0 => "f",
            1 => "F",
            2 => "f*",
            3 => "S",
            4 => "s",
            5 => "B",
            6 => "B*",
            7 => "b",
            8 => "b*",
            _ => "n",
        };
        if self.rng.chance(1, 5) {
            let clip = if self.rng.chance(1, 2) { "W" } else { "W*" };
            self.op(&format!("{clip} {paint}"));
        } else if self.rng.chance(1, 8) {
            self.op("h");
            self.op(paint);
        } else {
            self.op(paint);
        }
    }

    fn color_or_style(&mut self) {
        match self.rng.below(14) {
            0 => self.op("0.2 0.4 0.6 rg"),
            1 => self.op("0.7 0.1 0.2 RG"),
            2 => self.op("0.3 g"),
            3 => self.op("0.6 G"),
            4 => self.op("0.1 0.2 0.3 0.4 k"),
            5 => self.op("0.4 0.3 0.2 0.1 K"),
            6 => self.op("/DeviceRGB cs 0.1 0.2 0.3 sc"),
            7 => self.op("/DeviceGray CS 0.4 SC"),
            8 => self.op("/DeviceCMYK cs 0.1 0.2 0.3 0.4 scn"),
            9 => self.op("2 w"),
            10 => self.op("1 J 2 j 10 M"),
            11 => self.op("[3 2] 0 d"),
            12 => self.op("1 0 0 1 5 7 cm"),
            _ => self.op(".5 0 0 .5 2 3 cm"),
        }
    }

    fn long_path(&mut self) {
        // Un solo trazado largo en una línea: obliga a cortar dentro del
        // trazado abierto y a unir sus puntos y verbos.
        let n = 60 + self.rng.below(80);
        let mut x = 10i64;
        let mut y = 10i64;
        let mut line = format!("{x} {y} m ");
        for i in 0..n {
            x += 1 + self.rng.below(3) as i64;
            y += self.rng.below(5) as i64 - 2;
            let w = 2 + self.rng.below(4);
            let h = 2 + self.rng.below(4);
            match i % 4 {
                0 => line.push_str(&format!("{x} {y} {w} {h} re ")),
                1 => line.push_str(&format!("{x} {y} l ")),
                2 => line.push_str(&format!(
                    "{} {} {} {} {} {} c ",
                    x + 2,
                    y + 2,
                    x + 3,
                    y - 1,
                    x + 4,
                    y + 1
                )),
                _ => line.push_str(&format!("{} {} {} {} v ", x + 2, y + 1, x + 4, y)),
            }
        }
        self.out.extend_from_slice(line.as_bytes());
        self.sep();
        let paint = match self.rng.below(4) {
            0 => "f",
            1 => "S",
            2 => "B",
            _ => "f*",
        };
        self.op(paint);
    }

    fn blocks(&mut self, count: usize, depth: usize) {
        for _ in 0..count {
            if self.rng.chance(1, 4) {
                self.comment();
            }
            match self.rng.below(10) {
                0..=2 => self.color_or_style(),
                3..=5 => self.path_block(),
                6..=8 => self.text_block(),
                _ => {
                    if depth < 3 && self.rng.chance(1, 3) {
                        self.op("q");
                        self.color_or_style();
                        let inner = 1 + self.rng.below(3);
                        self.blocks(inner, depth + 1);
                        self.op("Q");
                    } else {
                        self.long_path();
                    }
                }
            }
        }
    }
}

fn content(rng: &mut Rng) -> Vec<u8> {
    let mut g = Gen {
        rng,
        out: Vec::new(),
    };
    let count = 2 + g.rng.below(5);
    g.blocks(count, 0);
    if g.rng.chance(1, 3) {
        g.long_path();
    }
    g.out
}

fn damage(rng: &mut Rng, data: &mut Vec<u8>) {
    match rng.below(3) {
        0 => {
            if !data.is_empty() {
                for _ in 0..=rng.below(3) {
                    let i = rng.below(data.len());
                    data[i] = (rng.below(128)) as u8;
                }
            }
        }
        1 => {
            let new_len = rng.below(data.len().max(1));
            data.truncate(new_len);
        }
        _ => {
            if data.len() > 4 {
                let i = rng.below(data.len() - 2);
                let n = 1 + rng.below(3);
                data.drain(i..(i + n).min(data.len()));
            }
        }
    }
}

fn split_contents(rng: &mut Rng, data: &[u8]) -> Vec<Vec<u8>> {
    let parts = 1 + rng.below(3);
    if parts == 1 || data.len() < 2 {
        return vec![data.to_vec()];
    }
    let mut cuts = Vec::new();
    for _ in 1..parts {
        if rng.chance(3, 4) {
            // Corte limpio: en un blanco o salto de línea.
            let mut tries = 0;
            loop {
                let p = 1 + rng.below(data.len() - 1);
                if data[p - 1].is_ascii_whitespace() || data[p].is_ascii_whitespace() {
                    cuts.push(p);
                    break;
                }
                tries += 1;
                if tries > 12 {
                    cuts.push(p);
                    break;
                }
            }
        } else {
            // Corte en mitad de un operador, cadena o nombre.
            cuts.push(1 + rng.below(data.len() - 1));
        }
    }
    cuts.sort_unstable();
    cuts.dedup();
    let mut out = Vec::new();
    let mut prev = 0;
    for cut in cuts {
        if cut > prev {
            out.push(data[prev..cut].to_vec());
            prev = cut;
        }
    }
    out.push(data[prev..].to_vec());
    out
}

fn same_error(a: &Error, b: &Error) -> bool {
    match (a, b) {
        (
            Error::Syntax {
                offset: oa,
                what: wa,
            },
            Error::Syntax {
                offset: ob,
                what: wb,
            },
        ) => oa == ob && wa == wb,
        (Error::Unsupported(x), Error::Unsupported(y)) => x == y,
        (Error::Missing(x), Error::Missing(y)) => x == y,
        (Error::Invalid(x), Error::Invalid(y)) => x == y,
        _ => false,
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cases: usize = args.first().and_then(|s| s.parse().ok()).unwrap_or(20_000);
    let seed: u64 = args
        .get(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0x5eed_1234_abcd_9876);
    let mut rng = Rng::new(seed);
    let start = Instant::now();
    let mut accepted_first = 0usize;
    let mut redone = 0usize;
    let mut scenes = 0usize;
    let mut errors = 0usize;
    let mut damaged_cases = 0usize;
    let mut healthy_first = 0usize;
    let mut healthy_redone = 0usize;
    for case in 0..cases {
        let mut data = content(&mut rng);
        let damaged = case % 3 == 0;
        if damaged {
            damaged_cases += 1;
            damage(&mut rng, &mut data);
        }
        let parts = split_contents(&mut rng, &data);
        let pdf = make_pdf(&parts);
        let doc = match Document::from_bytes(pdf) {
            Ok(d) => d,
            Err(e) => {
                panic!("caso {case}: el PDF generado no abre: {e:?}");
            }
        };
        let tree = PageTree::open(&doc).expect("árbol");
        let page = tree.page(&doc, 1).expect("página");
        let serial = build_scene(&doc, &page);
        let chunk_bytes = 50 + rng.below(451);
        let threads = 1 + rng.below(4);
        let options = ParallelOptions {
            chunk_bytes,
            threads,
        };
        let parallel = build_scene_with_options_stats(&doc, &page, options);
        match (serial, parallel) {
            (Ok(a), Ok((b, stats))) => {
                if !same_scene(&a, &b) {
                    eprintln!(
                        "caso {case}: escenas distintas (damaged={damaged} chunk={chunk_bytes} threads={threads})"
                    );
                    eprintln!("contenido={:?}", String::from_utf8_lossy(&data));
                    eprintln!(
                        "partes={:?}",
                        parts.iter().map(|p| p.len()).collect::<Vec<_>>()
                    );
                    eprintln!(
                        "len ops a={} b={} paths a={} b={} glyphs a={} b={} runs a={} b={} paints a={} b={} states a={} b={} matrices a={} b={}",
                        a.nodes[0].ops.len(),
                        b.nodes[0].ops.len(),
                        a.paths.len(),
                        b.paths.len(),
                        a.glyphs.len(),
                        b.glyphs.len(),
                        a.runs.len(),
                        b.runs.len(),
                        a.paints.len(),
                        b.paints.len(),
                        a.states.len(),
                        b.states.len(),
                        a.matrices.len(),
                        b.matrices.len()
                    );
                    std::process::exit(1);
                }
                scenes += 1;
                accepted_first += stats.accepted_first;
                redone += stats.redone;
                if !damaged {
                    healthy_first += stats.accepted_first;
                    healthy_redone += stats.redone;
                }
            }
            (Err(ea), Err(eb)) => {
                if !same_error(&ea, &eb) {
                    eprintln!(
                        "caso {case}: errores distintos serial={ea:?} paralelo={eb:?} (damaged={damaged} chunk={chunk_bytes} threads={threads})"
                    );
                    std::process::exit(1);
                }
                errors += 1;
            }
            (Ok(_), Err(eb)) => {
                eprintln!("caso {case}: paralelo da error {eb:?} donde serie dio escena");
                std::process::exit(1);
            }
            (Err(ea), Ok(_)) => {
                eprintln!("caso {case}: paralelo da escena donde serie dio error {ea:?}");
                std::process::exit(1);
            }
        }
    }
    let total_chunks = accepted_first + redone;
    println!(
        "casos={cases} sanos={} estropeados={damaged_cases} escenas={scenes} errores={errors} trozos={total_chunks} aceptados_a_la_primera={accepted_first} rehechos={redone} tasa_primera={:.1}% tiempo={:.3}s",
        cases - damaged_cases,
        if total_chunks == 0 {
            0.0
        } else {
            100.0 * accepted_first as f64 / total_chunks as f64
        },
        start.elapsed().as_secs_f64()
    );
    let healthy_total = healthy_first + healthy_redone;
    println!(
        "sanos_con_escena: trozos={healthy_total} aceptados_a_la_primera={healthy_first} rehechos={healthy_redone} tasa_primera={:.1}%",
        if healthy_total == 0 {
            0.0
        } else {
            100.0 * healthy_first as f64 / healthy_total as f64
        }
    );
}
