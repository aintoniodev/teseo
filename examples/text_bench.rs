//! Texto de la primera página de cada PDF: qué sale y cuánto tarda.
//!
//! Uso: `text_bench REPETICIONES PDF...`

use std::time::Instant;
use teseo::document::Document;
use teseo::pages::PageTree;
use teseo::text::{page_text, search};

fn main() {
    let mut args = std::env::args().skip(1);
    let reps: usize = args.next().and_then(|n| n.parse().ok()).unwrap_or(5);
    for path in args {
        report(&path, reps);
    }
}

fn report(path: &str, reps: usize) {
    let start = Instant::now();
    let opened = Document::open(path.as_ref()).and_then(|doc| {
        let tree = PageTree::open(&doc)?;
        let page = tree.page(&doc, 1)?;
        Ok((doc, page))
    });
    let open_ms = start.elapsed().as_secs_f64() * 1e3;
    let (doc, page) = match opened {
        Ok(pair) => pair,
        Err(e) => return println!("{path}: no abre: {e}"),
    };
    let mut times = Vec::new();
    let mut last = None;
    for _ in 0..reps {
        let t = Instant::now();
        let text = page_text(&doc, &page);
        times.push(t.elapsed().as_secs_f64() * 1e3);
        last = Some(text);
    }
    times.sort_by(f64::total_cmp);
    let (min, median) = (times[0], times[times.len() / 2]);
    match last {
        Some(Ok(text)) => {
            let sample: String = text.text().chars().take(160).collect();
            let hits = search(&text, "a").len();
            println!(
                "{path}\n  abrir+página {open_ms:.2} ms; texto min {min:.3} ms, mediana {median:.3} ms; \
                 {} caracteres; \"a\": {hits} coincidencias\n  {:?}",
                text.chars.len(),
                sample
            );
        }
        Some(Err(e)) => println!("{path}: error al extraer: {e} (abrir {open_ms:.2} ms)"),
        None => {}
    }
}
