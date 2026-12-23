//! Azulejos de página: dibujo en hilos aparte y caché acotada.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Condvar, Mutex};
use teseo::content::{build_scene_for, render_page_streaming};
use teseo::document::Document;
use teseo::pages::PageTree;
use teseo::render::{self, Mode, Options};
use teseo::view::{View, page_size_pt};
use teseo::{Matrix, PageInfo};

/// Lado de un azulejo en píxeles físicos.
pub const TILE: u32 = 2048;

/// Documento abierto con su árbol de páginas.
pub struct Doc {
    pub document: Document,
    pub tree: PageTree,
}

/// Un azulejo es un trozo de `TILE`×`TILE` píxeles de una página a una escala.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TileKey {
    pub page: u32,
    /// Píxeles por punto, como bits de `f32`.
    pub scale: u32,
    pub tx: u32,
    pub ty: u32,
}

impl TileKey {
    pub fn scale_value(&self) -> f64 {
        f32::from_bits(self.scale) as f64
    }
}

/// Píxeles ya convertidos a `0x00RRGGBB`.
pub struct Tile {
    /// Tamaño de la página entera en puntos.
    pub page_pt: (f64, f64),
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u32>,
}

pub enum Entry {
    Ready(Tile),
    Failed(String),
}

impl Entry {
    fn bytes(&self) -> usize {
        match self {
            Entry::Ready(t) => t.pixels.len() * 4,
            Entry::Failed(_) => 64,
        }
    }
}

/// Lado largo, en píxeles, de la vista previa que sale antes que el azulejo
/// nítido; es el tamaño de la arena, donde el motor es más rápido.
const PREVIEW_SIDE: f64 = 1000.0;

/// Clave del azulejo de vista previa de una página de `size_pt` puntos.
pub fn preview_key(page: u32, size_pt: (f64, f64)) -> TileKey {
    let scale = (PREVIEW_SIDE / size_pt.0.max(size_pt.1)) as f32;
    TileKey {
        page,
        scale: scale.to_bits(),
        tx: 0,
        ty: 0,
    }
}

/// Tamaño de la página en píxeles a la escala dada.
pub fn page_pixels(size_pt: (f64, f64), scale: f64) -> (u32, u32) {
    let px = |v: f64| (v * scale).round().clamp(1.0, 1e9) as u32;
    (px(size_pt.0), px(size_pt.1))
}

fn draw(doc: &Doc, page: &PageInfo, view: &View) -> Result<teseo::Image, String> {
    let fast = Options { mode: Mode::Fast };
    let streamed = render_page_streaming(&doc.document, page, view).map_err(|e| e.to_string())?;
    if let Some(image) = streamed {
        return Ok(image);
    }
    let scene = build_scene_for(&doc.document, page, view).map_err(|e| e.to_string())?;
    render::render(&scene, view, &fast).map_err(|e| e.to_string())
}

/// Dibuja el azulejo con el motor rápido.
pub fn render_tile(doc: &Doc, key: &TileKey) -> Result<Tile, String> {
    let scale = key.scale_value();
    let page = doc
        .tree
        .page(&doc.document, key.page)
        .map_err(|e| e.to_string())?;
    let (wpx, hpx) = page_pixels(page_size_pt(&page), scale);
    let (x0, y0) = (key.tx * TILE, key.ty * TILE);
    if x0 >= wpx || y0 >= hpx {
        return Err("azulejo fuera de la página".into());
    }
    let base = View::new(&page, 1000);
    let m = base.page_to_pixel;
    let per_unit = m.a.hypot(m.b);
    if per_unit <= 0.0 {
        return Err("página sin tamaño".into());
    }
    let mut factor = scale * page.user_unit / per_unit;
    // El tamaño de la arena debe dar exactamente su matriz: el motor la reconoce.
    if (factor - 1.0).abs() < 1e-6 {
        factor = 1.0;
    }
    let matrix = m
        .then(Matrix::scale(factor, factor))
        .then(Matrix::translate(-(x0 as f64), -(y0 as f64)));
    let view = View {
        width: (wpx - x0).min(TILE),
        height: (hpx - y0).min(TILE),
        page_to_pixel: matrix,
    };
    let image = draw(doc, &page, &view)?;
    let pixels = image
        .rgb
        .as_chunks::<3>()
        .0
        .iter()
        .map(|&[r, g, b]| (r as u32) << 16 | (g as u32) << 8 | b as u32)
        .collect();
    Ok(Tile {
        page_pt: page_size_pt(&page),
        width: image.width,
        height: image.height,
        pixels,
    })
}

#[derive(Default)]
struct Queue {
    wanted: Vec<TileKey>,
    in_flight: HashSet<TileKey>,
    inbox: HashMap<TileKey, Entry>,
    shutdown: bool,
}

struct Shared {
    queue: Mutex<Queue>,
    wake: Condvar,
}

/// Hilos que dibujan los azulejos pedidos, el más importante primero.
pub struct Workers {
    shared: Arc<Shared>,
}

