//! Sonda de inflado en la GPU (ADR 0014, encargo gigagpu-1).
//!
//! Uso: `gpu_inflate_probe PDF MB_COMPRIMIDOS [gpu]`
//!
//! Decodifica en serie, con un decodificador de referencia propio, los
//! primeros `MB_COMPRIMIDOS` del flujo de la imagen del gigapíxel y da la
//! estructura de sus bloques Deflate. Con `gpu`, decodifica además esos mismos
//! bloques en la GPU, uno por hilo y sin conocer la ventana (marcas), y compara
//! los bytes con los de la referencia.

use std::path::Path;
use std::time::Instant;
use teseo::content::build_scene;
use teseo::document::Document;
use teseo::pages::PageTree;
use teseo::scene::{ImageData, Op};
use teseo::sys::metal::Compute;

/// Un bloque Deflate decodificado por la referencia.
#[derive(Clone, Debug)]
struct Block {
    kind: u8,
    start_bit: usize,
    end_bit: usize,
    out_start: usize,
    out_len: usize,
    literals: usize,
    matches: usize,
}

struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Bits<'_> {
    fn peek(&self, n: u32) -> u32 {
        let byte = self.pos >> 3;
        let mut word = 0u64;
        for i in 0..8 {
            word |= u64::from(*self.data.get(byte + i).unwrap_or(&0)) << (8 * i);
        }
        ((word >> (self.pos & 7)) & ((1u64 << n) - 1)) as u32
    }

    fn take(&mut self, n: u32) -> u32 {
        let value = self.peek(n);
        self.pos += n as usize;
        value
    }
}

