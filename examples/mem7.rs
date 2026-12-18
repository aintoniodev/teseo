#![allow(unsafe_code)]
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Instant;
use teseo::document::Document;
use teseo::pages::PageTree;
use teseo::view::View;

static LIVE: AtomicU64 = AtomicU64::new(0);
static PEAK: AtomicU64 = AtomicU64::new(0);
static TOTAL: AtomicU64 = AtomicU64::new(0);
static BIG: AtomicUsize = AtomicUsize::new(0);

struct Count;
unsafe impl GlobalAlloc for Count {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(l) };
        if !p.is_null() {
            TOTAL.fetch_add(l.size() as u64, Ordering::Relaxed);
            let live = LIVE.fetch_add(l.size() as u64, Ordering::Relaxed) + l.size() as u64;
            let old = PEAK.fetch_max(live, Ordering::Relaxed);
        }
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        LIVE.fetch_sub(l.size() as u64, Ordering::Relaxed);
        unsafe { System.dealloc(p, l) }
    }
}

#[global_allocator]
static A: Count = Count;

fn main() {
    let pdf = "/Users/antonio/Documents/teseo/.arena/out/singularidad_abismo.pdf";
    let doc = Document::open(std::path::Path::new(pdf)).unwrap();
    let tree = PageTree::open(&doc).unwrap();
    let page = tree.page(&doc, 1).unwrap();
    let view = View::new(&page, 1000);
    let t = Instant::now();
    let image = teseo::content::render_page_streaming(&doc, &page, &view).unwrap();
    eprintln!("tiempo={:?} imagen={} pico={:.1} MB total={:.1} MB", t.elapsed(), image.is_some(), PEAK.load(Ordering::Relaxed) as f64 / 1048576.0, TOTAL.load(Ordering::Relaxed) as f64 / 1048576.0);
    std::thread::sleep(std::time::Duration::from_millis(50));
    eprintln!("vivos={:.1} MB", LIVE.load(Ordering::Relaxed) as f64 / 1048576.0);
}
