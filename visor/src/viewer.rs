//! Estado del visor: desplazamiento, zoom, caché y composición de cada
//! fotograma. No depende de la ventana, así que el modo de prueba lo maneja
//! con eventos simulados.

use crate::hud::Canvas;
use crate::layout::Layout;
use crate::search::Search;
use crate::tiles::{Doc, Entry, TILE, Tile, TileCache, TileKey, Workers, page_pixels, preview_key};
use std::sync::Arc;

/// Margen lateral al ajustar al ancho, en píxeles lógicos.
const MARGIN: f64 = 16.0;
const BACKGROUND: u32 = 0x00_58_58_5e;
const PAPER: u32 = 0x00_ff_ff_ff;
const CACHE_BYTES: usize = 768 << 20;
const MIN_ZOOM: f64 = 0.2;
const MAX_ZOOM: f64 = 64.0;

/// Texto de lo que el usuario ve en lugar de un documento.
#[derive(Debug, Clone, PartialEq)]
pub enum Status {
    Empty,
    Loading,
    Failed(String),
    Ready,
}

/// Resultado de componer un fotograma.
#[derive(Debug, Clone, Copy, Default)]
pub struct Frame {
    /// Azulejos visibles a la escala actual que aún no han llegado.
    pub missing: usize,
    /// Azulejos dibujados (a cualquier escala), nítidos o estirados.
    pub drawn: usize,
}

/// Azulejo colocado en la pantalla.
struct Placed {
    key: TileKey,
    x: i64,
    y: i64,
    visible: bool,
}

/// Página colocada en la pantalla, con sus azulejos.
struct Spot {
    page: u32,
    x: i64,
    y: i64,
    size: (u32, u32),
    tiles: Vec<Placed>,
}

pub struct Viewer {
    doc: Option<Arc<Doc>>,
    workers: Option<Workers>,
    notify: Arc<dyn Fn() + Send + Sync>,
    layout: Layout,
    cache: TileCache,
    status: Status,
    /// Píxeles físicos por píxel lógico.
    sf: f64,
    /// Píxeles lógicos por punto.
    zoom: f64,
    fitting: bool,
    /// Coordenadas del documento (puntos) de la esquina superior izquierda.
    ox: f64,
    oy: f64,
    win: (u32, u32),
    cursor: (f64, f64),
    goto: Option<String>,
    search: Search,
}

impl Viewer {
    pub fn new(notify: Arc<dyn Fn() + Send + Sync>, win: (u32, u32), sf: f64) -> Self {
        Self {
            doc: None,
            workers: None,
            search: Search::new(notify.clone()),
            notify,
            layout: Layout::uniform(0, (1.0, 1.0)),
            cache: TileCache::new(CACHE_BYTES),
            status: Status::Empty,
            sf,
            zoom: 1.0,
            fitting: true,
            ox: 0.0,
            oy: 0.0,
            win,
            cursor: (win.0 as f64 / 2.0, win.1 as f64 / 2.0),
            goto: None,
        }
    }

    pub fn set_status(&mut self, status: Status) {
        self.status = status;
    }

    /// Empieza a mostrar un documento nuevo, con el tamaño de su primera página.
    pub fn open(&mut self, doc: Arc<Doc>, first_size: (f64, f64), preview: Option<Tile>) {
        self.workers = None;
        self.cache = TileCache::new(CACHE_BYTES);
        self.layout = Layout::uniform(doc.tree.len(), first_size);
        if let Some(tile) = preview {
            let key = preview_key(1, first_size);
            self.cache.insert(key, Entry::Ready(tile));
        }
        self.workers = Some(Workers::start(
            doc.clone(),
            worker_threads(),
            self.notify.clone(),
        ));
        self.search.set_doc(Some(doc.clone()));
        self.doc = Some(doc);
        self.status = Status::Ready;
        self.fitting = true;
        self.oy = 0.0;
        self.refit();
    }

    /// Cambia la colocación conservando la página que estaba arriba.
    pub fn set_layout(&mut self, layout: Layout) {
        let page = self.layout.page_at(self.oy + 0.5);
        let inside = if page > 0 {
            self.oy - self.layout.top(page)
        } else {
            0.0
        };
        self.layout = layout;
        if page <= self.layout.count() && page > 0 {
            self.oy = self.layout.top(page) + inside;
        }
        self.refit();
    }

