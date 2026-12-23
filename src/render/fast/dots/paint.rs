//! Cobertura de los trazos sueltos: una máscara de 8×8 muestras por píxel y
//! capa de color. La unión de trazos del mismo color opaco es un «o» de bits,
//! conmutativo, así que el resultado no depende del reparto entre hilos; el
//! orden entre colores lo dan las capas.

use super::fill::dust;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};

/// Muestras por lado de píxel.
pub(super) const SAMPLES: i64 = 8;
/// Medio grosor, en muestras, desde el que todo disco cubre al menos un
/// centro: media diagonal de su celda (0,708).
pub(super) const MIN_RADIUS: f64 = 0.71;
/// Lado de una tesela, en píxeles.
const TILE: usize = 64;
/// Tope de teselas entre todas las capas (32 KiB cada una, y 4 KiB más si
/// tiene polvo).
const MAX_TILES: usize = 8192;
/// Muestras de una caja desde las que un relleno cuenta en el presupuesto de
/// área (64 píxeles); los menores los acota el largo del texto.
const LARGE: i64 = 4096;
/// Presupuesto de área de los rellenos grandes, en lienzos.
const MAX_CANVASES: u64 = 64;
/// Parte de los píxeles que pueden ser lados casi rectos fuera de la rejilla:
/// con menos del 1 %, el p99 no los ve.
const EDGE_SHARE: usize = 200;

/// Rectángulo de muestras, con los extremos altos sin incluir.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct SampleRect {
    pub(super) x0: i64,
    pub(super) y0: i64,
    pub(super) x1: i64,
    pub(super) y1: i64,
}

impl SampleRect {
    pub(super) fn intersect(self, other: SampleRect) -> SampleRect {
        SampleRect {
            x0: self.x0.max(other.x0),
            y0: self.y0.max(other.y0),
            x1: self.x1.min(other.x1),
            y1: self.y1.min(other.y1),
        }
    }
}

/// Lienzo compartido: tamaño, teselas gastadas y aviso de haber renunciado.
pub(super) struct Canvas {
    pub(super) width: usize,
    pub(super) height: usize,
    used: AtomicUsize,
    /// Muestras de las cajas de los rellenos grandes.
    filled: AtomicU64,
    /// Píxeles de lados casi rectos que no caen en el borde de un píxel.
    edges: AtomicUsize,
    pub(super) failed: AtomicBool,
}

type Tile = Box<[AtomicU64]>;
/// Por píxel, la muestra más baja que se apuntó, o `NO_DUST`.
type Dust = Box<[AtomicU8]>;
const NO_DUST: u8 = u8::MAX;

/// Muestras cubiertas por un color.
pub(super) struct Layer {
    pub(super) color: [f32; 3],
    across: usize,
    tiles: Vec<OnceLock<Option<Tile>>>,
    /// Por tesela, la muestra de cada píxel tocado por un disco que no cubrió
    /// ningún centro. Solo cuenta si el píxel queda sin nada más.
    dust: Vec<OnceLock<Option<Dust>>>,
    /// Qué teselas han gastado ya presupuesto: una por sitio, la pida antes
    /// la cobertura o el polvo. Así la cuenta no depende del orden: el atajo
    /// de `disc` solo se salta un apunte donde ya hay cobertura.
    charged: Vec<AtomicBool>,
}

