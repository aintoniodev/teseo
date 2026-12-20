//! Búsqueda de texto (Cmd/Ctrl+F): estado, recorrido del documento en hilos
//! aparte y caché del texto extraído.
//!
//! El recorrido empieza por la página visible y avanza hacia las dos
//! direcciones a la vez, así que la primera coincidencia cercana sale enseguida
//! aunque recorrer todo el documento tarde. Cada consulta nueva cancela la
//! anterior: los hilos comprueban una generación compartida entre página y página.

use crate::hud::Canvas;
use crate::tiles::Doc;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use teseo::geom::Rect;
use teseo::text::{Match, PageText, TextChar, page_text, search as search_page};

/// Texto extraído que se conserva, en bytes aproximados.
const CACHE_BYTES: usize = 128 << 20;
const FILL: u32 = 0x00_ff_d6_00;
const FILL_CURRENT: u32 = 0x00_ff_6a_00;
const BAR: u32 = 0x00_30_30_38;
const BAR_TEXT: u32 = 0x00_f0_f0_f0;
const BAR_DIM: u32 = 0x00_a8_a8_b4;

/// Página que toca en el turno `ticket` de un recorrido que empieza en `start`:
/// la inicial, y luego una por delante y otra por detrás, y cuando se acaba un
/// lado, el otro. Recorre las `total` páginas sin repetir ninguna.
pub fn page_for_ticket(ticket: u32, start: u32, total: u32) -> Option<u32> {
    if ticket >= total || start == 0 || start > total {
        return None;
    }
    let (below, above) = (start - 1, total - start);
    let paired = below.min(above);
    let in_pairs = 1 + 2 * u64::from(paired);
    Some(if u64::from(ticket) < in_pairs {
        match ticket {
            0 => start,
            t if t % 2 == 1 => start + t.div_ceil(2),
            t => start - t / 2,
        }
    } else {
        let rest = (u64::from(ticket) - in_pairs) as u32;
        if above > below {
            start + paired + 1 + rest
        } else {
            start - paired - 1 - rest
        }
    })
}

/// Coincidencias halladas, por página, y cuál es la actual.
#[derive(Default)]
pub struct Results {
    found: BTreeMap<u32, Vec<Match>>,
    count: usize,
    current: Option<(u32, usize)>,
    /// Coincidencias en páginas anteriores a la de `current`.
    before: usize,
}

impl Results {
    pub fn add(&mut self, page: u32, matches: Vec<Match>) {
        if matches.is_empty() {
            return;
        }
        self.count += matches.len();
        if self.current.is_some_and(|(p, _)| page < p) {
            self.before += matches.len();
        }
        self.found.insert(page, matches);
    }

    pub fn total(&self) -> usize {
        self.count
    }

    pub fn current(&self) -> Option<(u32, usize)> {
        self.current
    }

    pub fn set_current(&mut self, current: Option<(u32, usize)>) {
        self.current = current;
        self.before = current.map_or(0, |(p, _)| {
            self.found.range(..p).map(|(_, m)| m.len()).sum()
        });
    }

    /// Posición de la actual entre todas, desde 1.
    pub fn position(&self) -> Option<usize> {
        self.current.map(|(_, i)| self.before + i + 1)
    }

    pub fn on_page(&self, page: u32) -> &[Match] {
        self.found.get(&page).map_or(&[], Vec::as_slice)
    }

    /// La primera coincidencia desde `page`; si no hay ninguna, la última
    /// anterior.
    pub fn first_from(&self, page: u32) -> Option<(u32, usize)> {
        let ahead = self.found.range(page..).next().map(|(&p, _)| (p, 0));
        ahead.or_else(|| {
            let (&p, m) = self.found.range(..page).next_back()?;
            Some((p, m.len() - 1))
        })
    }

    /// La coincidencia siguiente o anterior a la actual, dando la vuelta al
    /// llegar al final de las conocidas.
    pub fn step(&self, forward: bool) -> Option<(u32, usize)> {
        let Some((page, index)) = self.current else {
            return self.first_from(0);
        };
        let len = self.found.get(&page).map_or(0, Vec::len);
        if forward {
            if index + 1 < len {
                return Some((page, index + 1));
            }
            let next = self.found.range(page + 1..).next();
            let (&p, _) = next.or_else(|| self.found.iter().next())?;
            Some((p, 0))
        } else {
            if index > 0 {
                return Some((page, index - 1));
            }
            let prev = self.found.range(..page).next_back();
            let (&p, m) = prev.or_else(|| self.found.iter().next_back())?;
            Some((p, m.len() - 1))
        }
    }
}

