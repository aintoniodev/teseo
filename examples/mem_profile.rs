#![allow(unsafe_code)]

//! Perfil de memoria de una página: asignador global que cuenta bytes vivos,
//! guarda el pico y registra las asignaciones grandes con su pila.
//!
//! Uso: `mem_profile PDF LADO ETAPA [REGISTROS]`, con etapa `abrir`,
//! `construir`, `dibujar` o `todo`.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::{Cell, UnsafeCell};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use teseo::content::build_scene;
use teseo::document::Document;
use teseo::image;
use teseo::pages::PageTree;
use teseo::render::{self, Mode, Options};
use teseo::view::View;

const PHASES: usize = 6;
const PHASE_NAMES: [&str; PHASES] = [
    "abrir",
    "construir",
    "preparar",
    "dibujar",
    "escribir",
    "total",
];
const LARGE: usize = 1 << 20;
const BYPASS: usize = 4096;

static LIVE: AtomicU64 = AtomicU64::new(0);
static PEAK: AtomicU64 = AtomicU64::new(0);
static PHASE: AtomicUsize = AtomicUsize::new(0);
static PHASE_PEAK: [AtomicU64; PHASES] = [
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
];
static LARGE_LEFT: AtomicUsize = AtomicUsize::new(4000);
static TOTAL_ALLOC: AtomicU64 = AtomicU64::new(0);

struct Record {
    phase: usize,
    size: usize,
    peak_after: u64,
    site: String,
}

fn records() -> &'static Mutex<Vec<Record>> {
    static RECORDS: OnceLock<Mutex<Vec<Record>>> = OnceLock::new();
    RECORDS.get_or_init(|| Mutex::new(Vec::new()))
}

struct BypassList {
    entries: [(usize, usize); BYPASS],
    len: usize,
}

thread_local! {
    static REENTRY: Cell<bool> = const { Cell::new(false) };
    static BYPASSED: UnsafeCell<BypassList> = const {
        UnsafeCell::new(BypassList {
            entries: [(0, 0); BYPASS],
            len: 0,
        })
    };
}

fn bypass_add(ptr: *mut u8, size: usize) {
    if ptr.is_null() {
        return;
    }
    let _ = BYPASSED.try_with(|list| {
        let list = list.get();
        unsafe {
            if (*list).len < BYPASS {
                (*list).entries[(*list).len] = (ptr as usize, size);
                (*list).len += 1;
            }
        }
    });
}

fn bypass_take(ptr: *mut u8) -> Option<usize> {
    BYPASSED
        .try_with(|list| {
            let list = list.get();
            unsafe {
                let all = &mut *list;
                for i in 0..all.len {
                    if all.entries[i].0 == ptr as usize {
                        let size = all.entries[i].1;
                        all.len -= 1;
                        all.entries[i] = all.entries[all.len];
                        return Some(size);
                    }
                }
                None
            }
        })
        .ok()
        .flatten()
}

fn site() -> String {
    let text = std::backtrace::Backtrace::force_capture().to_string();
    let mut chosen = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        let Some(rest) = line.strip_prefix(|c: char| c.is_ascii_digit()) else {
            continue;
        };
        let Some((_, frame)) = rest.split_once(':') else {
            continue;
        };
        let frame = frame.trim();
        if (frame.contains("teseo::") || frame.contains("mem_profile::"))
            && !frame.contains("GlobalAlloc")
        {
            chosen.push(frame.to_string());
        }
        if chosen.len() >= 5 {
            break;
        }
    }
    chosen.join(" <- ")
}

