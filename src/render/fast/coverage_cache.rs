//! Cobertura de rellenos que se repiten de una página a otra (membretes,
//! cenefas, marcos, filetes de una plantilla).
//!
//! La cobertura de un relleno solo depende del trazado, de su matriz, de la
//! región y de la regla: con los cuatro iguales, los tramos son los mismos y
//! no hace falta aplanar ni rasterizar. La clave se compara entera, así que un
//! acierto no cambia ni un byte del dibujo. Solo se guarda a la segunda vez
//! que aparece una figura: lo que no se repite paga una huella y nada más.

use super::coverage::Coverage;
use super::flatten::Region;
use crate::geom::Matrix;
use crate::scene::{FillRule, PathRef};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, TryLockError};

/// Con menos puntos, rasterizar cuesta poco más que buscar.
const MIN_POINTS: usize = 16;
/// Con más puntos, la copia de la clave no compensa.
const MAX_POINTS: usize = 1 << 13;
/// Bytes como mucho entre claves y coberturas; al pasarlos se vacía todo.
const MAX_BYTES: usize = 8 << 20;
/// Huellas vistas una vez como mucho; al pasarlas se olvidan.
const MAX_SEEN: usize = 1 << 16;

/// Lo que decide la cobertura, además del trazado.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Placement {
    matrix: [u64; 6],
    region: [i32; 4],
    rule: FillRule,
}

struct Entry {
    at: Placement,
    verbs: Vec<u8>,
    points: Vec<[u64; 2]>,
    coverage: Coverage,
}

impl Entry {
    fn new(at: Placement, path: PathRef<'_>, coverage: &Coverage) -> Self {
        Self {
            at,
            verbs: path.verbs.to_vec(),
            points: path
                .points
                .iter()
                .map(|p| [p.x.to_bits(), p.y.to_bits()])
                .collect(),
            coverage: coverage.clone(),
        }
    }

    fn matches(&self, at: &Placement, path: PathRef<'_>) -> bool {
        self.at == *at
            && self.verbs == path.verbs
            && self.points.len() == path.points.len()
            && self
                .points
                .iter()
                .zip(path.points)
                .all(|(a, p)| *a == [p.x.to_bits(), p.y.to_bits()])
    }

    fn bytes(&self) -> usize {
        entry_bytes(self.verbs.len(), self.points.len(), &self.coverage)
    }
}

/// Lo que ocupa una entrada con `verbs` órdenes y `points` puntos.
fn entry_bytes(verbs: usize, points: usize, coverage: &Coverage) -> usize {
    size_of::<Entry>()
        + verbs
        + points * size_of::<[u64; 2]>()
        + size_of_val(coverage.spans.as_slice())
        + size_of_val(coverage.alphas.as_slice())
}

#[derive(Default)]
struct Store {
    entries: HashMap<u64, Arc<Entry>>,
    seen: HashSet<u64>,
    bytes: usize,
}

/// Qué hay de una figura.
enum Lookup {
    /// Guardada con la misma huella; falta comparar la clave entera.
    Candidate(Arc<Entry>),
    /// Primera vez que se ve.
    Skip,
    /// Ya se había visto: se guarda lo que se rasterice.
    Keep,
}

impl Store {
    fn lookup(&mut self, key: u64) -> Lookup {
        if let Some(entry) = self.entries.get(&key) {
            return Lookup::Candidate(entry.clone());
        }
        if self.seen.len() >= MAX_SEEN {
            self.seen.clear();
        }
        if self.seen.insert(key) {
            Lookup::Skip
        } else {
            Lookup::Keep
        }
    }

    fn insert(&mut self, key: u64, entry: Entry) {
        let size = entry.bytes();
        if size > MAX_BYTES {
            return;
        }
        if self.bytes + size > MAX_BYTES {
            self.entries.clear();
            self.bytes = 0;
        }
        self.bytes += size;
        if let Some(old) = self.entries.insert(key, Arc::new(entry)) {
            self.bytes -= old.bytes();
        }
    }
}