/// Texto extraído de las páginas, con un tope de memoria: al pasarse, sale
/// primero lo más antiguo.
struct TextCache {
    map: HashMap<u32, (Arc<PageText>, usize)>,
    order: VecDeque<u32>,
    bytes: usize,
    limit: usize,
}

impl TextCache {
    fn new(limit: usize) -> Self {
        Self {
            map: HashMap::new(),
            order: VecDeque::new(),
            bytes: 0,
            limit,
        }
    }

    fn get(&self, page: u32) -> Option<Arc<PageText>> {
        self.map.get(&page).map(|(text, _)| text.clone())
    }

    fn insert(&mut self, page: u32, text: Arc<PageText>) {
        let size = text.chars.len() * size_of::<TextChar>() + 64;
        if self.map.insert(page, (text, size)).is_some() {
            return;
        }
        self.bytes += size;
        self.order.push_back(page);
        while self.bytes > self.limit {
            let Some(old) = self.order.pop_front() else {
                break;
            };
            if let Some((_, freed)) = self.map.remove(&old) {
                self.bytes -= freed;
            }
        }
    }
}

struct Found {
    generation: u64,
    page: u32,
    matches: Vec<Match>,
}

/// Lo que comparten los hilos de una consulta.
struct Job {
    doc: Arc<Doc>,
    cache: Arc<Mutex<TextCache>>,
    query: String,
    start: u32,
    total: u32,
    ticket: AtomicU32,
    generation: u64,
    live: Arc<AtomicU64>,
    tx: Sender<Found>,
    notify: Arc<dyn Fn() + Send + Sync>,
}

impl Job {
    fn text_of(&self, page: u32) -> Option<Arc<PageText>> {
        if let Some(text) = self.cache.lock().ok()?.get(page) {
            return Some(text);
        }
        let info = self.doc.tree.page(&self.doc.document, page).ok()?;
        let text = Arc::new(page_text(&self.doc.document, &info).ok()?);
        if !text.chars.is_empty() {
            self.cache.lock().ok()?.insert(page, text.clone());
        }
        Some(text)
    }

    fn run(&self) {
        while self.live.load(Ordering::Relaxed) == self.generation {
            let ticket = self.ticket.fetch_add(1, Ordering::Relaxed);
            let Some(page) = page_for_ticket(ticket, self.start, self.total) else {
                break;
            };
            let matches = self
                .text_of(page)
                .map(|text| search_page(&text, &self.query))
                .unwrap_or_default();
            let hit = !matches.is_empty();
            let found = Found {
                generation: self.generation,
                page,
                matches,
            };
            if self.tx.send(found).is_err() {
                break;
            }
            if hit || ticket.is_multiple_of(32) {
                (self.notify)();
            }
        }
        (self.notify)();
    }
}

pub struct Search {
    open: bool,
    query: String,
    live: Arc<AtomicU64>,
    generation: u64,
    results: Results,
    /// La actual la elige la búsqueda (la más cercana a `start`) y no el usuario.
    auto: bool,
    start: u32,
    scanned: u32,
    total: u32,
    jump: bool,
    tx: Sender<Found>,
    rx: Receiver<Found>,
    context: Option<(Arc<Doc>, Arc<Mutex<TextCache>>)>,
    notify: Arc<dyn Fn() + Send + Sync>,
}

