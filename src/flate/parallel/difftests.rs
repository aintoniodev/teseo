//! Pruebas diferenciales de los decodificadores Flate con flujos al azar.
//!
//! Un generador escribe flujos zlib válidos con bloques guardados, fijos y
//! dinámicos, literales, copias cortas y largas y distancias de hasta 32 KiB;
//! como conoce el texto que codifica, es su propio oráculo. Todos los caminos
//! (en serie, por trozos con `Decoder` y en paralelo con 1, 3 y 10 hilos, con
//! trozos y topes de salida diminutos para forzar marcas y continuaciones)
//! tienen que dar exactamente ese texto. Con flujos truncados o corrompidos,
//! los caminos en serie tienen que dar el mismo error y los paralelos, error.

use super::Config;
use super::chain::{inflate_chunks_with_config, inflate_parallel_with_config};
use super::marker::HISTORY;
use crate::error::Error;
use std::io::Read;
use std::sync::Mutex;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

#[derive(Default)]
struct BitWriter {
    out: Vec<u8>,
    acc: u64,
    count: u32,
}

impl BitWriter {
    fn bits(&mut self, value: u32, n: u32) {
        self.acc |= (value as u64) << self.count;
        self.count += n;
        while self.count >= 8 {
            self.out.push(self.acc as u8);
            self.acc >>= 8;
            self.count -= 8;
        }
    }

    /// Escribe un código Huffman, que va con el bit más significativo primero.
    fn code(&mut self, code: u32, len: u8) {
        let reversed = code.reverse_bits() >> (32 - len as u32);
        self.bits(reversed, len as u32);
    }

    fn align(&mut self) {
        if self.count > 0 {
            self.bits(0, 8 - self.count);
        }
    }
}

const LEN_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LEN_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];
const CODE_LEN_ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

#[derive(Clone, Copy)]
enum Symbol {
    Literal(u8),
    Match { length: usize, dist: usize },
}

fn length_symbol(length: usize) -> (usize, u32, u32) {
    let i = LEN_BASE
        .iter()
        .rposition(|&b| b as usize <= length)
        .unwrap();
    let i = if length == 258 { 28 } else { i.min(27) };
    (
        257 + i,
        (length - LEN_BASE[i] as usize) as u32,
        LEN_EXTRA[i] as u32,
    )
}

fn dist_symbol(dist: usize) -> (usize, u32, u32) {
    let i = DIST_BASE.iter().rposition(|&b| b as usize <= dist).unwrap();
    (
        i,
        (dist - DIST_BASE[i] as usize) as u32,
        DIST_EXTRA[i] as u32,
    )
}

/// Códigos canónicos de unas longitudes.
fn canonical(lengths: &[u8]) -> Vec<u32> {
    let mut count = [0u32; 16];
    for &len in lengths {
        count[len as usize] += 1;
    }
    count[0] = 0;
    let mut next = [0u32; 16];
    let mut code = 0u32;
    for bits in 1..16 {
        code = (code + count[bits - 1]) << 1;
        next[bits] = code;
    }
    lengths
        .iter()
        .map(|&len| {
            if len == 0 {
                return 0;
            }
            let c = next[len as usize];
            next[len as usize] += 1;
            c
        })
        .collect()
}

/// Longitudes de Huffman de unas frecuencias, con tope `max_len`. Si el
/// árbol sale demasiado hondo se aplanan las frecuencias y se repite.
fn huffman_lengths(freqs: &[u32], max_len: u8) -> Vec<u8> {
    let mut weights: Vec<u64> = freqs.iter().map(|&f| f as u64).collect();
    loop {
        let lengths = huffman_once(&weights);
        if lengths.iter().all(|&l| l <= max_len) {
            return lengths;
        }
        for w in weights.iter_mut().filter(|w| **w > 0) {
            *w = (*w).isqrt().max(1);
        }
    }
}

fn huffman_once(weights: &[u64]) -> Vec<u8> {
    let used: Vec<usize> = (0..weights.len()).filter(|&i| weights[i] > 0).collect();
    let mut lengths = vec![0u8; weights.len()];
    if used.len() == 1 {
        lengths[used[0]] = 1;
        return lengths;
    }
    // Nodos: (peso, hojas). Basta un algoritmo cuadrático: hay pocos símbolos.
    let mut nodes: Vec<(u64, Vec<usize>)> = used.iter().map(|&i| (weights[i], vec![i])).collect();
    while nodes.len() > 1 {
        nodes.sort_by_key(|a| std::cmp::Reverse(a.0));
        let (wa, la) = nodes.pop().unwrap();
        let (wb, lb) = nodes.pop().unwrap();
        for &leaf in la.iter().chain(lb.iter()) {
            lengths[leaf] += 1;
        }
        nodes.push((wa + wb, la.into_iter().chain(lb).collect()));
    }
    lengths
}