static STORE: LazyLock<Mutex<Store>> = LazyLock::new(Mutex::default);

/// El cerrojo si está libre. Ningún hilo de dibujo espera por la caché: si el
/// sistema desaloja a quien lo tiene, los demás rasterizan y siguen.
fn try_lock(store: &Mutex<Store>) -> Option<MutexGuard<'_, Store>> {
    match store.try_lock() {
        Ok(guard) => Some(guard),
        Err(TryLockError::Poisoned(poisoned)) => Some(poisoned.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

/// Huella de la clave: mezcla multiplicativa palabra a palabra.
fn fingerprint(at: &Placement, path: PathRef<'_>) -> u64 {
    let mix = |h: u64, v: u64| (h.rotate_left(5) ^ v).wrapping_mul(0x517c_c1b7_2722_0a95);
    let mut h = at.matrix.iter().fold(at.rule as u64, |h, &v| mix(h, v));
    h = at.region.iter().fold(h, |h, &v| mix(h, v as u64));
    h = path.verbs.iter().fold(h, |h, &v| mix(h, u64::from(v)));
    path.points
        .iter()
        .fold(h, |h, p| mix(mix(h, p.x.to_bits()), p.y.to_bits()))
}

/// Deja en `out` la cobertura de `path` con la matriz `m` en `region`,
/// guardada o rasterizada con `draw`.
pub(super) fn coverage(
    path: PathRef<'_>,
    m: &Matrix,
    rule: FillRule,
    region: &Region,
    out: &mut Coverage,
    draw: impl FnOnce(&mut Coverage),
) {
    coverage_in(&STORE, path, m, rule, region, out, draw);
}

fn coverage_in(
    store: &Mutex<Store>,
    path: PathRef<'_>,
    m: &Matrix,
    rule: FillRule,
    region: &Region,
    out: &mut Coverage,
    draw: impl FnOnce(&mut Coverage),
) {
    let points = path.points.len();
    if !(MIN_POINTS..=MAX_POINTS).contains(&points) {
        draw(out);
        return;
    }
    let at = Placement {
        matrix: [m.a, m.b, m.c, m.d, m.e, m.f].map(f64::to_bits),
        region: [region.x0, region.y0, region.x1, region.y1],
        rule,
    };
    let key = fingerprint(&at, path);
    // El cerrojo se suelta antes de comparar, rasterizar o copiar.
    let found = try_lock(store).map_or(Lookup::Skip, |mut s| s.lookup(key));
    match found {
        Lookup::Candidate(entry) if entry.matches(&at, path) => {
            out.clear();
            out.spans.extend_from_slice(&entry.coverage.spans);
            out.alphas.extend_from_slice(&entry.coverage.alphas);
        }
        // Otra figura con la misma huella: se dibuja y se queda la primera.
        Lookup::Candidate(_) | Lookup::Skip => draw(out),
        Lookup::Keep => {
            draw(out);
            if entry_bytes(path.verbs.len(), points, out) > MAX_BYTES {
                return;
            }
            let entry = Entry::new(at, path, out);
            if let Some(mut store) = try_lock(store) {
                store.insert(key, entry);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::Point;
    use crate::scene::{PathData, PathStore, VERB_LINE, VERB_MOVE};

    /// Un polígono de `n` puntos, distinto para cada `radius`.
    fn polygon(store: &mut PathStore, n: usize, radius: f64) -> crate::scene::PathId {
        let points = (0..n)
            .map(|i| {
                let a = std::f64::consts::TAU * i as f64 / n as f64;
                Point {
                    x: 50.0 + radius * a.cos(),
                    y: 50.0 + radius * a.sin(),
                }
            })
            .collect();
        let mut verbs = vec![VERB_LINE; n];
        verbs[0] = VERB_MOVE;
        store.add(PathData { verbs, points })
    }

    /// Cuántas veces se rasteriza al pedir la figura, y su cobertura.
    fn ask(
        cache: &Mutex<Store>,
        store: &PathStore,
        id: crate::scene::PathId,
        x1: i32,
    ) -> (u32, Coverage) {
        let region = Region {
            x0: 0,
            y0: 0,
            x1,
            y1: 100,
        };
        let path = store.get(id).expect("trazado");
        let (mut draws, mut out) = (0, Coverage::new());
        coverage_in(
            cache,
            path,
            &Matrix::scale(1.0, 1.0),
            FillRule::NonZero,
            &region,
            &mut out,
            |out| {
                draws += 1;
                out.clear();
                out.push_full(0, 0, x1 as u32);
            },
        );
        (draws, out)
    }

    #[test]
    fn repeated_shapes_are_drawn_twice_and_then_reused() {
        let cache = Mutex::default();
        let mut store = PathStore::new();
        let id = polygon(&mut store, 40, 31.25);
        let first = ask(&cache, &store, id, 97);
        let second = ask(&cache, &store, id, 97);
        let third = ask(&cache, &store, id, 97);
        assert_eq!((first.0, second.0, third.0), (1, 1, 0));
        assert_eq!(third.1.spans(), first.1.spans());
        // Otra región u otro trazado no aciertan.
        assert_eq!(ask(&cache, &store, id, 96).0, 1);
        let other = polygon(&mut store, 40, 31.5);
        assert_eq!(ask(&cache, &store, other, 97).0, 1);
    }

    #[test]
    fn an_entry_only_matches_its_whole_key() {
        let mut store = PathStore::new();
        let id = polygon(&mut store, 40, 31.25);
        let moved = polygon(&mut store, 40, 31.5);
        let path = store.get(id).expect("trazado");
        let at = Placement {
            matrix: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0].map(f64::to_bits),
            region: [0, 0, 97, 100],
            rule: FillRule::NonZero,
        };
        let entry = Entry::new(at, path, &Coverage::new());
        assert!(entry.matches(&at, path));
        // Cada campo por separado: con dos huellas iguales, esta comparación
        // es lo único que evita dibujar otra figura.
        for i in 0..6 {
            let mut other = at;
            other.matrix[i] = 0.25f64.to_bits();
            assert!(!entry.matches(&other, path), "matriz {i}");
            assert_ne!(fingerprint(&other, path), fingerprint(&at, path));
        }
        for i in 0..4 {
            let mut other = at;
            other.region[i] += 1;
            assert!(!entry.matches(&other, path), "región {i}");
            assert_ne!(fingerprint(&other, path), fingerprint(&at, path));
        }
        let other = Placement {
            rule: FillRule::EvenOdd,
            ..at
        };
        assert!(!entry.matches(&other, path), "regla");
        assert_ne!(fingerprint(&other, path), fingerprint(&at, path));
        assert!(!entry.matches(&at, store.get(moved).expect("trazado")));
        let mut verbs = path.verbs.to_vec();
        verbs[20] = VERB_MOVE;
        let cut = store.add(PathData {
            verbs,
            points: store.get(id).expect("trazado").points.to_vec(),
        });
        assert!(!entry.matches(&at, store.get(cut).expect("trazado")));
    }

    #[test]
    fn the_store_stays_under_its_byte_cap() {
        let mut cache = Store::default();
        for key in 0..2000 {
            let coverage = Coverage {
                spans: Vec::new(),
                alphas: vec![0; 8192],
            };
            let at = Placement {
                matrix: [0; 6],
                region: [0; 4],
                rule: FillRule::NonZero,
            };
            cache.insert(
                key,
                Entry {
                    at,
                    verbs: Vec::new(),
                    points: Vec::new(),
                    coverage,
                },
            );
            assert!(cache.bytes <= MAX_BYTES);
        }
        assert!(!cache.entries.is_empty());
    }
}