fn account_add(size: usize) {
    TOTAL_ALLOC.fetch_add(size as u64, Ordering::Relaxed);
    let phase = PHASE.load(Ordering::Relaxed);
    let live = LIVE.fetch_add(size as u64, Ordering::Relaxed) + size as u64;
    let old = PEAK.fetch_max(live, Ordering::Relaxed);
    if live > old {
        PHASE_PEAK[phase].fetch_max(live, Ordering::Relaxed);
    }
    PHASE_PEAK[PHASES - 1].fetch_max(live, Ordering::Relaxed);
    if size >= LARGE {
        let left = LARGE_LEFT.load(Ordering::Relaxed);
        if left > 0 && LARGE_LEFT.fetch_sub(1, Ordering::Relaxed) > 0 {
            let site = site();
            let rec = Record {
                phase,
                size,
                peak_after: live,
                site,
            };
            records()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(rec);
        }
    }
}

struct Counting;

#[allow(unsafe_code)]
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if REENTRY.with(|r| r.get()) {
            let ptr = unsafe { System.alloc(layout) };
            bypass_add(ptr, layout.size());
            return ptr;
        }
        REENTRY.with(|r| r.set(true));
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            account_add(layout.size());
        }
        REENTRY.with(|r| r.set(false));
        ptr
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if REENTRY.with(|r| r.get()) {
            let ptr = unsafe { System.alloc_zeroed(layout) };
            bypass_add(ptr, layout.size());
            return ptr;
        }
        REENTRY.with(|r| r.set(true));
        let ptr = unsafe { System.alloc_zeroed(layout) };
        if !ptr.is_null() {
            account_add(layout.size());
        }
        REENTRY.with(|r| r.set(false));
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if bypass_take(ptr).is_some() {
            unsafe { System.dealloc(ptr, layout) };
            return;
        }
        LIVE.fetch_sub(layout.size() as u64, Ordering::Relaxed);
        unsafe { System.dealloc(ptr, layout) };
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if REENTRY.with(|r| r.get()) {
            let old = bypass_take(ptr);
            let new_ptr = unsafe { System.realloc(ptr, layout, new_size) };
            if old.is_some() {
                bypass_add(new_ptr, new_size);
            }
            return new_ptr;
        }
        REENTRY.with(|r| r.set(true));
        let new_ptr = unsafe { System.realloc(ptr, layout, new_size) };
        if !new_ptr.is_null() {
            if new_size >= layout.size() {
                account_add(new_size - layout.size());
            } else {
                LIVE.fetch_sub((layout.size() - new_size) as u64, Ordering::Relaxed);
            }
        }
        REENTRY.with(|r| r.set(false));
        new_ptr
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

fn set_phase(phase: usize) {
    PHASE.store(phase, Ordering::Relaxed);
    let live = LIVE.load(Ordering::Relaxed);
    PHASE_PEAK[phase].fetch_max(live, Ordering::Relaxed);
}

fn mb(bytes: u64) -> String {
    format!("{:.1}", bytes as f64 / (1024.0 * 1024.0))
}

fn main() {
    let pdf = "/Users/antonio/Documents/teseo/.arena/out/singularidad_abismo.pdf";
    let doc = Document::open(std::path::Path::new(pdf)).unwrap();
    let tree = PageTree::open(&doc).unwrap();
    let page = tree.page(&doc, 1).unwrap();
    let view = View::new(&page, 10);
    set_phase(1);
    let t = Instant::now();
    let image = teseo::content::render_page_streaming(&doc, &page, &view).unwrap();
    eprintln!("tiempo={:?} imagen={} pico={:.1} MB total={:.1} MB", t.elapsed(), image.is_some(), PEAK.load(Ordering::Relaxed) as f64 / 1048576.0, TOTAL_ALLOC.load(Ordering::Relaxed) as f64 / 1048576.0);
    let mut recs = records().lock().unwrap_or_else(|e| e.into_inner());
    recs.sort_by_key(|r| std::cmp::Reverse(r.size));
    for r in recs.iter().take(30) {
        println!("{:>7.1} MB pico_tras={:>7.1} MB {}", r.size as f64 / 1048576.0, r.peak_after as f64 / 1048576.0, r.site);
    }
}