/// Tabla de decodificación de 15 bits: `símbolo | longitud << 16`.
fn build_table(lengths: &[u8]) -> Vec<u32> {
    let mut count = [0u32; 16];
    for &l in lengths {
        count[l as usize] += 1;
    }
    count[0] = 0;
    let mut next = [0u32; 16];
    let mut code = 0;
    for bits in 1..16 {
        code = (code + count[bits - 1]) << 1;
        next[bits] = code;
    }
    let mut table = vec![0u32; 1 << 15];
    for (sym, &l) in lengths.iter().enumerate() {
        if l == 0 {
            continue;
        }
        let code = next[l as usize];
        next[l as usize] += 1;
        let mut rev = 0;
        for i in 0..l {
            rev |= ((code >> i) & 1) << (l - 1 - i);
        }
        let mut idx = rev as usize;
        while idx < (1 << 15) {
            table[idx] = sym as u32 | u32::from(l) << 16;
            idx += 1 << l;
        }
    }
    table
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
const ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

fn dynamic_tables(bits: &mut Bits) -> (Vec<u32>, Vec<u32>) {
    let hlit = bits.take(5) as usize + 257;
    let hdist = bits.take(5) as usize + 1;
    let hclen = bits.take(4) as usize + 4;
    let mut cl = [0u8; 19];
    for &o in ORDER.iter().take(hclen) {
        cl[o] = bits.take(3) as u8;
    }
    let cl_table = build_table(&cl);
    let mut lengths = vec![0u8; hlit + hdist];
    let mut i = 0;
    while i < hlit + hdist {
        let e = cl_table[bits.peek(15) as usize];
        bits.pos += (e >> 16) as usize;
        let sym = e & 0xffff;
        let (value, repeat) = match sym {
            0..=15 => (sym as u8, 1),
            16 => (lengths[i - 1], 3 + bits.take(2) as usize),
            17 => (0, 3 + bits.take(3) as usize),
            _ => (0, 11 + bits.take(7) as usize),
        };
        for _ in 0..repeat {
            lengths[i] = value;
            i += 1;
        }
    }
    (build_table(&lengths[..hlit]), build_table(&lengths[hlit..]))
}

/// Decodifica en serie hasta que un bloque empieza pasado `limit_bits`.
fn reference(data: &[u8], limit_bits: usize) -> (Vec<u8>, Vec<Block>) {
    let mut bits = Bits { data, pos: 16 };
    let mut out: Vec<u8> = Vec::new();
    let mut blocks = Vec::new();
    loop {
        let start_bit = bits.pos;
        if start_bit >= limit_bits {
            break;
        }
        let final_block = bits.take(1) == 1;
        let kind = bits.take(2) as u8;
        let out_start = out.len();
        let (mut literals, mut matches) = (0, 0);
        if kind == 0 {
            bits.pos = bits.pos.div_ceil(8) * 8;
            let len = bits.take(16) as usize;
            bits.take(16);
            let at = bits.pos / 8;
            out.extend_from_slice(&data[at..at + len]);
            bits.pos += 8 * len;
        } else {
            let (lit, dist) = if kind == 2 {
                dynamic_tables(&mut bits)
            } else {
                panic!("bloque fijo")
            };
            loop {
                let e = lit[bits.peek(15) as usize];
                bits.pos += (e >> 16) as usize;
                let sym = (e & 0xffff) as usize;
                if sym < 256 {
                    out.push(sym as u8);
                    literals += 1;
                } else if sym == 256 {
                    break;
                } else {
                    let s = sym - 257;
                    let len = LEN_BASE[s] as usize + bits.take(u32::from(LEN_EXTRA[s])) as usize;
                    let e = dist[bits.peek(15) as usize];
                    bits.pos += (e >> 16) as usize;
                    let d = (e & 0xffff) as usize;
                    let dist = DIST_BASE[d] as usize + bits.take(u32::from(DIST_EXTRA[d])) as usize;
                    for _ in 0..len {
                        out.push(out[out.len() - dist]);
                    }
                    matches += 1;
                }
            }
        }
        blocks.push(Block {
            kind,
            start_bit,
            end_bit: bits.pos,
            out_start,
            out_len: out.len() - out_start,
            literals,
            matches,
        });
        if final_block {
            break;
        }
    }
    (out, blocks)
}

/// Kernel de prueba: un hilo decodifica una racha de bloques dinámicos sin
/// conocer la ventana. Los bytes que apuntan antes de la racha salen como
/// marcas `0x8000 | índice en la ventana de 32 KiB`.
const KERNEL: &str = r"
#include <metal_stdlib>
using namespace metal;

constant ushort LEN_BASE[29] = {3,4,5,6,7,8,9,10,11,13,15,17,19,23,27,31,35,43,51,59,67,83,99,115,131,163,195,227,258};
constant uchar LEN_EXTRA[29] = {0,0,0,0,0,0,0,0,1,1,1,1,2,2,2,2,3,3,3,3,4,4,4,4,5,5,5,5,0};
constant ushort DIST_BASE[30] = {1,2,3,4,5,7,9,13,17,25,33,49,65,97,129,193,257,385,513,769,1025,1537,2049,3073,4097,6145,8193,12289,16385,24577};
constant uchar DIST_EXTRA[30] = {0,0,0,0,1,1,2,2,3,3,4,4,5,5,6,6,7,7,8,8,9,9,10,10,11,11,12,12,13,13};
constant uchar ORDER[19] = {16,17,18,0,8,7,9,6,10,5,11,4,12,3,13,2,14,1,15};

#define LIT 0
#define DIST (1 << LIT_BITS)
#define LCOUNT (DIST + (1 << DIST_BITS))
#define LSYM (LCOUNT + 16)
#define DCOUNT (LSYM + 288)
#define DSYM (DCOUNT + 16)
#define LENS (DSYM + 32)
#define STRIDE (LENS + 320)

struct Bits { device const uint *in; ulong buf; uint cnt; uint word; };

inline void refill(thread Bits &b) {
    if (b.cnt < 32) { b.buf |= ulong(b.in[b.word]) << b.cnt; b.word++; b.cnt += 32; }
}
inline uint take(thread Bits &b, uint n) {
    refill(b);
    uint v = uint(b.buf & ((1ul << n) - 1));
    b.buf >>= n; b.cnt -= n;
    return v;
}

template <typename C, typename S>
inline int slow_decode(thread Bits &b, C counts, S syms) {
    refill(b);
    int code = 0, first = 0, index = 0;
    for (uint len = 1; len <= 15; len++) {
        code |= int((b.buf >> (len - 1)) & 1);
        int count = counts[len];
        if (code - count < first) {
            b.buf >>= len; b.cnt -= len;
            return syms[index + (code - first)];
        }
        index += count; first += count; first <<= 1; code <<= 1;
    }
    return -1;
}

template <typename L, typename T, typename C, typename S>
inline void build(L lens, uint n, T tab, uint bits, C counts, S syms) {
    uint size = 1u << bits;
    for (uint i = 0; i < 16; i++) counts[i] = 0;
    for (uint i = 0; i < n; i++) counts[lens[i]]++;
    counts[0] = 0;
    uint next[16], offs[16];
    uint code = 0, off = 0;
    for (uint l = 1; l < 16; l++) {
        code = (code + (l > 1 ? counts[l - 1] : 0)) << 1;
        next[l] = code; offs[l] = off; off += counts[l];
    }
    for (uint i = 0; i < size; i++) tab[i] = 0;
    for (uint i = 0; i < n; i++) {
        uint l = lens[i];
        if (l == 0) continue;
        syms[offs[l]++] = i;
        uint c = next[l]++;
        if (l <= bits) {
            uint rev = reverse_bits(c) >> (32 - l);
            ushort e = (l << 9) | i;
            for (uint idx = rev; idx < size; idx += 1u << l) tab[idx] = e;
        }
    }
}

kernel void inflate_segments(device const uint *in [[buffer(0)]],
    device const uint4 *segs [[buffer(1)]], device ushort *out [[buffer(2)]],
    device uint2 *result [[buffer(3)]], device ushort *scratch [[buffer(4)]],
    uint tid [[thread_position_in_grid]]) {
    uint4 seg = segs[tid];                 // inicio en bits, bloques, base, capacidad
    device ushort *s = scratch + ulong(tid) * STRIDE;
    device ushort *o_base = out + seg.z;
    uint o = 0, cap = seg.w, status = 0;
    Bits b; b.in = in; b.buf = 0; b.cnt = 0; b.word = seg.x >> 5;
    refill(b); b.buf >>= (seg.x & 31); b.cnt -= (seg.x & 31);
    for (uint blk = 0; blk < seg.y && status == 0; blk++) {
        uint last = take(b, 1); uint type = take(b, 2);
        if (type != 2) { status = 3; break; }
        uint hlit = take(b, 5) + 257, hdist = take(b, 5) + 1, hclen = take(b, 4) + 4;
        ushort cl[19]; for (uint i = 0; i < 19; i++) cl[i] = 0;
        for (uint i = 0; i < hclen; i++) cl[ORDER[i]] = take(b, 3);
        ushort ccount[16], csym[19];
        build(cl, 19, s + LIT, 7, ccount, csym);       // la tabla primaria no se usa
        uint total = hlit + hdist;
        for (uint i = 0; i < total;) {
            int sym = slow_decode(b, ccount, csym);
            if (sym < 0) { status = 4; break; }
            uint rep = 1; ushort val = sym;
            if (sym == 16) { if (i == 0) { status = 4; break; } val = s[LENS + i - 1]; rep = 3 + take(b, 2); }
            else if (sym == 17) { val = 0; rep = 3 + take(b, 3); }
            else if (sym == 18) { val = 0; rep = 11 + take(b, 7); }
            if (i + rep > total) { status = 4; break; }
            for (uint k = 0; k < rep; k++) s[LENS + i++] = val;
        }
        if (status) break;
        build(s + LENS, hlit, s + LIT, LIT_BITS, s + LCOUNT, s + LSYM);
        build(s + LENS + hlit, hdist, s + DIST, DIST_BITS, s + DCOUNT, s + DSYM);
        for (;;) {
            refill(b);
            ushort e = s[LIT + (b.buf & ((1u << LIT_BITS) - 1))];
            int sym;
            if (e >> 9) { b.buf >>= (e >> 9); b.cnt -= (e >> 9); sym = e & 511; }
            else { sym = slow_decode(b, s + LCOUNT, s + LSYM); }
            if (sym < 256) {
                if (sym < 0 || o >= cap) { status = 5; break; }
#ifndef NO_OUT
                o_base[o] = sym;
#endif
                o++;
            } else if (sym == 256) {
                break;
            } else {
                uint k = sym - 257;
                if (k >= 29) { status = 6; break; }
                uint len = LEN_BASE[k] + take(b, LEN_EXTRA[k]);
                refill(b);
                ushort d = s[DIST + (b.buf & ((1u << DIST_BITS) - 1))];
                int dsym;
                if (d >> 9) { b.buf >>= (d >> 9); b.cnt -= (d >> 9); dsym = d & 511; }
                else { dsym = slow_decode(b, s + DCOUNT, s + DSYM); }
                if (dsym < 0 || dsym >= 30) { status = 7; break; }
                uint dist = DIST_BASE[dsym] + take(b, DIST_EXTRA[dsym]);
                if (o + len > cap) { status = 8; break; }
                // Las lecturas son siempre anteriores a esta copia: sin dependencia
                // entre el byte que se escribe y el siguiente que se lee.
                int src = int(o) - int(dist);
                uint start = o;
#ifndef NO_OUT
                for (uint j = 0; j < len; j++) {
                    o_base[o + j] = src < 0 ? ushort(0x8000 | (32768 + src)) : o_base[src];
                    src++;
                    if (src == int(start)) src = int(start) - int(dist);
                }
#endif
                o += len;
            }
        }
        if (last) break;
    }
    result[tid] = uint2(o, status);
}
";

fn image_stream(path: &Path) -> (teseo::source::Source, std::ops::Range<usize>) {
    let doc = Document::open(path).expect("abrir");
    let tree = PageTree::open(&doc).expect("árbol");
    let page = tree.page(&doc, 1).expect("página 1");
    let scene = build_scene(&doc, &page).expect("escena");
    for node in &scene.nodes {
        for op in &node.ops {
            if let Op::Image { image, .. } = op
                && let ImageData::Flate { source, range } = &scene.images[image.index()].data
            {
                return (source.clone(), range.clone());
            }
        }
    }
    panic!("la página 1 no tiene imagen Flate");
}

/// Cuenta cuántas marcas quedan en la salida y dónde está la última de cada
/// racha, y comprueba que, resueltas con la ventana de la referencia, dan los
/// mismos bytes.
fn verify(out: &[u16], reference: &[u8], segs: &[[u32; 4]], lens: &[[u32; 2]]) -> bool {
    let mut markers = 0usize;
    let mut bad = 0usize;
    let mut last_marker: Vec<usize> = Vec::new();
    for (seg, res) in segs.iter().zip(lens) {
        let base = seg[2] as usize;
        let mut last = 0;
        for k in 0..res[0] as usize {
            let v = out[base + k];
            let byte = if v >= 0x8000 {
                markers += 1;
                last = k + 1;
                let at = (base + k) as isize - k as isize - 32768 + (v & 0x7fff) as isize;
                if at < 0 { 0 } else { reference[at as usize] }
            } else {
                v as u8
            };
            if byte != reference[base + k] {
                bad += 1;
            }
        }
        last_marker.push(last);
    }
    let covered: usize = lens.iter().map(|r| r[0] as usize).sum();
    println!(
        "verificación: bytes distintos={bad} de {covered}; marcas={markers} ({:.3} %)",
        100.0 * markers as f64 / covered as f64
    );
    println!(
        "última marca desde el inicio de la racha (bytes): p50={} p90={} p99={} max={}",
        percentile(&mut last_marker, 0.5),
        percentile(&mut last_marker, 0.9),
        percentile(&mut last_marker, 0.99),
        percentile(&mut last_marker, 1.0)
    );
    bad == 0
}

fn gpu_probe(
    stream: &[u8],
    reference: &[u8],
    blocks: &[Block],
    per_thread: usize,
    group: usize,
    bits: (u32, u32),
) {
    let stride = (1usize << bits.0) + (1usize << bits.1) + 16 + 288 + 16 + 32 + 320;
    let extra = std::env::var("PROBE_DEFINES").unwrap_or_default();
    let source = format!(
        "#define LIT_BITS {}\n#define DIST_BITS {}\n{extra}\n{KERNEL}",
        bits.0, bits.1
    );
    let source = std::ffi::CString::new(source).expect("fuente");
    let opened = Instant::now();
    let Some(gpu) = Compute::open(&source, &[c"inflate_segments"]) else {
        println!("GPU: no hay Metal o el kernel no compila");
        return;
    };
    println!(
        "GPU abierta y kernel compilado: {:.1} ms",
        opened.elapsed().as_secs_f64() * 1e3
    );
    let mut segs: Vec<[u32; 4]> = Vec::new();
    for group in blocks.chunks(per_thread) {
        let cap: usize = group.iter().map(|b| b.out_len).sum();
        segs.push([
            group[0].start_bit as u32,
            group.len() as u32,
            group[0].out_start as u32,
            cap as u32,
        ]);
    }
    let comp_bytes = (blocks.last().unwrap().end_bit / 8 + 1).min(stream.len());
    let flat: Vec<u32> = segs.iter().flatten().copied().collect();
    let (input, seg_buf) = (
        gpu.buffer::<u8>(comp_bytes + 64),
        gpu.buffer::<u32>(flat.len()),
    );
    let out = gpu.buffer::<u16>(reference.len());
    let result = gpu.buffer::<u32>(2 * segs.len());
    let scratch = gpu.buffer::<u16>(stride * segs.len());
    let (Some(input), Some(seg_buf), Some(out), Some(result), Some(scratch)) =
        (input, seg_buf, out, result, scratch)
    else {
        println!("GPU: no hay memoria para los búferes");
        return;
    };
    input.write(0, &stream[..comp_bytes]);
    seg_buf.write(0, &flat);
    let mut best = f64::MAX;
    let rounds: usize = std::env::var("PROBE_ROUNDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(4);
    for round in 0..rounds {
        let wall = Instant::now();
        let secs = gpu
            .run(
                0,
                &[&input, &seg_buf, &out, &result, &scratch],
                &[],
                segs.len(),
                group,
            )
            .expect("lanzar");
        let wall = wall.elapsed().as_secs_f64();
        println!(
            "ronda {round}: GPU {:.1} ms, pared {:.1} ms, {:.2} GB/s de salida, {:.2} GB/s comprimidos",
            secs * 1e3,
            wall * 1e3,
            reference.len() as f64 / 1e9 / secs,
            comp_bytes as f64 / 1e9 / secs
        );
        best = best.min(secs);
    }
    println!(
        "hilos={} bloques por hilo={per_thread}  mejor: {:.2} GB/s de salida",
        segs.len(),
        reference.len() as f64 / 1e9 / best
    );
    let mut raw = vec![0u32; 2 * segs.len()];
    result.read(0, &mut raw);
    let lens: Vec<[u32; 2]> = raw.chunks(2).map(|c| [c[0], c[1]]).collect();
    let failed = lens.iter().filter(|r| r[1] != 0).count();
    println!("hilos con error: {failed}");
    let mut decoded = vec![0u16; reference.len()];
    out.read(0, &mut decoded);
    verify(&decoded, reference, &segs, &lens);
}

fn percentile(values: &mut [usize], p: f64) -> usize {
    values.sort_unstable();
    values[((values.len() - 1) as f64 * p) as usize]
}

fn print_stats(blocks: &[Block], out_len: usize) {
    let kinds = |k| blocks.iter().filter(|b| b.kind == k).count();
    println!(
        "bloques={} (almacenados {}, dinámicos {}) salida={:.1} MB",
        blocks.len(),
        kinds(0),
        kinds(2),
        out_len as f64 / 1e6
    );
    let mut comp: Vec<usize> = blocks
        .iter()
        .map(|b| (b.end_bit - b.start_bit) / 8)
        .collect();
    let mut outs: Vec<usize> = blocks.iter().map(|b| b.out_len).collect();
    println!(
        "comprimido por bloque (bytes): min={} p10={} p50={} p90={} max={}",
        percentile(&mut comp, 0.0),
        percentile(&mut comp, 0.1),
        percentile(&mut comp, 0.5),
        percentile(&mut comp, 0.9),
        percentile(&mut comp, 1.0)
    );
    println!(
        "salida por bloque (bytes): min={} p10={} p50={} p90={} max={}",
        percentile(&mut outs, 0.0),
        percentile(&mut outs, 0.1),
        percentile(&mut outs, 0.5),
        percentile(&mut outs, 0.9),
        percentile(&mut outs, 1.0)
    );
    let lits: usize = blocks.iter().map(|b| b.literals).sum();
    let mats: usize = blocks.iter().map(|b| b.matches).sum();
    println!(
        "literales={lits} copias={mats} símbolos={} salida/símbolo={:.2}",
        lits + mats,
        out_len as f64 / (lits + mats) as f64
    );
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let path = Path::new(&args[0]);
    let megabytes: usize = args[1].parse().expect("MB");
    let (source, range) = image_stream(path);
    let stream = &source[range];
    let limit = (megabytes << 20).min(stream.len());
    let end = (limit + (16 << 20)).min(stream.len());
    let t = Instant::now();
    let (out, blocks) = reference(&stream[..end], limit * 8);
    let elapsed = t.elapsed().as_secs_f64();
    println!(
        "referencia en serie: {:.2} s, {:.1} MB/s de salida",
        elapsed,
        out.len() as f64 / 1e6 / elapsed
    );
    print_stats(&blocks, out.len());
    if args.get(2).map(String::as_str) == Some("gpu") {
        let per_thread: usize = args
            .get(3)
            .map_or(1, |v| v.parse().expect("bloques por hilo"));
        let group: usize = args.get(4).map_or(32, |v| v.parse().expect("grupo"));
        let lit: u32 = args.get(5).map_or(10, |v| v.parse().expect("bits"));
        let dist: u32 = args.get(6).map_or(9, |v| v.parse().expect("bits"));
        gpu_probe(stream, &out, &blocks, per_thread, group, (lit, dist));
    }
}
