//! Banco de `nest`: el mosaico anidado de `babel` como pintura de un relleno.
use std::sync::atomic::Ordering::Relaxed;
use teseo::content::build_scene;
use teseo::document::Document;
use teseo::pages::PageTree;
use teseo::render::fast::nest::eval::{Block, Instance, DEPTHSUM, FILL, LEAF};
use teseo::render::fast::nest::model::Model;
use teseo::scene::{Op, Paint};
use teseo::view::View;
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let doc = Document::open(std::path::Path::new(&a[1])).unwrap();
    let tree = PageTree::open(&doc).unwrap();
    let page = tree.page(&doc, a[2].parse().unwrap()).unwrap();
    let scene = build_scene(&doc, &page).unwrap();
    let view = View::new(&page, 1000);
    let model = Model::build(&scene);
    for op in &scene.nodes[scene.root.index()].ops {
        if let Op::Fill { paint, to_node, .. } = op {
            if let Paint::Tiling(t) = &scene.paints[paint.index()] {
                let root = model.root(*t).unwrap();
                let tiling = &scene.tilings[t.index()];
                let m = tiling.to_node.then(view.page_to_pixel);
                let inst = Instance::new(&model, root, &m).unwrap();
                let mut out = vec![0u8; 1000 * 1000 * 3];
                let reps: usize = std::env::var("REPS").ok().and_then(|v| v.parse().ok()).unwrap_or(1);
                let mut best = f64::MAX;
                for _ in 0..reps {
                let t = std::time::Instant::now();
                let mut block = Block { out: &mut out, stride: 1000, x_base: 0, y_base: 0 };
                for by in (0..1000).step_by(16) { for bx in (0..1000).step_by(16) {
                    inst.render_block(&mut block, bx, by, (bx+16).min(1000), (by+16).min(1000));
                }}
                best = best.min(t.elapsed().as_secs_f64() * 1000.0);
                }
                println!("render 1 hilo min {best:.2} ms");
                println!("leaf {} fill {} depthsum {}", LEAF.load(Relaxed), FILL.load(Relaxed), DEPTHSUM.load(Relaxed));
            }
        }
    }
}
