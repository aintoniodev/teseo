//! Línea de tiempo de los hilos del camino en flujo, solo para medir: con la
//! característica `trace` cada etapa anota cuándo empieza y acaba (en pared)
//! y qué bloque trabaja; sin ella, todo esto desaparece al compilar.

#[cfg(feature = "trace")]
mod imp {
    use std::cell::Cell;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Mutex, OnceLock};
    use std::time::Instant;

    struct Event {
        thread: usize,
        role: &'static str,
        kind: &'static str,
        index: usize,
        start: u64,
        end: u64,
    }

    static EVENTS: Mutex<Vec<Event>> = Mutex::new(Vec::new());
    static NEXT_THREAD: AtomicUsize = AtomicUsize::new(0);

    thread_local! {
        static ME: Cell<(usize, &'static str)> = const { Cell::new((usize::MAX, "")) };
    }

    fn base() -> Instant {
        static BASE: OnceLock<Instant> = OnceLock::new();
        *BASE.get_or_init(Instant::now)
    }

    fn now() -> u64 {
        u64::try_from(base().elapsed().as_nanos()).unwrap_or(u64::MAX)
    }

    /// Pone al hilo actual su papel (`interp`, `bands`, `main`, ...).
    pub fn role(role: &'static str) {
        let id = NEXT_THREAD.fetch_add(1, Ordering::Relaxed);
        ME.with(|me| me.set((id, role)));
    }

    /// Un tramo: se anota al soltarlo.
    pub struct Span {
        kind: &'static str,
        index: usize,
        start: u64,
    }

    pub fn span(kind: &'static str, index: usize) -> Span {
        Span {
            kind,
            index,
            start: now(),
        }
    }

    impl Drop for Span {
        fn drop(&mut self) {
            let (thread, role) = ME.with(Cell::get);
            let event = Event {
                thread,
                role,
                kind: self.kind,
                index: self.index,
                start: self.start,
                end: now(),
            };
            EVENTS.lock().unwrap().push(event);
        }
    }

    /// Vacía lo anotado y lo devuelve como líneas
    /// `hilo papel tipo bloque inicio_ns fin_ns`, con el origen en `origin`.
    pub fn take(origin: u64) -> String {
        let mut events = std::mem::take(&mut *EVENTS.lock().unwrap());
        events.sort_by_key(|e| (e.thread, e.start));
        let mut out = String::new();
        for e in events {
            let (s, f) = (e.start.saturating_sub(origin), e.end.saturating_sub(origin));
            out.push_str(&format!(
                "{} {} {} {} {} {}\n",
                e.thread, e.role, e.kind, e.index, s, f
            ));
        }
        out
    }

    /// Instante actual en la escala de los eventos.
    pub fn mark() -> u64 {
        now()
    }

    /// Valor de ajuste de la variable `TESEO_X_<name>`, para probar tamaños.
    pub fn knob(name: &str, default: usize) -> usize {
        std::env::var(format!("TESEO_X_{name}"))
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(default)
    }

    /// Como `knob`, con la variable en MiB y el valor en bytes.
    pub fn knob_mib(name: &str, default: usize) -> usize {
        match std::env::var(format!("TESEO_X_{name}")) {
            Ok(v) => v.parse::<usize>().map_or(default, |mib| mib << 20),
            Err(_) => default,
        }
    }
}

#[cfg(not(feature = "trace"))]
mod imp {
    pub struct Span;
    /// Vacío: existe para que `drop(span)` valga igual con y sin `trace`.
    impl Drop for Span {
        #[inline(always)]
        fn drop(&mut self) {}
    }
    #[inline(always)]
    pub fn role(_: &'static str) {}
    #[inline(always)]
    pub fn span(_: &'static str, _: usize) -> Span {
        Span
    }
    pub fn take(_: u64) -> String {
        String::new()
    }
    pub fn mark() -> u64 {
        0
    }
    #[inline(always)]
    pub fn knob(_: &str, default: usize) -> usize {
        default
    }
    #[inline(always)]
    pub fn knob_mib(_: &str, default: usize) -> usize {
        default
    }
}

pub use imp::*;