    pub fn resize(&mut self, win: (u32, u32), sf: f64) {
        self.win = win;
        self.sf = sf;
        self.refit();
    }

    fn scale(&self) -> f64 {
        self.zoom * self.sf
    }

    fn fit_zoom(&self) -> f64 {
        let width = self.layout.width();
        if self.layout.count() == 0 || width <= 0.0 {
            return 1.0;
        }
        ((self.win.0 as f64 / self.sf - 2.0 * MARGIN) / width).max(0.01)
    }

    fn refit(&mut self) {
        if self.fitting {
            self.zoom = self.fit_zoom();
            self.ox = -(self.win.0 as f64 / self.scale()) / 2.0;
        }
        self.clamp();
    }

    fn clamp(&mut self) {
        let s = self.scale();
        let (vw, vh) = (self.win.0 as f64 / s, self.win.1 as f64 / s);
        let max_y = (self.layout.height() - vh).max(0.0);
        self.oy = self.oy.clamp(0.0, max_y);
        let half = self.layout.width() / 2.0;
        let margin = MARGIN / self.zoom;
        if 2.0 * (half + margin) <= vw {
            self.ox = -vw / 2.0;
        } else {
            self.ox = self.ox.clamp(-half - margin, half + margin - vw);
        }
    }

    /// Desplaza en píxeles físicos (positivo: el contenido se mueve hacia abajo).
    pub fn scroll(&mut self, dx: f64, dy: f64) {
        let s = self.scale();
        self.ox -= dx / s;
        self.oy -= dy / s;
        self.clamp();
    }

    /// Desplaza en pantallas (`1.0` = una pantalla hacia abajo).
    pub fn scroll_screens(&mut self, screens: f64) {
        self.oy += screens * 0.9 * self.win.1 as f64 / self.scale();
        self.clamp();
    }

    pub fn scroll_to_start(&mut self) {
        self.oy = 0.0;
        self.clamp();
    }

    pub fn scroll_to_end(&mut self) {
        self.oy = self.layout.height();
        self.clamp();
    }

    pub fn set_cursor(&mut self, x: f64, y: f64) {
        self.cursor = (x, y);
    }

    /// Multiplica el zoom por `factor` manteniendo fijo el punto bajo el cursor.
    pub fn zoom_by(&mut self, factor: f64) {
        let fit = self.fit_zoom();
        let target = (self.zoom * factor).clamp(fit * MIN_ZOOM, fit * MAX_ZOOM);
        let (cx, cy) = self.cursor;
        let s0 = self.scale();
        let (px, py) = (self.ox + cx / s0, self.oy + cy / s0);
        self.zoom = target;
        self.fitting = false;
        let s1 = self.scale();
        self.ox = px - cx / s1;
        self.oy = py - cy / s1;
        self.clamp();
    }

    /// Vuelve a ajustar la página al ancho de la ventana.
    pub fn zoom_fit(&mut self) {
        let page = self.current_page();
        self.fitting = true;
        self.refit();
        self.goto_page(page);
    }

    /// Zoom como múltiplo del ajuste al ancho.
    pub fn zoom_multiple(&self) -> f64 {
        self.zoom / self.fit_zoom()
    }

    pub fn current_page(&self) -> u32 {
        self.layout.page_at(self.oy + 1.0)
    }

    pub fn goto_page(&mut self, page: u32) {
        if self.layout.count() == 0 {
            return;
        }
        let page = page.clamp(1, self.layout.count());
        self.oy = self.layout.top(page);
        self.clamp();
    }

    pub fn goto_active(&self) -> bool {
        self.goto.is_some()
    }

    pub fn goto_start(&mut self) {
        self.goto = Some(String::new());
    }

    pub fn goto_push(&mut self, digit: char) {
        let text = self.goto.get_or_insert_with(String::new);
        if text.len() < 9 {
            text.push(digit);
        }
    }

    pub fn goto_pop(&mut self) {
        if let Some(text) = &mut self.goto {
            text.pop();
        }
    }