impl Canvas {
    pub(super) fn new(width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            used: AtomicUsize::new(0),
            filled: AtomicU64::new(0),
            edges: AtomicUsize::new(0),
            failed: AtomicBool::new(false),
        }
    }

    pub(super) fn bounds(&self) -> SampleRect {
        SampleRect {
            x0: 0,
            y0: 0,
            x1: self.width as i64 * SAMPLES,
            y1: self.height as i64 * SAMPLES,
        }
    }

    pub(super) fn layer(&self, color: [f32; 3]) -> Layer {
        let across = self.width.div_ceil(TILE);
        let count = across * self.height.div_ceil(TILE);
        Layer {
            color,
            across,
            tiles: (0..count).map(|_| OnceLock::new()).collect(),
            dust: (0..count).map(|_| OnceLock::new()).collect(),
            charged: (0..count).map(|_| AtomicBool::new(false)).collect(),
        }
    }

    /// Apunta el área de un relleno, ya recortada y no vacía; `false` si el
    /// total pasa del presupuesto. La suma no depende del orden.
    #[inline(always)]
    pub(super) fn charge_area(&self, area: SampleRect) -> bool {
        let samples = (area.x1 - area.x0) * (area.y1 - area.y0);
        if samples <= LARGE {
            return true;
        }
        let samples = samples as u64;
        let limit = (self.width * self.height) as u64 * (SAMPLES * SAMPLES) as u64 * MAX_CANVASES;
        // Relaxed: es una suma suelta, no publica otros datos.
        self.filled.fetch_add(samples, Ordering::Relaxed) + samples <= limit
    }

    /// Apunta lados imprecisos, en píxeles; `false` si ya son demasiados.
    /// La suma no depende del orden.
    pub(super) fn charge_edges(&self, pixels: f64) -> bool {
        let pixels = pixels.ceil() as usize;
        if pixels == 0 {
            return true;
        }
        // Relaxed: es una suma suelta, no publica otros datos.
        let before = self.edges.fetch_add(pixels, Ordering::Relaxed);
        before.saturating_add(pixels) <= self.width * self.height / EDGE_SHARE
    }

    /// Cobra la tesela de `charged` si aún no lo estaba; `false` si ya no
    /// queda presupuesto.
    fn charge(&self, charged: &AtomicBool) -> bool {
        // Relaxed: solo se cuentan sitios distintos, y al renunciar no
        // importa quién lo vea antes.
        if !charged.swap(true, Ordering::Relaxed)
            && self.used.fetch_add(1, Ordering::Relaxed) >= MAX_TILES
        {
            self.failed.store(true, Ordering::Relaxed);
        }
        !self.failed.load(Ordering::Relaxed)
    }
}

impl Layer {
    /// Añade `mask` al píxel `(x, y)`, que está dentro del lienzo.
    #[inline(always)]
    fn or(&self, canvas: &Canvas, x: usize, y: usize, mask: u64) {
        let index = y / TILE * self.across + x / TILE;
        let slot = &self.tiles[index];
        let new = || {
            canvas
                .charge(&self.charged[index])
                .then(|| (0..TILE * TILE).map(|_| AtomicU64::new(0)).collect())
        };
        let Some(tile) = slot.get_or_init(new) else {
            return;
        };
        let word = &tile[(y % TILE) * TILE + x % TILE];
        // Un píxel ya macizo, o que ya tiene estas muestras, no se escribe:
        // así los hilos no se pelean la línea de caché.
        if word.load(Ordering::Relaxed) & mask != mask {
            // Relaxed: los bits no publican otros datos, y la composición
            // empieza después de unir los hilos.
            word.fetch_or(mask, Ordering::Relaxed);
        }
    }

    /// Añade una caja de muestras, no vacía y dentro del lienzo, píxel a
    /// píxel: máscara de filas por máscara de columnas.
    #[inline(always)]
    pub(super) fn block(&self, canvas: &Canvas, area: SampleRect) {
        let part = |lo: i64, hi: i64, pixel: i64| {
            let from = (lo - pixel * SAMPLES).max(0);
            let to = (hi - pixel * SAMPLES).min(SAMPLES);
            (from, to - from)
        };
        for y in area.y0 / SAMPLES..=(area.y1 - 1) / SAMPLES {
            let (row, rows) = part(area.y0, area.y1, y);
            let rows = (u64::MAX >> (64 - rows * SAMPLES)) << (row * SAMPLES);
            for x in area.x0 / SAMPLES..=(area.x1 - 1) / SAMPLES {
                let (col, cols) = part(area.x0, area.x1, x);
                let cols = (((1u64 << cols) - 1) << col) * 0x0101_0101_0101_0101;
                self.or(canvas, x as usize, y as usize, cols & rows);
            }
        }
    }

    /// Si la caja de muestras, no vacía, ya está entera: en las manchas
    /// macizas casi todos los discos caen así y no hay más que hacer. Solo
    /// mira cajas de hasta dos píxeles por lado.
    #[inline(always)]
    pub(super) fn holds(&self, area: SampleRect) -> bool {
        let (x0, x1) = (area.x0 / SAMPLES, (area.x1 - 1) / SAMPLES);
        let (y0, y1) = (area.y0 / SAMPLES, (area.y1 - 1) / SAMPLES);
        if x1 - x0 > 1 || y1 - y0 > 1 {
            return false;
        }
        if x0 == x1 && y0 == y1 {
            let row = ((1u64 << (area.x1 - area.x0)) - 1) << (area.x0 % SAMPLES);
            let rows = u64::MAX >> (64 - (area.y1 - area.y0) * SAMPLES);
            let mask = ((row * 0x0101_0101_0101_0101) & rows) << (area.y0 % SAMPLES * SAMPLES);
            return self.coverage(x0 as usize, y0 as usize) & mask == mask;
        }
        for y in y0..=y1 {
            for x in x0..=x1 {
                if self.coverage(x as usize, y as usize) != u64::MAX {
                    return false;
                }
            }
        }
        true
    }

