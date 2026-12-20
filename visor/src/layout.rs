//! Colocación de las páginas una debajo de otra, en puntos del documento.
//!
//! El eje x tiene el 0 en el centro de la columna. Con muchas páginas no se
//! lee el tamaño de cada una: se supone el de la primera (consulta en O(1)) y
//! solo los documentos pequeños traen la medida exacta.

/// Separación entre páginas, en puntos.
pub const GAP: f64 = 12.0;

#[derive(Debug, Clone)]
pub struct Layout {
    count: u32,
    uniform: (f64, f64),
    exact: Option<Exact>,
    /// Páginas cuyo tamaño real se ha visto y difiere del uniforme, por número.
    known: Vec<Known>,
}

/// Página de tamaño distinto del supuesto.
#[derive(Debug, Clone, Copy)]
struct Known {
    page: u32,
    size: (f64, f64),
    /// Diferencia de altura acumulada de las conocidas anteriores a esta.
    before: f64,
}

#[derive(Debug, Clone)]
struct Exact {
    /// `tops[i]` es la y de la página `i + 1`; el último valor es el fin.
    tops: Vec<f64>,
    sizes: Vec<(f64, f64)>,
    width: f64,
}

impl Layout {
    /// Todas las páginas con el tamaño `size`.
    pub fn uniform(count: u32, size: (f64, f64)) -> Self {
        Self {
            count,
            uniform: size,
            exact: None,
            known: Vec::new(),
        }
    }

    /// Cada página con su tamaño.
    pub fn exact(sizes: Vec<(f64, f64)>) -> Self {
        let mut tops = Vec::with_capacity(sizes.len() + 1);
        let mut y = 0.0;
        let mut width = 0.0f64;
        for &(w, h) in &sizes {
            tops.push(y);
            y += h + GAP;
            width = width.max(w);
        }
        tops.push(y);
        Self {
            count: sizes.len() as u32,
            uniform: sizes.first().copied().unwrap_or((1.0, 1.0)),
            exact: Some(Exact { tops, sizes, width }),
            known: Vec::new(),
        }
    }

    pub fn count(&self) -> u32 {
        self.count
    }

    /// Ancho de la columna: el de la página más ancha conocida.
    pub fn width(&self) -> f64 {
        self.exact.as_ref().map_or(self.uniform.0, |e| e.width)
    }

    pub fn height(&self) -> f64 {
        match &self.exact {
            Some(e) => e.tops.last().copied().unwrap_or(0.0) - GAP,
            None => self.end_of(self.count + 1) - GAP,
        }
    }

    /// Tamaño en puntos de la página `page` (desde 1).
    pub fn size(&self, page: u32) -> (f64, f64) {
        match &self.exact {
            Some(e) => e.sizes[(page - 1) as usize],
            None => match self.known.binary_search_by_key(&page, |k| k.page) {
                Ok(i) => self.known[i].size,
                Err(_) => self.uniform,
            },
        }
    }

    /// Coordenada y del borde superior de la página `page` (desde 1).
    pub fn top(&self, page: u32) -> f64 {
        match &self.exact {
            Some(e) => e.tops[(page - 1) as usize],
            None => self.end_of(page),
        }
    }

    /// Altura de las páginas conocidas antes de `page` respecto de la uniforme.
    fn shift_before(&self, page: u32) -> f64 {
        let i = self.known.partition_point(|k| k.page < page);
        match self.known.get(i) {
            Some(k) => k.before,
            None => {
                let last = self.known.last();
                last.map_or(0.0, |k| k.before + k.size.1 - self.uniform.1)
            }
        }
    }

    /// Coordenada y del borde superior de `page` en una colocación estimada.
    fn end_of(&self, page: u32) -> f64 {
        (page - 1) as f64 * (self.uniform.1 + GAP) + self.shift_before(page)
    }