    pub fn goto_cancel(&mut self) {
        self.goto = None;
    }

    pub fn goto_commit(&mut self) {
        let typed = self.goto.take().and_then(|t| t.parse::<u32>().ok());
        if let Some(page) = typed {
            self.goto_page(page);
        }
    }

    pub fn search_open(&mut self) {
        self.goto = None;
        let page = self.current_page();
        self.search.open(page);
    }

    pub fn search_close(&mut self) {
        self.search.close();
    }

    pub fn search_is_open(&self) -> bool {
        self.search.is_open()
    }

    pub fn search_push(&mut self, text: &str) {
        let page = self.current_page();
        self.search.push_str(text, page);
    }

    pub fn search_pop(&mut self) {
        let page = self.current_page();
        self.search.pop(page);
    }

    pub fn search_step(&mut self, forward: bool) {
        self.search.step(forward);
        self.follow_search();
    }

    pub fn search_state(&self) -> &Search {
        &self.search
    }

    /// Lleva la vista a la coincidencia actual si acaba de cambiar.
    fn follow_search(&mut self) {
        if let Some((page, rect)) = self.search.take_jump() {
            self.reveal(page, &rect);
        }
    }

    /// Centra en la ventana la caja `rect` (puntos de la página `page`).
    fn reveal(&mut self, page: u32, rect: &teseo::geom::Rect) {
        if page == 0 || page > self.layout.count() {
            return;
        }
        let s = self.scale();
        let (vw, vh) = (self.win.0 as f64 / s, self.win.1 as f64 / s);
        let cx = -self.layout.size(page).0 / 2.0 + (rect.x0() + rect.x1()) / 2.0;
        let cy = self.layout.top(page) + (rect.y0() + rect.y1()) / 2.0;
        self.ox = cx - vw / 2.0;
        self.oy = cy - vh / 2.0;
        self.clamp();
    }

    /// Dibuja el fotograma y cuenta lo que falta y lo dibujado.
    pub fn compose(&mut self, pixels: &mut [u32]) -> Frame {
        self.drain();
        self.search.poll();
        self.follow_search();
        self.cache.begin_frame();
        let (w, h) = (self.win.0 as usize, self.win.1 as usize);
        let mut canvas = Canvas {
            pixels,
            width: w,
            height: h,
        };
        canvas.fill(0, 0, w as i64, h as i64, BACKGROUND);
        let spots = self.place(h as i64 / 2);
        let mut frame = Frame::default();
        for spot in &spots {
            let (missing, drawn) = self.draw_spot(&mut canvas, spot);
            frame.missing += missing;
            frame.drawn += drawn;
        }
        let scale = self.scale() as f32 as f64;
        for spot in &spots {
            self.search
                .draw_highlights(&mut canvas, spot.page, spot.x, spot.y, scale);
        }
        self.request(&spots);
        self.draw_hud(&mut canvas);
        if self.search.is_open() {
            let font = self.sf.round().max(1.0) as i64 * 2;
            self.search.draw_bar(&mut canvas, font);
        }
        frame
    }

    fn drain(&mut self) {
        let Some(workers) = &self.workers else { return };
        let mut learned = false;
        for (key, entry) in workers.take_ready() {
            if let Entry::Failed(message) = &entry {
                eprintln!("página {}: {message}", key.page);
            }
            if let Entry::Ready(tile) = &entry {
                learned |= self.learn(key.page, tile.page_pt);
            }
            self.cache.insert(key, entry);
        }
        if learned {
            self.clamp();
        }
    }

    /// Anota el tamaño real de una página sin mover lo que se está viendo.
    fn learn(&mut self, page: u32, size: (f64, f64)) -> bool {
        let anchor = self.layout.page_at(self.oy + 0.5);
        if anchor == 0 {
            return false;
        }
        let inside = self.oy - self.layout.top(anchor);
        if !self.layout.learn(page, size) {
            return false;
        }
        self.oy = self.layout.top(anchor) + inside;
        true
    }