    /// Apunta la muestra `(i, j)` de un disco que no cubrió ningún centro.
    pub(super) fn touch(&self, canvas: &Canvas, i: i64, j: i64) {
        let (x, y) = ((i / SAMPLES) as usize, (j / SAMPLES) as usize);
        let index = y / TILE * self.across + x / TILE;
        let new = || {
            canvas
                .charge(&self.charged[index])
                .then(|| (0..TILE * TILE).map(|_| AtomicU8::new(NO_DUST)).collect())
        };
        if let Some(tile) = self.dust[index].get_or_init(new) {
            let sample = (j % SAMPLES * SAMPLES + i % SAMPLES) as u8;
            tile[(y % TILE) * TILE + x % TILE].fetch_min(sample, Ordering::Relaxed);
        }
    }

    /// Muestras cubiertas del píxel.
    #[inline(always)]
    pub(super) fn coverage(&self, x: usize, y: usize) -> u64 {
        let index = y / TILE * self.across + x / TILE;
        match self.tiles[index].get() {
            Some(Some(tile)) => tile[(y % TILE) * TILE + x % TILE].load(Ordering::Relaxed),
            _ => 0,
        }
    }

    /// Lo que se compone: las muestras cubiertas o, si no hay ninguna y solo
    /// pasaron discos finísimos, la primera de ellos (no depende del orden).
    pub(super) fn shown(&self, x: usize, y: usize) -> u64 {
        let covered = self.coverage(x, y);
        if covered != 0 {
            return covered;
        }
        match self.dust[y / TILE * self.across + x / TILE].get() {
            Some(Some(tile)) => {
                let lowest = tile[(y % TILE) * TILE + x % TILE].load(Ordering::Relaxed);
                // Con `NO_DUST`, ninguna.
                1u64.checked_shl(u32::from(lowest)).unwrap_or(0)
            }
            _ => 0,
        }
    }
}

/// Acumula las filas de una figura y escribe una vez por píxel seguido.
pub(super) struct Writer<'a> {
    canvas: &'a Canvas,
    layer: &'a Layer,
    x: usize,
    y: usize,
    mask: u64,
}

impl<'a> Writer<'a> {
    pub(super) fn new(canvas: &'a Canvas, layer: &'a Layer) -> Self {
        Self {
            canvas,
            layer,
            x: 0,
            y: 0,
            mask: 0,
        }
    }

    /// Muestras `[i0, i1)` de la fila `j`, ya recortadas al lienzo.
    #[inline(always)]
    pub(super) fn span(&mut self, j: i64, i0: i64, i1: i64) {
        let y = (j / SAMPLES) as usize;
        let shift = (j % SAMPLES) * SAMPLES;
        let mut i = i0;
        while i < i1 {
            let x = (i / SAMPLES) as usize;
            let end = i1.min((i / SAMPLES + 1) * SAMPLES);
            let bits = ((1u64 << (end - i)) - 1) << (shift + i % SAMPLES);
            if x != self.x || y != self.y {
                self.flush();
                self.x = x;
                self.y = y;
            }
            self.mask |= bits;
            i = end;
        }
    }

    #[inline(always)]
    pub(super) fn flush(&mut self) {
        if self.mask != 0 {
            self.layer.or(self.canvas, self.x, self.y, self.mask);
            self.mask = 0;
        }
    }
}

/// Primera muestra cuyo centro está en `lo` o después.
#[inline(always)]
pub(super) fn first_sample(lo: f64) -> i64 {
    (lo - 0.5).ceil() as i64
}

/// Muestra siguiente a la última cuyo centro está en `hi` o antes.
#[inline(always)]
pub(super) fn end_sample(hi: f64) -> i64 {
    ((hi - 0.5).floor() as i64).saturating_add(1)
}