impl Search {
    pub fn new(notify: Arc<dyn Fn() + Send + Sync>) -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            open: false,
            query: String::new(),
            live: Arc::new(AtomicU64::new(0)),
            generation: 0,
            results: Results::default(),
            auto: true,
            start: 1,
            scanned: 0,
            total: 0,
            jump: false,
            tx,
            rx,
            context: None,
            notify,
        }
    }

    /// Cambia de documento: se cancela todo y la barra se cierra.
    pub fn set_doc(&mut self, doc: Option<Arc<Doc>>) {
        self.cancel();
        self.open = false;
        self.query.clear();
        self.context = doc.map(|d| (d, Arc::new(Mutex::new(TextCache::new(CACHE_BYTES)))));
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    #[cfg(test)]
    pub fn query(&self) -> &str {
        &self.query
    }

    pub fn results(&self) -> &Results {
        &self.results
    }

    /// Hay un recorrido sin terminar.
    pub fn searching(&self) -> bool {
        self.total > 0 && self.scanned < self.total
    }

    pub fn open(&mut self, page: u32) {
        if !self.open {
            self.open = true;
            self.restart(page);
        }
    }

    pub fn close(&mut self) {
        self.open = false;
        self.cancel();
    }

    pub fn push_str(&mut self, text: &str, page: u32) {
        self.query.push_str(text);
        self.restart(page);
    }

    pub fn pop(&mut self, page: u32) {
        self.query.pop();
        self.restart(page);
    }

    fn cancel(&mut self) {
        self.generation = self.live.fetch_add(1, Ordering::Relaxed) + 1;
        self.results = Results::default();
        self.scanned = 0;
        self.total = 0;
        self.jump = false;
        while self.rx.try_recv().is_ok() {}
    }

    /// Empieza de nuevo la búsqueda de la consulta actual desde `page`.
    fn restart(&mut self, page: u32) {
        self.cancel();
        let Some((doc, cache)) = self.context.clone() else {
            return;
        };
        if self.query.trim().is_empty() {
            return;
        }
        self.auto = true;
        self.total = doc.tree.len();
        self.start = page.clamp(1, self.total.max(1));
        let job = Arc::new(Job {
            doc,
            cache,
            query: self.query.clone(),
            start: self.start,
            total: self.total,
            ticket: AtomicU32::new(0),
            generation: self.generation,
            live: self.live.clone(),
            tx: self.tx.clone(),
            notify: self.notify.clone(),
        });
        let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
        for _ in 0..(cores / 2).clamp(1, 3) {
            let job = job.clone();
            std::thread::spawn(move || job.run());
        }
    }

    /// Recoge lo que han hallado los hilos. Devuelve `true` si algo cambió.
    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        while let Ok(found) = self.rx.try_recv() {
            if found.generation != self.generation {
                continue;
            }
            self.scanned += 1;
            changed = true;
            self.results.add(found.page, found.matches);
        }
        if changed && self.auto {
            let best = self.results.first_from(self.start);
            if best != self.results.current() {
                self.results.set_current(best);
                self.jump = best.is_some();
            }
        }
        changed
    }

    /// Va a la coincidencia siguiente (`forward`) o a la anterior.
    pub fn step(&mut self, forward: bool) {
        self.auto = false;
        if let Some(next) = self.results.step(forward) {
            self.results.set_current(Some(next));
            self.jump = true;
        }
    }

    /// Página y caja de la actual si la vista tiene que ir hasta ella.
    pub fn take_jump(&mut self) -> Option<(u32, Rect)> {
        if !std::mem::take(&mut self.jump) {
            return None;
        }
        let (page, index) = self.results.current()?;
        let rect = self.results.on_page(page).get(index)?.rects.first()?;
        Some((page, *rect))
    }

    /// Texto de la barra a la derecha: la posición o cómo va el recorrido.
    pub fn status_text(&self) -> String {
        let total = self.results.total();
        let progress = if self.total > 0 {
            f64::from(self.scanned) * 100.0 / f64::from(self.total)
        } else {
            100.0
        };
        let tail = if self.searching() {
            format!(" - BUSCANDO {progress:.1}%")
        } else {
            String::new()
        };
        match (self.results.position(), total) {
            _ if self.query.trim().is_empty() => String::new(),
            (Some(n), m) => format!("{n} DE {m}{tail}"),
            (None, _) if self.searching() => format!("BUSCANDO {progress:.1}%"),
            (None, _) => "NO HAY NINGUNA".to_string(),
        }
    }

    /// Dibuja la barra arriba del lienzo, con `scale` píxeles por punto de la fuente.
    pub fn draw_bar(&self, canvas: &mut Canvas, scale: i64) {
        let height = 7 * scale + 8 * scale;
        canvas.fill(0, 0, canvas.width as i64, height, BAR);
        let y = 4 * scale;
        let status = self.status_text();
        let status_w = Canvas::text_width(&status, scale);
        let room = canvas.width as i64 - status_w - 12 * scale;
        let label = format!("BUSCAR: {}_", self.query);
        let skip = label
            .chars()
            .count()
            .saturating_sub((room / (6 * scale)).max(1) as usize);
        let shown: String = label.chars().skip(skip).collect();
        canvas.text(4 * scale, y, &shown, scale, BAR_TEXT);
        let x = canvas.width as i64 - status_w - 4 * scale;
        canvas.text(x, y, &status, scale, BAR_DIM);
    }

    /// Resalta las coincidencias de `page`, colocada con su esquina en
    /// `(x, y)` píxeles y a `s` píxeles por punto.
    pub fn draw_highlights(&self, canvas: &mut Canvas, page: u32, x: i64, y: i64, s: f64) {
        let current = self.results.current();
        for (i, found) in self.results.on_page(page).iter().enumerate() {
            let is_current = current == Some((page, i));
            let (color, alpha) = if is_current {
                (FILL_CURRENT, 140)
            } else {
                (FILL, 110)
            };
            for rect in &found.rects {
                let x0 = (x as f64 + rect.x0() * s).floor() as i64;
                let x1 = (x as f64 + rect.x1() * s).ceil() as i64;
                let y0 = (y as f64 + rect.y0() * s).floor() as i64;
                let y1 = (y as f64 + rect.y1() * s).ceil() as i64;
                canvas.blend(x0, y0, x1 - x0, y1 - y0, color, alpha);
            }
        }
    }
}