/// Elige los símbolos de un bloque Huffman y los añade a `text`.
fn random_symbols(rng: &mut Rng, text: &mut Vec<u8>, count: usize, alphabet: u8) -> Vec<Symbol> {
    // Proporción de literales del bloque: casi todo copias (como una imagen),
    // mezcla, o casi todo literales (como un texto).
    let literal_pct = [2, 30, 30, 70][rng.below(4)];
    let mut symbols = Vec::with_capacity(count);
    for _ in 0..count {
        let roll = rng.below(100);
        if text.len() < 3 || roll < literal_pct {
            let byte = (rng.below(alphabet as usize + 1)) as u8;
            text.push(byte);
            symbols.push(Symbol::Literal(byte));
            continue;
        }
        let length = match rng.below(100) {
            0..=69 => 3 + rng.below(14),
            70..=89 => 17 + rng.below(100),
            _ => 3 + rng.below(256),
        };
        let reach = text.len().min(HISTORY);
        let dist = match rng.below(4) {
            0 => 1 + rng.below(reach.min(16)),
            1 => reach - rng.below(reach.min(64)),
            _ => 1 + rng.below(reach),
        };
        for _ in 0..length {
            text.push(text[text.len() - dist]);
        }
        symbols.push(Symbol::Match { length, dist });
    }
    symbols
}

/// Escribe los símbolos con unos códigos dados.
fn write_symbols(
    w: &mut BitWriter,
    symbols: &[Symbol],
    lit: (&[u32], &[u8]),
    dist: (&[u32], &[u8]),
) {
    for &symbol in symbols {
        match symbol {
            Symbol::Literal(byte) => w.code(lit.0[byte as usize], lit.1[byte as usize]),
            Symbol::Match { length, dist: d } => {
                let (sym, extra, nbits) = length_symbol(length);
                w.code(lit.0[sym], lit.1[sym]);
                w.bits(extra, nbits);
                let (dsym, dextra, dbits) = dist_symbol(d);
                w.code(dist.0[dsym], dist.1[dsym]);
                w.bits(dextra, dbits);
            }
        }
    }
    w.code(lit.0[256], lit.1[256]);
}

fn fixed_lengths() -> (Vec<u8>, Vec<u8>) {
    let mut lit = vec![8u8; 288];
    lit[144..256].fill(9);
    lit[256..280].fill(7);
    (lit, vec![5u8; 30])
}

/// Longitudes de un bloque dinámico: las de Huffman de lo usado y, a veces,
/// códigos de sobra para que la tabla tenga más símbolos.
fn dynamic_lengths(rng: &mut Rng, symbols: &[Symbol]) -> (Vec<u8>, Vec<u8>) {
    let mut lit_freq = vec![0u32; 286];
    let mut dist_freq = vec![0u32; 30];
    lit_freq[256] = 1;
    for &symbol in symbols {
        match symbol {
            Symbol::Literal(byte) => lit_freq[byte as usize] += 1,
            Symbol::Match { length, dist } => {
                lit_freq[length_symbol(length).0] += 1;
                dist_freq[dist_symbol(dist).0] += 1;
            }
        }
    }
    if rng.below(3) == 0 {
        for f in lit_freq.iter_mut().chain(dist_freq.iter_mut()) {
            *f += (rng.below(4) == 0) as u32;
        }
    }
    let lit = huffman_lengths(&lit_freq, 15);
    let dist = if dist_freq.iter().all(|&f| f == 0) {
        // Sin copias: tabla de distancias vacía o de un único código.
        let mut d = vec![0u8; 1 + rng.below(3)];
        if rng.below(2) == 0 {
            d[0] = 1;
        }
        d
    } else {
        huffman_lengths(&dist_freq, 15)
    };
    (trim_lengths(lit, 257), trim_lengths(dist, 1))
}