/// Disco de centro y radio en muestras. Uno tan fino que no cubre ningún
/// centro de muestra deja apuntado su píxel, para que no desaparezca.
#[inline(always)]
pub(super) fn disc(canvas: &Canvas, layer: &Layer, clip: SampleRect, c: [f64; 2], r: f64) {
    let rows = first_sample(c[1] - r).max(clip.y0)..end_sample(c[1] + r).min(clip.y1);
    let left = first_sample(c[0] - r).max(clip.x0);
    let right = end_sample(c[0] + r).min(clip.x1);
    if left < right
        && rows.start < rows.end
        && layer.holds(SampleRect {
            x0: left,
            y0: rows.start,
            x1: right,
            y1: rows.end,
        })
    {
        return;
    }
    let mut hit = false;
    let mut writer = Writer::new(canvas, layer);
    for j in rows {
        let dy = j as f64 + 0.5 - c[1];
        let half = (r * r - dy * dy).max(0.0).sqrt();
        let i0 = first_sample(c[0] - half).max(clip.x0);
        let i1 = end_sample(c[0] + half).min(clip.x1);
        if i0 < i1 {
            hit = true;
            writer.span(j, i0, i1);
        }
    }
    writer.flush();
    if !hit && r < MIN_RADIUS {
        dust(canvas, layer, clip, c);
    }
}

/// Tramo de `x` en el que `lo <= k * x + m <= hi`.
fn solve(k: f64, m: f64, lo: f64, hi: f64) -> (f64, f64) {
    if k == 0.0 {
        return if m >= lo && m <= hi {
            (f64::NEG_INFINITY, f64::INFINITY)
        } else {
            (f64::INFINITY, f64::NEG_INFINITY)
        };
    }
    let (a, b) = ((lo - m) / k, (hi - m) / k);
    (a.min(b), a.max(b))
}