    /// Páginas y azulejos que tocan la pantalla ensanchada `margin` píxeles
    /// por arriba y por abajo (esa franja es lo que se pide por adelantado).
    fn place(&self, margin: i64) -> Vec<Spot> {
        if self.doc.is_none() || self.layout.count() == 0 {
            return Vec::new();
        }
        let s = self.scale() as f32 as f64;
        let m = margin as f64 / s;
        let y1 = self.oy + self.win.1 as f64 / s;
        let scale_bits = (s as f32).to_bits();
        self.layout
            .visible(self.oy - m, y1 + m)
            .map(|page| self.place_page(page, s, scale_bits, margin))
            .collect()
    }

    fn place_page(&self, page: u32, s: f64, scale_bits: u32, margin: i64) -> Spot {
        let size_pt = self.layout.size(page);
        let size = page_pixels(size_pt, s);
        let x = ((-size_pt.0 / 2.0 - self.ox) * s).round() as i64;
        let y = ((self.layout.top(page) - self.oy) * s).round() as i64;
        let (w, h) = (self.win.0 as i64, self.win.1 as i64);
        let t = TILE as i64;
        let range = |origin: i64, len: u32, lo: i64, hi: i64| {
            let n = (len as i64 + t - 1) / t;
            let first = (lo - origin).div_euclid(t).max(0);
            let last = (hi - origin).div_euclid(t).min(n - 1);
            first..=last
        };
        let mut tiles = Vec::new();
        for ty in range(y, size.1, -margin, h + margin) {
            for tx in range(x, size.0, 0, w) {
                let (px, py) = (x + tx * t, y + ty * t);
                let visible = py < h && py + t > 0;
                let key = TileKey {
                    page,
                    scale: scale_bits,
                    tx: tx as u32,
                    ty: ty as u32,
                };
                tiles.push(Placed {
                    key,
                    x: px,
                    y: py,
                    visible,
                });
            }
        }
        Spot {
            page,
            x,
            y,
            size,
            tiles,
        }
    }

    fn draw_spot(&mut self, canvas: &mut Canvas, spot: &Spot) -> (usize, usize) {
        let (px, py) = (spot.x, spot.y);
        canvas.fill(px, py, spot.size.0 as i64, spot.size.1 as i64, PAPER);
        let missing = spot
            .tiles
            .iter()
            .filter(|t| t.visible && !self.cache.contains(&t.key))
            .count();
        let mut drawn = 0;
        if missing > 0 {
            drawn += self.draw_fallback(canvas, spot);
        }
        for placed in spot.tiles.iter().filter(|t| t.visible) {
            match self.cache.get(&placed.key) {
                Some(Entry::Ready(tile)) => {
                    blit(canvas, tile, placed.x, placed.y);
                    drawn += 1;
                }
                Some(Entry::Failed(_)) => self.draw_failed(canvas, spot, placed),
                None => {}
            }
        }
        (missing, drawn)
    }

    /// Mientras llega el azulejo bueno, estira el que haya de otra escala.
    fn draw_fallback(&mut self, canvas: &mut Canvas, spot: &Spot) -> usize {
        let current = (self.scale() as f32).to_bits();
        let Some(other) = self.cache.nearest_other_scale(spot.page, current) else {
            return 0;
        };
        let mut drawn = 0;
        let ratio = self.scale() as f32 as f64 / f32::from_bits(other) as f64;
        let keys: Vec<TileKey> = self.cache.keys_of(spot.page, other).copied().collect();
        for key in keys {
            if let Some(Entry::Ready(tile)) = self.cache.get(&key) {
                let t = TILE as f64 * ratio;
                let dx = spot.x as f64 + key.tx as f64 * t;
                let dy = spot.y as f64 + key.ty as f64 * t;
                blit_scaled(canvas, tile, dx, dy, ratio);
                drawn += 1;
            }
        }
        drawn
    }

    fn draw_failed(&self, canvas: &mut Canvas, spot: &Spot, placed: &Placed) {
        let t = TILE as i64;
        let w = (spot.size.0 as i64 - placed.key.tx as i64 * t).min(t);
        let h = (spot.size.1 as i64 - placed.key.ty as i64 * t).min(t);
        canvas.fill(placed.x, placed.y, w, h, 0x00_ff_e4_e4);
        let (x0, y0) = (placed.x.max(0), placed.y.max(0));
        let x1 = (placed.x + w).min(canvas.width as i64);
        let y1 = (placed.y + h).min(canvas.height as i64);
        let scale = self.sf.round().max(1.0) as i64 * 2;
        let text = format!("ERROR EN LA PAGINA {}", spot.page);
        canvas.badge((x0 + x1) / 2, (y0 + y1) / 2, &text, scale);
    }