fn trim_lengths(mut lengths: Vec<u8>, min: usize) -> Vec<u8> {
    while lengths.len() > min && lengths.last() == Some(&0) {
        lengths.pop();
    }
    lengths
}

/// Codifica las longitudes con los códigos 16, 17 y 18 al azar.
fn run_length(rng: &mut Rng, lengths: &[u8]) -> Vec<(usize, u32, u32)> {
    let mut items = Vec::new();
    let mut i = 0;
    while i < lengths.len() {
        let value = lengths[i];
        let run = lengths[i..].iter().take_while(|&&l| l == value).count();
        if value == 0 && run >= 11 && rng.below(4) != 0 {
            let n = run.min(138);
            items.push((18, (n - 11) as u32, 7));
            i += n;
        } else if value == 0 && run >= 3 && rng.below(4) != 0 {
            let n = run.min(10);
            items.push((17, (n - 3) as u32, 3));
            i += n;
        } else if i > 0 && lengths[i - 1] == value && run >= 3 && rng.below(4) != 0 {
            let n = run.min(6);
            items.push((16, (n - 3) as u32, 2));
            i += n;
        } else {
            items.push((value as usize, 0, 0));
            i += 1;
        }
    }
    items
}

fn write_dynamic_header(w: &mut BitWriter, rng: &mut Rng, lit: &[u8], dist: &[u8]) {
    let mut all = lit.to_vec();
    all.extend_from_slice(dist);
    let items = run_length(rng, &all);
    let mut cl_freq = vec![0u32; 19];
    for &(sym, _, _) in &items {
        cl_freq[sym] += 1;
    }
    let cl_lengths = huffman_lengths(&cl_freq, 7);
    let cl_codes = canonical(&cl_lengths);
    let mut hclen = 19;
    while hclen > 4 && cl_lengths[CODE_LEN_ORDER[hclen - 1]] == 0 {
        hclen -= 1;
    }
    w.bits((lit.len() - 257) as u32, 5);
    w.bits((dist.len() - 1) as u32, 5);
    w.bits((hclen - 4) as u32, 4);
    for &sym in &CODE_LEN_ORDER[..hclen] {
        w.bits(cl_lengths[sym] as u32, 3);
    }
    for (sym, extra, nbits) in items {
        w.code(cl_codes[sym], cl_lengths[sym]);
        w.bits(extra, nbits);
    }
}

/// Escribe un bloque al azar guardado, fijo o dinámico y añade su texto.
fn write_block(w: &mut BitWriter, rng: &mut Rng, text: &mut Vec<u8>, last: bool, size: usize) {
    w.bits(last as u32, 1);
    let kind = rng.below(6);
    if kind == 0 {
        w.bits(0, 2);
        w.align();
        let len = rng.below(size.min(65535) + 1);
        w.bits(len as u32, 16);
        w.bits(!len as u32 & 0xFFFF, 16);
        for _ in 0..len {
            let byte = rng.next() as u8;
            text.push(byte);
            w.bits(byte as u32, 8);
        }
        return;
    }
    let alphabet = [3u8, 15, 255][rng.below(3)];
    let count = 1 + rng.below(size);
    let symbols = random_symbols(rng, text, count, alphabet);
    let (lit, dist) = if kind == 1 {
        w.bits(1, 2);
        fixed_lengths()
    } else {
        w.bits(2, 2);
        let (lit, dist) = dynamic_lengths(rng, &symbols);
        write_dynamic_header(w, rng, &lit, &dist);
        (lit, dist)
    };
    let (lit_codes, dist_codes) = (canonical(&lit), canonical(&dist));
    write_symbols(w, &symbols, (&lit_codes, &lit), (&dist_codes, &dist));
}

/// Flujo zlib al azar y el texto que codifica.
fn random_stream(rng: &mut Rng) -> (Vec<u8>, Vec<u8>) {
    let mut w = BitWriter::default();
    w.out.extend_from_slice(&[0x78, 0x9c]);
    let mut text = Vec::new();
    let blocks = 1 + rng.below(8);
    let size = [40, 400, 4000, 20000][rng.below(4)];
    for b in 0..blocks {
        write_block(&mut w, rng, &mut text, b + 1 == blocks, size);
    }
    w.align();
    let adler = super::super::adler32_update(1, &text);
    w.out.extend_from_slice(&adler.to_be_bytes());
    (w.out, text)
}

