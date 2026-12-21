//! Mide PPM (P6) y escribe el análisis en JSON, con las mismas claves que
//! `oraculo/medir.mjs`, para compararlos con `oraculo/comparar.mjs`.
//!
//! Uso: `cargo run --release -p pliego-motor --example medir -- [--runs N]
//! [--fiel] a.ppm b.ppm ...`

use pliego_motor::{Analysis, Bounds, MeasureOptions, Raster, measure_raster_with, register};
use std::fmt::Write as _;
use std::time::Instant;

mod ayuda;
use ayuda::read_ppm;

fn num(x: f64) -> String {
    if x.is_finite() {
        format!("{x:?}")
    } else {
        "null".into()
    }
}

fn bounds(b: &Bounds) -> String {
    format!(
        "{{\"left\":{},\"top\":{},\"right\":{},\"bottom\":{}}}",
        num(b.left),
        num(b.top),
        num(b.right),
        num(b.bottom)
    )
}

fn list<T: Copy + Into<f64>>(v: &[T]) -> String {
    let items: Vec<String> = v.iter().map(|&x| num(x.into())).collect();
    format!("[{}]", items.join(","))
}

fn opt_bounds(b: &Option<Bounds>) -> String {
    b.as_ref().map_or("null".into(), bounds)
}

pub fn analysis_json(a: &Analysis) -> String {
    let mut s = String::new();
    let _ = write!(
        s,
        "{{\"angle\":{},\"shift\":{},\"unrotatedShift\":{},\"review\":{},\"paper\":{}",
        num(f64::from(a.angle)),
        num(f64::from(a.shift)),
        num(f64::from(a.unrotated_shift)),
        a.review,
        list(&a.paper)
    );
    if let Some(st) = &a.stock {
        let folds: Vec<String> = st
            .folds
            .iter()
            .map(|f| f.as_ref().map_or("null".into(), |v| list(v)))
            .collect();
        let rim = st
            .rim
            .as_ref()
            .map_or(String::new(), |r| format!(",\"rim\":{}", bounds(r)));
        let _ = write!(
            s,
            ",\"stock\":{{\"color\":{},\"grain\":{},\"frame\":{}{},\"field\":{},\"folds\":[{}]}}",
            list(&st.color),
            num(st.grain),
            bounds(&st.frame),
            rim,
            list(&st.field),
            folds.join(",")
        );
    }
    if let Some(i) = &a.ink {
        let _ = write!(
            s,
            ",\"ink\":{{\"black\":{},\"bleed\":{},\"pigment\":{}}}",
            num(i.black),
            num(i.bleed),
            num(i.pigment)
        );
    }
    if a.print.is_some() {
        let _ = write!(s, ",\"print\":{}", opt_bounds(&a.print));
    }
    if a.bbox.is_some() {
        let _ = write!(s, ",\"box\":{}", opt_bounds(&a.bbox));
    }
    if a.ruled {
        s.push_str(",\"ruled\":true");
    } else {
        s.push_str(",\"ruled\":false");
    }
    if let Some(c) = &a.capture {
        let _ = write!(
            s,
            ",\"capture\":{{\"aspect\":{},\"scale\":{},\"frame\":{}}}",
            num(c.aspect),
            num(c.scale),
            bounds(&c.frame)
        );
    }
    if let Some(c) = &a.corners {
        let pts: Vec<String> = c
            .iter()
            .map(|p| format!("{{\"x\":{},\"y\":{}}}", num(p.x), num(p.y)))
            .collect();
        let _ = write!(s, ",\"corners\":[{}]", pts.join(","));
    }
    let _ = write!(s, ",\"aspect\":{}}}", num(a.aspect));
    s
}

fn main() {
    let mut runs = 1usize;
    let mut files = Vec::new();
    let mut parabolic = false;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--runs" => runs = args.next().and_then(|v| v.parse().ok()).unwrap_or(1),
            "--parabolico" => parabolic = true,
            _ => files.push(a),
        }
    }
    let mut out = String::from("{\"files\":[");
    for (n, path) in files.iter().enumerate() {
        let raster = read_ppm(path);
        let opts = MeasureOptions { parabolic };
        let mut times = Vec::new();
        let mut result = None;
        for _ in 0..runs.max(1) {
            let t = Instant::now();
            let a = measure_raster_with(&raster, &opts).expect("imagen válida");
            times.push(t.elapsed().as_secs_f64() * 1000.0);
            result = Some(a);
        }
        times.sort_by(|a, b| a.total_cmp(b));
        let name = std::path::Path::new(path)
            .file_name()
            .map_or(String::new(), |s| s.to_string_lossy().into_owned());
        if n > 0 {
            out.push(',');
        }
        let _ = write!(
            out,
            "{{\"file\":\"{}\",\"width\":{},\"height\":{},\"measure\":{},\"measure_ms_median\":{}}}",
            name,
            raster.width,
            raster.height,
            analysis_json(&result.expect("al menos una medida")),
            num(times[times.len() / 2])
        );
    }
    out.push_str("],\"register\":{");
    let pages: Vec<(Raster, Analysis)> = files
        .iter()
        .map(|f| {
            let r = read_ppm(f);
            let a = measure_raster_with(&r, &MeasureOptions { parabolic }).expect("imagen válida");
            (r, a)
        })
        .collect();
    let analyses: Vec<Analysis> = pages.iter().map(|(_, a)| a.clone()).collect();
    let sizes: Vec<(u32, u32)> = pages.iter().map(|(r, _)| (r.width, r.height)).collect();
    let mut first = true;
    for (i, l) in register(&analyses, &sizes)
        .iter()
        .enumerate()
        .filter(|(_, l)| l.valid)
    {
        if !first {
            out.push(',');
        }
        first = false;
        let size = l.size.map_or(String::new(), |(w, h)| {
            format!(",\"size\":{{\"width\":{},\"height\":{}}}", num(w), num(h))
        });
        let photo = if l.photo { "\"photo\":true," } else { "" };
        let _ = write!(
            out,
            "\"{i}\":{{{photo}\"width\":{},\"height\":{},\"offset\":{}{size}}}",
            num(l.width),
            num(l.height),
            num(l.offset)
        );
    }
    out.push_str("}}");
    println!("{out}");
}