    /// Pide los azulejos que faltan, los más cercanos al centro primero.
    fn request(&self, wide: &[Spot]) {
        let Some(workers) = &self.workers else { return };
        let (cx, cy) = (self.win.0 as i64 / 2, self.win.1 as i64 / 2);
        let t = TILE as i64;
        let mut wanted: Vec<(i64, TileKey)> = wide
            .iter()
            .flat_map(|spot| spot.tiles.iter())
            .filter(|p| !self.cache.contains(&p.key))
            .map(|p| {
                let dist = (p.x + t / 2 - cx).abs() + (p.y + t / 2 - cy).abs();
                (dist, p.key)
            })
            .collect();
        wanted.sort_by_key(|(dist, _)| *dist);
        let mut keys = self.previews(wide);
        keys.extend(wanted.into_iter().map(|(_, k)| k));
        workers.set_wanted(keys);
    }

    /// Vista previa barata de las páginas visibles de las que no hay nada
    /// en la caché: sale antes que el azulejo nítido y se estira mientras tanto.
    fn previews(&self, spots: &[Spot]) -> Vec<TileKey> {
        let scale = self.scale() as f32 as f64;
        spots
            .iter()
            .filter(|spot| spot.tiles.iter().any(|t| t.visible))
            .filter_map(|spot| {
                let key = preview_key(spot.page, self.layout.size(spot.page));
                let useful = scale > f32::from_bits(key.scale) as f64 * 1.5
                    && !self.cache.has_page(spot.page);
                useful.then_some(key)
            })
            .collect()
    }

    fn draw_hud(&self, canvas: &mut Canvas) {
        let scale = self.sf.round().max(1.0) as i64 * 2;
        let (cx, cy) = (canvas.width as i64 / 2, canvas.height as i64 - 14 * scale);
        let text = match (&self.goto, &self.status) {
            (Some(typed), _) => format!("IR A: {typed}_"),
            (_, Status::Empty) => open_hint(),
            (_, Status::Loading) => "ABRIENDO...".to_string(),
            (_, Status::Failed(_)) => "NO SE PUDO ABRIR EL ARCHIVO".to_string(),
            (_, Status::Ready) => {
                format!("{} / {}", self.current_page(), self.layout.count())
            }
        };
        let centered = matches!(self.status, Status::Empty | Status::Failed(_));
        let cy = if centered && self.goto.is_none() {
            canvas.height as i64 / 2
        } else {
            cy
        };
        canvas.badge(cx, cy, &text, scale);
    }

    /// Bytes que ocupa la caché de azulejos.
    pub fn cache_bytes(&self) -> usize {
        self.cache.bytes()
    }

    pub fn page_count(&self) -> u32 {
        self.layout.count()
    }

    pub fn document(&self) -> Option<Arc<Doc>> {
        self.doc.clone()
    }
}

fn open_hint() -> String {
    let key = if cfg!(target_os = "macos") {
        "CMD"
    } else {
        "CTRL"
    };
    format!("ARRASTRA UN PDF O PULSA {key}+O")
}