fn serial(input: &[u8]) -> Result<Vec<u8>, String> {
    super::super::inflate(input, None).map_err(|e| e.to_string())
}

fn streamed(input: &[u8], step: usize) -> Result<Vec<u8>, String> {
    let mut decoder = super::super::Decoder::new(input).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    let mut buf = vec![0u8; step];
    loop {
        let n = decoder.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            return Ok(out);
        }
        out.extend_from_slice(&buf[..n]);
    }
}

fn config(threads: usize, chunk_bytes: usize, max_output: usize) -> Config {
    Config {
        chunk_bytes,
        threads,
        max_output,
        expansion_percent: 300,
        in_flight_limit: None,
    }
}

fn chunked(input: &[u8], cfg: Config) -> Result<Vec<u8>, Error> {
    let pieces = Mutex::new(Vec::new());
    let total = inflate_chunks_with_config(input, cfg, |offset, bytes| {
        pieces.lock().unwrap().push((offset, bytes.to_vec()));
    })?;
    let mut pieces = pieces.into_inner().unwrap();
    pieces.sort_by_key(|(offset, _)| *offset);
    let mut out = Vec::with_capacity(total as usize);
    for (offset, bytes) in pieces {
        assert_eq!(offset, out.len() as u64, "hueco o solape en los trozos");
        out.extend_from_slice(&bytes);
    }
    Ok(out)
}

/// Configuraciones en paralelo: 1, 3 y 10 hilos, con trozos y topes de
/// salida pequeños para que haya marcas, continuaciones e historias cortas.
fn parallel_configs(rng: &mut Rng, len: usize) -> [Config; 3] {
    let chunk = |rng: &mut Rng| (len / (2 + rng.below(12))).max(64);
    let cap = |rng: &mut Rng| [1 << 10, 5000, 40000, 1 << 20][rng.below(4)];
    [
        config(1, chunk(rng), cap(rng)),
        config(3, chunk(rng), cap(rng)),
        config(10, chunk(rng), cap(rng)),
    ]
}

fn check_valid(rng: &mut Rng, case: usize, input: &[u8], text: &[u8]) {
    assert_eq!(serial(input).as_deref(), Ok(text), "caso {case}: inflate");
    let step = if text.len() < 1 << 16 {
        [1, 7, 4096][rng.below(3)]
    } else {
        1 << 20
    };
    assert_eq!(
        streamed(input, step).as_deref(),
        Ok(text),
        "caso {case}: Decoder"
    );
    for cfg in parallel_configs(rng, input.len()) {
        let threads = cfg.threads;
        let out = inflate_parallel_with_config(input, None, cfg);
        assert_eq!(
            out.ok().as_deref(),
            Some(text),
            "caso {case}: {threads} hilos"
        );
        let out = chunked(input, cfg);
        assert_eq!(
            out.ok().as_deref(),
            Some(text),
            "caso {case}: trozos {threads} hilos"
        );
    }
}

#[test]
fn random_streams_match_their_text_in_every_path() {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    for case in 0..2500 {
        let (input, text) = random_stream(&mut rng);
        check_valid(&mut rng, case, &input, &text);
    }
}

/// Estropea el flujo: lo corta, cambia bits o bytes, o las dos cosas.
fn mutate(rng: &mut Rng, data: &mut Vec<u8>) {
    let kind = rng.below(4);
    if kind != 1 && kind != 2 {
        let n = rng.below(data.len());
        data.truncate(n);
    }
    if data.is_empty() {
        return;
    }
    let index = rng.below(data.len());
    match kind {
        1 => data[index] ^= 1 << rng.below(8),
        2 => data[index] = rng.next() as u8,
        3 => data[index] ^= 0x55,
        _ => {}
    }
}

#[test]
fn corrupt_streams_fail_alike_in_every_path() {
    let mut rng = Rng(0xD1B5_4A32_D192_ED03);
    for case in 0..2500 {
        let (mut input, _) = random_stream(&mut rng);
        mutate(&mut rng, &mut input);
        let expected = serial(&input);
        let step = [7, 4096][rng.below(2)];
        assert_eq!(streamed(&input, step), expected, "caso {case}: Decoder");
        for cfg in parallel_configs(&mut rng, input.len()) {
            let threads = cfg.threads;
            let got = inflate_parallel_with_config(&input, None, cfg).map_err(|e| e.to_string());
            match (&expected, &got) {
                (Ok(a), Ok(b)) => assert_eq!(a, b, "caso {case}: {threads} hilos"),
                (Err(_), Err(_)) => {}
                _ => panic!(
                    "caso {case}: {threads} hilos: serie={:?} paralelo={:?}",
                    expected.as_ref().map(Vec::len),
                    got.as_ref().map(Vec::len)
                ),
            }
        }
    }
}

