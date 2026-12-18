use std::time::Instant;
use teseo::content::build_scene;
use teseo::document::Document;
use teseo::image;
use teseo::pages::PageTree;
use teseo::render::{self, Mode, Options};
use teseo::view::View;

fn main() {
    let stage = std::env::args().nth(1).unwrap_or_else(|| "full".into());
    let pdf = "/Users/antonio/Documents/teseo/.arena/out/singularidad_abismo.pdf";
    let t = Instant::now();
    let doc = Document::open(std::path::Path::new(pdf)).unwrap();
    let tree = PageTree::open(&doc).unwrap();
    let page = tree.page(&doc, 1).unwrap();
    let view = View::new(&page, 1000);
    let open = t.elapsed();
    let t = Instant::now();
    let scene = build_scene(&doc, &page).unwrap();
    let build = t.elapsed();
    if std::env::var("COUNTS").is_ok() {
        let ops=&scene.nodes[0].ops;
        let mut f=0usize; let mut s=0usize; let mut g=0usize;
        for op in ops { match op { teseo::scene::Op::Fill{..}=>f+=1, teseo::scene::Op::Stroke{..}=>s+=1, teseo::scene::Op::Glyphs{..}=>g+=1, _=>{} } }
        eprintln!("ops={} fill={} stroke={} glyphs={} paths={} runs={} glyphs_n={} states={} strokes={} paints={} matrices={}", ops.len(), f, s, g, scene.paths.len(), scene.runs.len(), scene.glyphs.len(), scene.states.len(), scene.strokes.len(), scene.paints.len(), scene.matrices.len());
        if std::env::var("COUNTS").as_deref()==Ok("only") { return; }
    }
    let t = Instant::now();
    let (image, times) = render::fast::render_timed(&scene, &view, &Options { mode: Mode::Fast }).unwrap();
    let draw = t.elapsed();
    let t = Instant::now();
    if stage == "full" || stage == "write" {
        image::write_ppm("/tmp/teseo_zz/ab7/ph_tmp.ppm", &image).unwrap();
    }
    let write = t.elapsed();
    eprintln!("open={open:?} build={build:?} prepare={:?} draw={:?} render={draw:?} write={write:?}", times.prepare, times.draw);
}
