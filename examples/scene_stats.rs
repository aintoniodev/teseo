//! Construye y mide la escena de una página de los PDF reales.
//!
//! Uso: `scene_stats [FICHERO:PAGINA ...]`. Sin argumentos mide la página 1 de
//! los nueve PDF y las páginas 2 y 1000 de `infinito`.

use std::path::PathBuf;
use std::time::Instant;
use teseo::content::build_scene;
use teseo::document::Document;
use teseo::pages::PageTree;

struct Target {
    path: PathBuf,
    page: u32,
}

fn arena_out_dir() -> PathBuf {
    match std::env::var_os("TESEO_ARENA_OUT") {
        Some(value) => PathBuf::from(value),
        None => PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join(".arena")
            .join("out"),
    }
}

fn default_targets() -> Vec<Target> {
    let dir = arena_out_dir();
    let names = [
        "fractal",
        "babel",
        "oraculo",
        "guiones",
        "ovillo",
        "abismo",
        "malla",
        "gigapixel",
        "infinito",
    ];
    let mut out = Vec::new();
    for name in names {
        out.push(Target {
            path: dir.join(format!("singularidad_{name}.pdf")),
            page: 1,
        });
    }
    out.push(Target {
        path: dir.join("singularidad_babel.pdf"),
        page: 2,
    });
    out.push(Target {
        path: dir.join("singularidad_infinito.pdf"),
        page: 2,
    });
    out.push(Target {
        path: dir.join("singularidad_infinito.pdf"),
        page: 1000,
    });
    out
}

fn parse_targets() -> Result<Vec<Target>, String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        return Ok(default_targets());
    }
    let mut out = Vec::new();
    for arg in args {
        let (path, page) = arg
            .rsplit_once(':')
            .ok_or_else(|| format!("uso: FICHERO:PAGINA, recibido {arg}"))?;
        let page: u32 = page
            .parse()
            .map_err(|_| format!("página no válida: {page}"))?;
        out.push(Target {
            path: PathBuf::from(path),
            page,
        });
    }
    Ok(out)
}

fn main() {
    let targets = match parse_targets() {
        Ok(t) => t,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    };
    for target in &targets {
        let name = target
            .path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| target.path.display().to_string());
        let t = Instant::now();
        let doc = match Document::open(&target.path) {
            Ok(d) => d,
            Err(e) => {
                println!("{name} p{}: ERROR abrir: {e}", target.page);
                continue;
            }
        };
        let open_s = t.elapsed().as_secs_f64();
        let t = Instant::now();
        let tree = match PageTree::open(&doc) {
            Ok(t) => t,
            Err(e) => {
                println!("{name} p{}: ERROR árbol: {e}", target.page);
                continue;
            }
        };
        let page = match tree.page(&doc, target.page) {
            Ok(p) => p,
            Err(e) => {
                println!("{name} p{}: ERROR página: {e}", target.page);
                continue;
            }
        };
        let page_s = t.elapsed().as_secs_f64();
        let t = Instant::now();
        let result = build_scene(&doc, &page);
        let scene_s = t.elapsed().as_secs_f64();
        match result {
            Ok(scene) => {
                let ops: usize = scene.nodes.iter().map(|n| n.ops.len()).sum();
                println!(
                    "{name} p={} abrir={:.6}s pagina={:.6}s build_scene={:.6}s nodos={} ops={} trazados={} estados={} recortes={} sombreados={} imagenes={} trazos={} matrices={} pinturas={} mosaicos={} series={} glifos={}",
                    target.page,
                    open_s,
                    page_s,
                    scene_s,
                    scene.nodes.len(),
                    ops,
                    scene.paths.len(),
                    scene.states.len(),
                    scene.clips.len(),
                    scene.shadings.len(),
                    scene.images.len(),
                    scene.strokes.len(),
                    scene.matrices.len(),
                    scene.paints.len(),
                    scene.tilings.len(),
                    scene.runs.len(),
                    scene.glyphs.len(),
                );
            }
            Err(e) => println!(
                "{name} p={} abrir={:.6}s pagina={:.6}s build_scene={:.6}s ERROR {e}",
                target.page, open_s, page_s, scene_s
            ),
        }
    }
}