/// Inflado en serie por el camino de referencia (el decodificador general,
/// sin tabla combinada) en este hilo.
fn reference(input: &[u8]) -> Result<Vec<u8>, String> {
    super::super::REFERENCE_PATH.with(|flag| flag.set(true));
    let out = serial(input);
    super::super::REFERENCE_PATH.with(|flag| flag.set(false));
    out
}

/// El camino rápido (tabla combinada con literales y copias juntos, tablas sin
/// vaciar) frente al de referencia: la misma salida con flujos buenos y el
/// mismo error con flujos cortados o estropeados.
#[test]
fn fast_path_matches_reference_path() {
    let mut rng = Rng(0x2545_F491_4F6C_DD1D);
    for case in 0..3000 {
        let (mut input, text) = random_stream(&mut rng);
        assert_eq!(reference(&input).as_deref(), Ok(&text[..]), "caso {case}");
        assert_eq!(serial(&input).as_deref(), Ok(&text[..]), "caso {case}");
        mutate(&mut rng, &mut input);
        assert_eq!(serial(&input), reference(&input), "caso {case} estropeado");
    }
}

/// Símbolos de un bloque casi todo copias cortas, como los de una imagen: de
/// 3 a 40 bytes (a los dos lados de `SHORT_COPY`), con solape o sin él, y a
/// distancias lejanas cuyos códigos no caben con la longitud en la tabla
/// combinada (entradas de solo longitud).
fn copy_heavy_symbols(rng: &mut Rng, text: &mut Vec<u8>, count: usize) -> Vec<Symbol> {
    let mut symbols = Vec::with_capacity(count);
    for _ in 0..count {
        if text.len() < 64 || rng.below(100) < 5 {
            let byte = rng.below(4) as u8;
            text.push(byte);
            symbols.push(Symbol::Literal(byte));
            continue;
        }
        let length = match rng.below(10) {
            0..=6 => 3 + rng.below(8),
            7..=8 => 11 + rng.below(22),
            _ => 33 + rng.below(8),
        };
        let reach = text.len().min(HISTORY);
        let dist = match rng.below(5) {
            0 => 1 + rng.below(length.min(reach)),
            1 => length.min(reach),
            _ => 1 + rng.below(reach),
        };
        for _ in 0..length {
            text.push(text[text.len() - dist]);
        }
        symbols.push(Symbol::Match { length, dist });
    }
    symbols
}

fn write_dynamic_block(w: &mut BitWriter, rng: &mut Rng, symbols: &[Symbol], last: bool) {
    w.bits(last as u32, 1);
    w.bits(2, 2);
    let (lit, dist) = dynamic_lengths(rng, symbols);
    write_dynamic_header(w, rng, &lit, &dist);
    let (lit_codes, dist_codes) = (canonical(&lit), canonical(&dist));
    write_symbols(w, symbols, (&lit_codes, &lit), (&dist_codes, &dist));
}

fn finish_stream(mut w: BitWriter, text: &[u8]) -> Vec<u8> {
    w.align();
    w.out
        .extend_from_slice(&super::super::adler32_update(1, text).to_be_bytes());
    w.out
}

/// Las copias cortas sin solape, los literales y las entradas de solo
/// longitud de la tabla combinada dan lo mismo que el camino de referencia y
/// que el texto, en serie y en paralelo; estropeados, el mismo error.
#[test]
fn copy_heavy_streams_match_in_every_path() {
    let mut rng = Rng(0x6A09_E667_F3BC_C908);
    for case in 0..400 {
        let mut w = BitWriter::default();
        w.out.extend_from_slice(&[0x78, 0x9c]);
        let mut text = Vec::new();
        let blocks = 1 + rng.below(4);
        for b in 0..blocks {
            let count = 200 + rng.below(4000);
            let symbols = copy_heavy_symbols(&mut rng, &mut text, count);
            write_dynamic_block(&mut w, &mut rng, &symbols, b + 1 == blocks);
        }
        let mut input = finish_stream(w, &text);
        assert_eq!(reference(&input).as_deref(), Ok(&text[..]), "caso {case}");
        check_valid(&mut rng, case, &input, &text);
        mutate(&mut rng, &mut input);
        assert_eq!(serial(&input), reference(&input), "caso {case} estropeado");
    }
}