fn worker_threads() -> usize {
    if let Some(n) = std::env::var("TESEO_VISOR_THREADS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
    {
        return n.max(1);
    }
    let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
    (cores / 2).clamp(2, 4)
}

/// Copia el azulejo con su esquina en `(dx, dy)`, recortado al lienzo.
fn blit(canvas: &mut Canvas, tile: &Tile, dx: i64, dy: i64) {
    let (cw, ch) = (canvas.width as i64, canvas.height as i64);
    let x0 = dx.max(0);
    let x1 = (dx + tile.width as i64).min(cw);
    if x0 >= x1 {
        return;
    }
    for y in dy.max(0)..(dy + tile.height as i64).min(ch) {
        let src = ((y - dy) * tile.width as i64 + (x0 - dx)) as usize;
        let dst = (y * cw + x0) as usize;
        let len = (x1 - x0) as usize;
        canvas.pixels[dst..dst + len].copy_from_slice(&tile.pixels[src..src + len]);
    }
}

/// Como `blit`, pero estirando el azulejo `ratio` veces (vecino más cercano).
fn blit_scaled(canvas: &mut Canvas, tile: &Tile, dx: f64, dy: f64, ratio: f64) {
    let (cw, ch) = (canvas.width as i64, canvas.height as i64);
    let x0 = (dx.floor() as i64).max(0);
    let x1 = ((dx + tile.width as f64 * ratio).ceil() as i64).min(cw);
    let y0 = (dy.floor() as i64).max(0);
    let y1 = ((dy + tile.height as f64 * ratio).ceil() as i64).min(ch);
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let last_x = tile.width as usize - 1;
    let columns: Vec<usize> = (x0..x1)
        .map(|x| (((x as f64 + 0.5 - dx) / ratio).max(0.0) as usize).min(last_x))
        .collect();
    for y in y0..y1 {
        let sy = (((y as f64 + 0.5 - dy) / ratio).max(0.0) as usize).min(tile.height as usize - 1);
        let row = &tile.pixels[sy * tile.width as usize..(sy + 1) * tile.width as usize];
        let out = &mut canvas.pixels[(y * cw + x0) as usize..(y * cw + x1) as usize];
        for (pixel, &sx) in out.iter_mut().zip(&columns) {
            *pixel = row[sx];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn viewer(pages: u32) -> Viewer {
        let mut viewer = Viewer::new(Arc::new(|| {}), (800, 600), 1.0);
        viewer.set_layout(Layout::uniform(pages, (600.0, 800.0)));
        viewer
    }

    #[test]
    fn goto_and_scroll_stay_in_range() {
        let mut v = viewer(1000);
        v.goto_page(500);
        assert_eq!(v.current_page(), 500);
        v.goto_page(5_000_000);
        assert_eq!(v.current_page(), 1000);
        v.scroll_to_start();
        v.scroll(0.0, 1e9);
        assert_eq!(v.current_page(), 1);
        v.scroll_to_end();
        assert_eq!(v.current_page(), 1000);
    }

    #[test]
    fn zoom_keeps_the_point_under_the_cursor() {
        let mut v = viewer(10);
        v.goto_page(3);
        v.set_cursor(300.0, 200.0);
        let before = (v.ox + 300.0 / v.scale(), v.oy + 200.0 / v.scale());
        v.zoom_by(2.0);
        let after = (v.ox + 300.0 / v.scale(), v.oy + 200.0 / v.scale());
        assert!((before.0 - after.0).abs() < 1e-6 && (before.1 - after.1).abs() < 1e-6);
        assert!((v.zoom_multiple() - 2.0).abs() < 1e-9);
        v.zoom_by(1e9);
        assert!((v.zoom_multiple() - MAX_ZOOM).abs() < 1e-9);
        v.zoom_fit();
        assert!((v.zoom_multiple() - 1.0).abs() < 1e-9);
    }

    #[test]
    fn typed_page_number_is_limited_and_committed() {
        let mut v = viewer(100);
        v.goto_start();
        for c in "12345678901".chars() {
            v.goto_push(c);
        }
        v.goto_pop();
        v.goto_commit();
        assert!(!v.goto_active());
        assert_eq!(v.current_page(), 100);
    }

    #[test]
    fn stretched_blit_covers_the_destination() {
        let tile = Tile {
            page_pt: (2.0, 2.0),
            width: 2,
            height: 2,
            pixels: vec![1, 2, 3, 4],
        };
        let mut pixels = vec![0u32; 16];
        let mut canvas = Canvas {
            pixels: &mut pixels,
            width: 4,
            height: 4,
        };
        blit_scaled(&mut canvas, &tile, 0.0, 0.0, 2.0);
        assert_eq!(pixels[0], 1);
        assert_eq!(pixels[3], 2);
        assert_eq!(pixels[12], 3);
        assert_eq!(pixels[15], 4);
    }
}