impl Drop for Search {
    fn drop(&mut self) {
        self.live.fetch_add(1, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn hit(page: usize) -> Vec<Match> {
        let at = page as f64;
        vec![Match {
            start: 0,
            end: 1,
            rects: vec![Rect::new(at, 0.0, at + 1.0, 1.0)],
        }]
    }

    fn results(pages: &[u32]) -> Results {
        let mut r = Results::default();
        for &p in pages {
            r.add(p, hit(p as usize));
        }
        r
    }

    #[test]
    fn tickets_cover_every_page_once_starting_near_the_start() {
        for (start, total) in [(1, 1), (1, 7), (7, 7), (4, 7), (2, 9), (8, 9), (500, 1000)] {
            let order: Vec<u32> = (0..total)
                .map(|t| page_for_ticket(t, start, total).unwrap())
                .collect();
            let mut sorted = order.clone();
            sorted.sort_unstable();
            assert_eq!(sorted, (1..=total).collect::<Vec<_>>(), "{start}/{total}");
            assert_eq!(order[0], start);
        }
        assert_eq!(page_for_ticket(1, 5, 9), Some(6));
        assert_eq!(page_for_ticket(2, 5, 9), Some(4));
        assert_eq!(page_for_ticket(9, 5, 9), None);
        assert_eq!(page_for_ticket(0, 0, 9), None);
        assert_eq!(page_for_ticket(1, 1_000_000, 1_000_000), Some(999_999));
    }

    #[test]
    fn stepping_wraps_and_counts_position() {
        let mut r = results(&[3]);
        r.add(9, [hit(9), hit(10)].concat());
        assert_eq!(r.total(), 3);
        assert_eq!(r.first_from(4), Some((9, 0)));
        assert_eq!(r.first_from(10), Some((9, 1)));
        r.set_current(Some((3, 0)));
        assert_eq!(r.position(), Some(1));
        for (expect, n) in [((9, 0), 2), ((9, 1), 3), ((3, 0), 1)] {
            let next = r.step(true).unwrap();
            assert_eq!(next, expect);
            r.set_current(Some(next));
            assert_eq!(r.position(), Some(n));
        }
        assert_eq!(r.step(false), Some((9, 1)));
        assert!(Results::default().step(true).is_none());
    }

    #[test]
    fn matches_arriving_before_the_current_page_keep_the_position() {
        let mut r = results(&[10]);
        r.set_current(Some((10, 0)));
        r.add(4, [hit(4), hit(5)].concat());
        assert_eq!(r.position(), Some(3));
        assert_eq!(r.total(), 3);
    }

    #[test]
    fn cache_evicts_the_oldest_over_the_limit() {
        let text = |n: usize| {
            Arc::new(PageText {
                chars: vec![
                    TextChar {
                        ch: 'a',
                        rect: Rect::new(0.0, 0.0, 1.0, 1.0),
                        synthetic: false,
                    };
                    n
                ],
                width: 1.0,
                height: 1.0,
            })
        };
        let one = text(10);
        let size = 10 * size_of::<TextChar>() + 64;
        let mut cache = TextCache::new(size * 2);
        for page in 1..=3 {
            cache.insert(page, one.clone());
        }
        assert!(cache.get(1).is_none());
        assert!(cache.get(2).is_some() && cache.get(3).is_some());
        assert!(cache.bytes <= size * 2);
    }

    /// PDF de una página de Helvetica por cada texto.
    fn pdf_with_pages(pages: &[&str]) -> Vec<u8> {
        let n = pages.len();
        let mut objects = vec![
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            format!(
                "<< /Type /Pages /Kids [{}] /Count {n} >>",
                (0..n)
                    .map(|i| format!("{} 0 R", 4 + 2 * i))
                    .collect::<Vec<_>>()
                    .join(" ")
            ),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
        ];
        for (i, text) in pages.iter().enumerate() {
            let content = format!("BT /F1 24 Tf 50 700 Td ({text}) Tj ET");
            objects.push(format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
                 /Resources << /Font << /F1 3 0 R >> >> /Contents {} 0 R >>",
                5 + 2 * i
            ));
            objects.push(format!(
                "<< /Length {} >>\nstream\n{content}\nendstream",
                content.len()
            ));
        }
        let mut out = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        for (i, body) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend(format!("{} 0 obj\n{body}\nendobj\n", i + 1).bytes());
        }
        let xref = out.len();
        out.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).bytes());
        for off in offsets {
            out.extend(format!("{off:010} 00000 n \n").bytes());
        }
        let tail = format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        );
        out.extend(tail.bytes());
        out
    }

    fn open_doc(pages: &[&str]) -> Arc<Doc> {
        let document = teseo::document::Document::from_bytes(pdf_with_pages(pages)).unwrap();
        let tree = teseo::pages::PageTree::open(&document).unwrap();
        Arc::new(Doc { document, tree })
    }

    fn wait_done(search: &mut Search) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while search.searching() {
            search.poll();
            assert!(Instant::now() < deadline, "la búsqueda no termina");
            std::thread::sleep(Duration::from_millis(1));
        }
        search.poll();
    }

    #[test]
    fn searches_a_real_document_from_the_visible_page() {
        let doc = open_doc(&["uno dos", "tres CUATRO", "cuatro cinco", "seis", "Cuatro"]);
        let mut s = Search::new(Arc::new(|| {}));
        s.set_doc(Some(doc));
        s.open(4);
        s.push_str("cuatro", 4);
        wait_done(&mut s);
        assert_eq!(s.results().total(), 3);
        // La más cercana hacia delante de la página 4 es la 5.
        assert_eq!(s.results().current(), Some((5, 0)));
        assert_eq!(s.status_text(), "3 DE 3");
        s.step(true);
        assert_eq!(s.results().current(), Some((2, 0)));
        assert!(s.take_jump().is_some() && s.take_jump().is_none());
        s.pop(4);
        wait_done(&mut s);
        assert_eq!(s.results().total(), 3);
        s.push_str("zzz", 1);
        wait_done(&mut s);
        assert_eq!(s.status_text(), "NO HAY NINGUNA");
        s.close();
        assert_eq!(s.results().total(), 0);
        assert!(!s.is_open());
    }

    #[test]
    fn a_new_query_discards_the_old_results() {
        let doc = open_doc(&["alfa", "beta", "alfa beta"]);
        let mut s = Search::new(Arc::new(|| {}));
        s.set_doc(Some(doc));
        s.open(1);
        s.push_str("alfa", 1);
        s.push_str("x", 1);
        wait_done(&mut s);
        assert_eq!(s.query(), "alfax");
        assert_eq!(s.results().total(), 0);
        s.pop(1);
        wait_done(&mut s);
        assert_eq!(s.results().total(), 2);
    }
}