/// Una copia que mira antes del principio de la salida es un error igual en
/// el camino rápido que en el de referencia, también si cae en una entrada de
/// solo longitud.
#[test]
fn copy_before_start_fails_like_reference() {
    let mut rng = Rng(0xBB67_AE85_84CA_A73B);
    for case in 0..200 {
        let mut text = vec![0u8; 64];
        let mut symbols = vec![Symbol::Literal(0)];
        symbols.push(Symbol::Match {
            length: 3 + rng.below(30),
            dist: 2 + rng.below(HISTORY - 1),
        });
        symbols.extend(copy_heavy_symbols(&mut rng, &mut text, 500));
        let mut w = BitWriter::default();
        w.out.extend_from_slice(&[0x78, 0x9c]);
        write_dynamic_block(&mut w, &mut rng, &symbols, true);
        let input = finish_stream(w, &text);
        let expected = reference(&input);
        assert!(expected.is_err(), "caso {case}");
        assert_eq!(serial(&input), expected, "caso {case}");
        let got = inflate_parallel_with_config(&input, None, config(3, 64, 1 << 20));
        assert!(got.is_err(), "caso {case}: paralelo");
    }
}

/// Trozos que pasan a bytes con los grupos llenos de búferes sucios, y la
/// reserva inicial sacada de una pista que se queda corta, se pasa o falta.
#[test]
fn switching_chunks_with_dirty_pools_and_wrong_hints() {
    let mut rng = Rng(0x3C6E_F372_FE94_F82B);
    let mut w = BitWriter::default();
    w.out.extend_from_slice(&[0x78, 0x9c]);
    let mut text = Vec::new();
    for b in 0..40 {
        let symbols: Vec<Symbol> = (0..8000)
            .map(|_| {
                let byte = rng.below(200) as u8;
                text.push(byte);
                Symbol::Literal(byte)
            })
            .collect();
        write_dynamic_block(&mut w, &mut rng, &symbols, b == 39);
    }
    let input = finish_stream(w, &text);
    for hint in [None, Some(1), Some(text.len()), Some(text.len() * 50)] {
        for threads in [1, 3, 10] {
            let pools = super::global_pools();
            for _ in 0..8 {
                pools.u16_pool.lock().unwrap().push(vec![0xAAAA; 100_000]);
                pools.u8_pool.lock().unwrap().push(vec![0x55; 100_000]);
            }
            let cfg = config(threads, input.len() / 8, 1 << 20).for_fixed_output(input.len(), hint);
            let out = inflate_parallel_with_config(&input, hint, cfg);
            assert_eq!(out.ok().as_deref(), Some(&text[..]), "{threads} {hint:?}");
        }
    }
}

#[test]
fn fixed_output_config_bounds_chunk_and_estimate() {
    let cfg = config(10, 2 << 20, 1 << 20).for_fixed_output(1000, Some(1140));
    assert_eq!((cfg.chunk_bytes, cfg.expansion_percent), (512 << 10, 114));
    let low = config(10, 64, 1 << 20).for_fixed_output(1000, Some(10));
    assert_eq!((low.chunk_bytes, low.expansion_percent), (64, 100));
    let high = config(10, 64, 1 << 20).for_fixed_output(1000, Some(1 << 30));
    assert_eq!(high.expansion_percent, 300);
    let none = config(10, 64, 1 << 20).for_fixed_output(1000, None);
    assert_eq!(none.expansion_percent, 300);
}

/// Símbolos de un bloque casi todo literales de un alfabeto diminuto (códigos
/// de 1 a 4 bits): cada consulta de la tabla combinada entrega una pareja, y
/// el fin de bloque, una copia o el límite de la salida caen tras el primer
/// literal con frecuencia.
fn tiny_alphabet_symbols(rng: &mut Rng, text: &mut Vec<u8>, count: usize) -> Vec<Symbol> {
    let alphabet = 1 + rng.below(6);
    let literal_pct = [100, 97, 85][rng.below(3)];
    let mut symbols = Vec::with_capacity(count);
    for _ in 0..count {
        if text.len() < 3 || rng.below(100) < literal_pct {
            let byte = rng.below(alphabet + 1) as u8;
            text.push(byte);
            symbols.push(Symbol::Literal(byte));
            continue;
        }
        let length = 3 + rng.below(30);
        let dist = 1 + rng.below(text.len().min(HISTORY));
        for _ in 0..length {
            text.push(text[text.len() - dist]);
        }
        symbols.push(Symbol::Match { length, dist });
    }
    symbols
}