impl Workers {
    /// `notify` se llama desde un hilo de dibujo cada vez que llega un azulejo.
    pub fn start(doc: Arc<Doc>, threads: usize, notify: Arc<dyn Fn() + Send + Sync>) -> Self {
        let shared = Arc::new(Shared {
            queue: Mutex::new(Queue::default()),
            wake: Condvar::new(),
        });
        for _ in 0..threads {
            let (shared, doc, notify) = (shared.clone(), doc.clone(), notify.clone());
            std::thread::spawn(move || worker_loop(&shared, &doc, &*notify));
        }
        Self { shared }
    }

    /// Sustituye la lista de pedidos por `keys` (ordenados por importancia).
    pub fn set_wanted(&self, keys: Vec<TileKey>) {
        let mut q = self.shared.queue.lock().unwrap();
        q.wanted = keys
            .into_iter()
            .filter(|k| !q.in_flight.contains(k) && !q.inbox.contains_key(k))
            .collect();
        q.wanted.reverse();
        drop(q);
        self.shared.wake.notify_all();
    }

    /// Recoge lo que han terminado los hilos.
    pub fn take_ready(&self) -> Vec<(TileKey, Entry)> {
        let mut q = self.shared.queue.lock().unwrap();
        q.inbox.drain().collect()
    }
}

impl Drop for Workers {
    fn drop(&mut self) {
        self.shared.queue.lock().unwrap().shutdown = true;
        self.shared.wake.notify_all();
    }
}

fn worker_loop(shared: &Shared, doc: &Doc, notify: &(dyn Fn() + Send + Sync)) {
    loop {
        let key = {
            let mut q = shared.queue.lock().unwrap();
            loop {
                if q.shutdown {
                    return;
                }
                if let Some(key) = q.wanted.pop() {
                    q.in_flight.insert(key);
                    break key;
                }
                q = shared.wake.wait(q).unwrap();
            }
        };
        let result =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| render_tile(doc, &key)));
        let entry = match result {
            Ok(Ok(tile)) => Entry::Ready(tile),
            Ok(Err(message)) => Entry::Failed(message),
            Err(_) => Entry::Failed("el dibujo de la página ha fallado".into()),
        };
        {
            let mut q = shared.queue.lock().unwrap();
            q.in_flight.remove(&key);
            q.inbox.insert(key, entry);
        }
        notify();
    }
}

struct Slot {
    entry: Entry,
    last_used: u64,
}

/// Caché de azulejos acotada por bytes; expulsa el menos usado.
pub struct TileCache {
    map: HashMap<TileKey, Slot>,
    bytes: usize,
    limit: usize,
    clock: u64,
}

impl TileCache {
    pub fn new(limit: usize) -> Self {
        Self {
            map: HashMap::new(),
            bytes: 0,
            limit,
            clock: 0,
        }
    }

    /// Marca el comienzo de un fotograma: lo usado en él no se expulsa.
    pub fn begin_frame(&mut self) {
        self.clock += 1;
    }

    pub fn contains(&self, key: &TileKey) -> bool {
        self.map.contains_key(key)
    }

    pub fn get(&mut self, key: &TileKey) -> Option<&Entry> {
        let clock = self.clock;
        self.map.get_mut(key).map(|slot| {
            slot.last_used = clock;
            &slot.entry
        })
    }

    /// Escala distinta de `scale` más cercana (en proporción) con azulejos de `page`.
    pub fn nearest_other_scale(&self, page: u32, scale: u32) -> Option<u32> {
        let target = f32::from_bits(scale).ln();
        self.map
            .keys()
            .filter(|k| k.page == page && k.scale != scale)
            .map(|k| k.scale)
            .min_by(|a, b| {
                let da = (f32::from_bits(*a).ln() - target).abs();
                let db = (f32::from_bits(*b).ln() - target).abs();
                da.total_cmp(&db)
            })
    }

    /// Indica si hay algún azulejo de `page`, a cualquier escala.
    pub fn has_page(&self, page: u32) -> bool {
        self.map.keys().any(|k| k.page == page)
    }

    pub fn keys_of(&self, page: u32, scale: u32) -> impl Iterator<Item = &TileKey> {
        self.map
            .keys()
            .filter(move |k| k.page == page && k.scale == scale)
    }

    pub fn insert(&mut self, key: TileKey, entry: Entry) {
        self.bytes += entry.bytes();
        let slot = Slot {
            entry,
            last_used: self.clock,
        };
        if let Some(old) = self.map.insert(key, slot) {
            self.bytes -= old.entry.bytes();
        }
        self.evict();
    }

    fn evict(&mut self) {
        while self.bytes > self.limit {
            let oldest = self
                .map
                .iter()
                .filter(|(_, s)| s.last_used < self.clock)
                .min_by_key(|(_, s)| s.last_used)
                .map(|(k, _)| *k);
            let Some(key) = oldest else { return };
            if let Some(slot) = self.map.remove(&key) {
                self.bytes -= slot.entry.bytes();
            }
        }
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }
}