    /// Anota el tamaño real de una página de una colocación estimada.
    /// Devuelve `true` si ha cambiado algo.
    pub fn learn(&mut self, page: u32, size: (f64, f64)) -> bool {
        let same =
            |a: (f64, f64), b: (f64, f64)| (a.0 - b.0).abs() < 0.01 && (a.1 - b.1).abs() < 0.01;
        if self.exact.is_some() || page == 0 || page > self.count || same(self.size(page), size) {
            return false;
        }
        match self.known.binary_search_by_key(&page, |k| k.page) {
            Ok(i) => self.known[i].size = size,
            Err(i) => self.known.insert(
                i,
                Known {
                    page,
                    size,
                    before: 0.0,
                },
            ),
        }
        let mut sum = 0.0;
        for k in &mut self.known {
            k.before = sum;
            sum += k.size.1 - self.uniform.1;
        }
        true
    }

    /// Página cuya franja (página más separación) contiene la y dada.
    pub fn page_at(&self, y: f64) -> u32 {
        if self.count == 0 {
            return 0;
        }
        let index = match &self.exact {
            Some(e) => e.tops.partition_point(|&t| t <= y).saturating_sub(1),
            None => self.estimated_index(y),
        };
        (index as u32).min(self.count - 1) + 1
    }

    /// Índice (desde 0) de la página en `y` con tamaños estimados.
    fn estimated_index(&self, y: f64) -> usize {
        let step = self.uniform.1 + GAP;
        let j = self
            .known
            .partition_point(|k| (k.page - 1) as f64 * step + k.before <= y);
        let Some(k) = j.checked_sub(1).map(|i| self.known[i]) else {
            return (y / step).floor().max(0.0) as usize;
        };
        let top = (k.page - 1) as f64 * step + k.before;
        let end = top + k.size.1 + GAP;
        if y < end {
            return (k.page - 1) as usize;
        }
        k.page as usize + ((y - end) / step).floor() as usize
    }

    /// Páginas que tocan el tramo vertical `[y0, y1]`.
    pub fn visible(&self, y0: f64, y1: f64) -> std::ops::Range<u32> {
        if self.count == 0 {
            return 1..1;
        }
        let first = self.page_at(y0);
        let mut last = self.page_at(y1);
        if y1 < 0.0 {
            last = 0;
        }
        // La última franja puede acabar en separación: no cuenta como visible.
        if last >= first && self.top(last) > y1 {
            last -= 1;
        }
        first..last + 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uniform_positions() {
        let l = Layout::uniform(1_000_000, (600.0, 800.0));
        assert_eq!(l.top(1), 0.0);
        assert_eq!(l.top(3), 2.0 * (800.0 + GAP));
        assert_eq!(l.page_at(l.top(500_000) + 5.0), 500_000);
        assert_eq!(l.page_at(-10.0), 1);
        assert_eq!(l.page_at(1e18), 1_000_000);
    }

    #[test]
    fn learned_sizes_shift_later_pages() {
        let mut l = Layout::uniform(100, (100.0, 200.0));
        let s = 200.0 + GAP;
        assert!(l.learn(10, (100.0, 300.0)));
        assert!(!l.learn(10, (100.0, 300.0)));
        assert_eq!(l.top(10), 9.0 * s);
        assert_eq!(l.top(11), 9.0 * s + 300.0 + GAP);
        assert_eq!(l.top(50), 49.0 * s + 100.0);
        assert!(l.learn(5, (100.0, 150.0)));
        assert_eq!(l.top(11), 10.0 * s + 50.0);
        for p in [1, 4, 5, 6, 10, 11, 12, 99, 100] {
            assert_eq!(l.page_at(l.top(p) + 1.0), p, "página {p}");
        }
        assert_eq!(l.size(10), (100.0, 300.0));
        assert_eq!(l.size(11), (100.0, 200.0));
    }

    #[test]
    fn exact_positions_and_visible() {
        let l = Layout::exact(vec![(100.0, 200.0), (300.0, 100.0), (100.0, 100.0)]);
        assert_eq!(l.width(), 300.0);
        assert_eq!(l.top(2), 212.0);
        assert_eq!(l.page_at(215.0), 2);
        assert_eq!(l.visible(0.0, 100.0), 1..2);
        assert_eq!(l.visible(150.0, 250.0), 1..3);
        assert_eq!(l.visible(1e9, 2e9), 3..4);
        assert_eq!(l.height(), 212.0 + 112.0 + 100.0);
    }
}