/// Escribe un bloque guardado, fijo o dinámico de alfabeto diminuto.
fn write_tiny_block(w: &mut BitWriter, rng: &mut Rng, text: &mut Vec<u8>, last: bool) {
    let size = [6, 40, 700, 9000][rng.below(4)];
    let count = 1 + rng.below(size);
    if rng.below(8) == 0 {
        w.bits(last as u32, 1);
        w.bits(0, 2);
        w.align();
        w.bits(count as u32, 16);
        w.bits(!count as u32 & 0xFFFF, 16);
        for _ in 0..count {
            let byte = rng.next() as u8;
            text.push(byte);
            w.bits(byte as u32, 8);
        }
        return;
    }
    let symbols = tiny_alphabet_symbols(rng, text, count);
    if rng.below(6) == 0 {
        w.bits(last as u32, 1);
        w.bits(1, 2);
        let (lit, dist) = fixed_lengths();
        let (lit_codes, dist_codes) = (canonical(&lit), canonical(&dist));
        write_symbols(w, &symbols, (&lit_codes, &lit), (&dist_codes, &dist));
    } else {
        write_dynamic_block(w, rng, &symbols, last);
    }
}

/// Flujos de alfabeto diminuto con bloques guardados, fijos y dinámicos
/// mezclados: la misma salida en serie, por trozos, en paralelo y por el
/// camino de referencia; cortados o estropeados, el mismo error.
#[test]
fn literal_pair_streams_match_in_every_path() {
    let mut rng = Rng(0x510E_527F_ADE6_82D1);
    for case in 0..1500 {
        let mut w = BitWriter::default();
        w.out.extend_from_slice(&[0x78, 0x9c]);
        let mut text = Vec::new();
        let blocks = 1 + rng.below(6);
        for b in 0..blocks {
            write_tiny_block(&mut w, &mut rng, &mut text, b + 1 == blocks);
        }
        let mut input = finish_stream(w, &text);
        assert_eq!(reference(&input).as_deref(), Ok(&text[..]), "caso {case}");
        check_valid(&mut rng, case, &input, &text);
        mutate(&mut rng, &mut input);
        assert_eq!(serial(&input), reference(&input), "caso {case} estropeado");
    }
}

/// Un solo bloque de literales cuyo final cae justo en el límite del búfer de
/// trabajo, con un literal de pareja a cada lado: la pareja no puede dejar
/// escrito de menos ni de más, y la entrada cortada en cualquier punto da el
/// mismo error que el camino de referencia.
#[test]
fn literal_pairs_at_the_buffer_edge_match_reference() {
    let mut rng = Rng(0x1F83_D9AB_FB41_BD6B);
    let limits = [
        super::super::BUF_SIZE - super::super::HUFFMAN_SLACK,
        super::super::BUF_SIZE - super::super::HISTORY_SIZE - super::super::HUFFMAN_SLACK,
        super::super::BUF_SIZE,
    ];
    for limit in limits {
        for count in limit - 6..limit + 6 {
            let mut text = Vec::new();
            let symbols: Vec<Symbol> = (0..count)
                .map(|_| {
                    let byte = rng.below(3) as u8;
                    text.push(byte);
                    Symbol::Literal(byte)
                })
                .collect();
            let mut w = BitWriter::default();
            w.out.extend_from_slice(&[0x78, 0x9c]);
            write_dynamic_block(&mut w, &mut rng, &symbols, true);
            let input = finish_stream(w, &text);
            assert_eq!(serial(&input).as_deref(), Ok(&text[..]), "{count}");
            assert_eq!(streamed(&input, 4096).as_deref(), Ok(&text[..]), "{count}");
            for cut in [input.len() - 1, input.len() / 2, 9, 3] {
                assert_eq!(
                    serial(&input[..cut]),
                    reference(&input[..cut]),
                    "{count} {cut}"
                );
            }
        }
    }
}