/// Segmento de `p` a `q` con extremos redondos y medio grosor `r`, en
/// muestras. La figura es convexa: cada fila es un solo tramo.
pub(super) fn capsule(
    canvas: &Canvas,
    layer: &Layer,
    clip: SampleRect,
    p: [f64; 2],
    q: [f64; 2],
    r: f64,
) {
    let (dx, dy) = (q[0] - p[0], q[1] - p[1]);
    let len = dx.hypot(dy);
    let (ux, uy) = (dx / len, dy / len);
    let top = first_sample(p[1].min(q[1]) - r).max(clip.y0);
    let bottom = end_sample(p[1].max(q[1]) + r).min(clip.y1);
    let left = first_sample(p[0].min(q[0]) - r).max(clip.x0);
    let right = end_sample(p[0].max(q[0]) + r).min(clip.x1);
    if left < right
        && top < bottom
        && layer.holds(SampleRect {
            x0: left,
            y0: top,
            x1: right,
            y1: bottom,
        })
    {
        return;
    }
    let mut hit = false;
    let mut writer = Writer::new(canvas, layer);
    for j in top..bottom {
        let y = j as f64 + 0.5;
        let mut lo = f64::INFINITY;
        let mut hi = f64::NEG_INFINITY;
        for end in [p, q] {
            let d = y - end[1];
            if d.abs() <= r {
                let half = (r * r - d * d).sqrt();
                lo = lo.min(end[0] - half);
                hi = hi.max(end[0] + half);
            }
        }
        // Cuerpo: proyección en [0, len] y distancia al eje hasta r, con
        // x relativa a p.
        let wy = y - p[1];
        let along = solve(ux, wy * uy, 0.0, len);
        let across = solve(-uy, wy * ux, -r, r);
        let (a, b) = (along.0.max(across.0), along.1.min(across.1));
        if a <= b {
            lo = lo.min(p[0] + a);
            hi = hi.max(p[0] + b);
        }
        if lo <= hi {
            let i0 = first_sample(lo).max(clip.x0);
            let i1 = end_sample(hi).min(clip.x1);
            if i0 < i1 {
                hit = true;
                writer.span(j, i0, i1);
            }
        }
    }
    writer.flush();
    if !hit && r < MIN_RADIUS {
        dust(
            canvas,
            layer,
            clip,
            [(p[0] + q[0]) * 0.5, (p[1] + q[1]) * 0.5],
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Muestras del lienzo de 16×16 píxeles que cumplen `inside`.
    fn check(layer: &Layer, inside: impl Fn(f64, f64) -> bool) {
        for j in 0..128 {
            for i in 0..128 {
                let got = layer.coverage(i / 8, j / 8) >> ((j % 8) * 8 + i % 8) & 1 == 1;
                let want = inside(i as f64 + 0.5, j as f64 + 0.5);
                assert_eq!(got, want, "muestra {i},{j}");
            }
        }
    }

    #[test]
    fn a_speck_over_a_solid_box_is_skipped() {
        let canvas = Canvas::new(8, 8);
        let layer = canvas.layer([0.0; 3]);
        disc(&canvas, &layer, canvas.bounds(), [16.0, 16.0], 12.0);
        disc(&canvas, &layer, canvas.bounds(), [16.0, 16.0], 0.6);
        assert!(layer.dust[0].get().is_none(), "sin apunte de polvo");
    }

    /// Las teselas gastadas no pueden depender de qué se pintó antes.
    #[test]
    fn tiles_spent_do_not_depend_on_the_painting_order() {
        let spent = |discs: [([f64; 2], f64); 2]| {
            let canvas = Canvas::new(8, 8);
            let layer = canvas.layer([0.0; 3]);
            for (c, r) in discs {
                disc(&canvas, &layer, canvas.bounds(), c, r);
            }
            canvas.used.load(Ordering::Relaxed)
        };
        // Uno macizo y uno que cae entre cuatro centros sin cubrir ninguno.
        let (big, speck) = (([16.0, 16.0], 12.0), ([16.0, 16.0], 0.6));
        assert_eq!(spent([big, speck]), 1);
        assert_eq!(spent([speck, big]), 1);
    }

    #[test]
    fn disc_and_capsule_cover_exactly_the_samples_inside() {
        let canvas = Canvas::new(16, 16);
        let clip = SampleRect {
            x0: 3,
            y0: 0,
            x1: 100,
            y1: 128,
        };
        let layer = canvas.layer([0.0; 3]);
        disc(&canvas, &layer, clip, [40.3, 50.7], 13.1);
        check(&layer, |x, y| {
            (x - 40.3).powi(2) + (y - 50.7).powi(2) <= 13.1 * 13.1 && (3.0..100.0).contains(&x)
        });
        for (p, q) in [
            ([10.2, 20.1], [90.7, 77.3]),
            ([60.0, 9.0], [60.0, 80.0]),
            ([5.0, 40.2], [120.0, 40.2]),
        ] {
            let layer = canvas.layer([0.0; 3]);
            capsule(&canvas, &layer, clip, p, q, 6.3);
            check(&layer, |x, y| {
                let (dx, dy) = (q[0] - p[0], q[1] - p[1]);
                let t = (((x - p[0]) * dx + (y - p[1]) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
                (x - p[0] - t * dx).hypot(y - p[1] - t * dy) <= 6.3 && (3.0..100.0).contains(&x)
            });
        }
    }

    #[test]
    fn a_box_is_held_only_when_every_sample_is_there() {
        let area = SampleRect {
            x0: 10,
            y0: 17,
            x1: 14,
            y1: 23,
        };
        for missing in 0..=24 {
            let canvas = Canvas::new(16, 16);
            let layer = canvas.layer([0.0; 3]);
            for k in (0..24).filter(|&k| k != missing) {
                let (i, j) = (area.x0 + k % 4, area.y0 + k / 4);
                let bit = 1u64 << (j % SAMPLES * SAMPLES + i % SAMPLES);
                layer.or(&canvas, (i / SAMPLES) as usize, (j / SAMPLES) as usize, bit);
            }
            assert_eq!(layer.holds(area), missing == 24, "falta {missing}");
        }
    }

    #[test]
    fn piled_discs_cover_the_same_as_their_union() {
        let canvas = Canvas::new(16, 16);
        let layer = canvas.layer([0.0; 3]);
        let clip = canvas.bounds();
        // Paso menor que el radio: casi todos caen sobre muestras ya puestas.
        let discs: Vec<([f64; 2], f64)> = (0..900)
            .map(|k| {
                let k = k as f64;
                let center = [30.0 + (k * 7.31) % 41.7, 30.0 + (k * 3.77) % 37.9];
                (center, 1.5 + (k * 0.37) % 4.0)
            })
            .collect();
        for &(c, r) in &discs {
            disc(&canvas, &layer, clip, c, r);
        }
        check(&layer, |x, y| {
            discs
                .iter()
                .any(|&(c, r)| (x - c[0]).powi(2) + (y - c[1]).powi(2) <= r * r)
        });
    }
}
