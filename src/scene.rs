//! Tipos de la página ya entendida, sin lógica de dibujo.

use crate::error::Error;
use crate::filters::Predictor;
use crate::geom::{Matrix, Point, Rect};
use crate::shading::Shading;
use crate::soft_mask::MaskParams;
use crate::source::Source;
use std::ops::Range;
use std::sync::Arc;

mod cut;
pub use cut::Cut;

macro_rules! id_type {
    ($name:ident) => {
        /// Identificador dentro de su vector en `Scene`.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name(pub u32);

        impl $name {
            pub fn index(self) -> usize {
                self.0 as usize
            }
        }

        impl From<u32> for $name {
            fn from(v: u32) -> Self {
                Self(v)
            }
        }
    };
}

id_type!(NodeId);
id_type!(PathId);
id_type!(StateId);
id_type!(ClipId);
id_type!(ShadingId);
id_type!(ImageId);
id_type!(StrokeId);
id_type!(GlyphId);
id_type!(MatrixId);
id_type!(PaintId);
id_type!(TilingId);
id_type!(RunId);

pub(crate) const VERB_MOVE: u8 = 0;
pub(crate) const VERB_LINE: u8 = 1;
pub(crate) const VERB_CUBIC: u8 = 2;
pub(crate) const VERB_CLOSE: u8 = 3;

const POINTS_CUBIC: usize = 3;

/// Elemento de un trazado ya construido.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Segment {
    Move(Point),
    Line(Point),
    Cubic(Point, Point, Point),
    Close,
}

/// Trazado único en dos vectores compactos: verbos y puntos.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PathData {
    pub(crate) verbs: Vec<u8>,
    pub(crate) points: Vec<Point>,
}

impl PathData {
    pub fn is_empty(&self) -> bool {
        self.verbs.is_empty()
    }

    /// Itera los segmentos en orden.
    pub fn segments(&self) -> Segments<'_> {
        Segments {
            verbs: &self.verbs,
            points: &self.points,
            vi: 0,
            pi: 0,
        }
    }

    /// Caja envolvente de todos los puntos y puntos de control.
    pub fn bbox(&self) -> Option<Rect> {
        bbox_points(&self.points)
    }

    /// Vista prestada del trazado sin copiarlo.
    pub(crate) fn path_ref(&self) -> PathRef<'_> {
        PathRef {
            verbs: &self.verbs,
            points: &self.points,
        }
    }
}

/// Constructor de un trazado.
#[derive(Debug, Clone, Default)]
pub struct PathBuilder {
    pub(crate) verbs: Vec<u8>,
    pub(crate) points: Vec<Point>,
}

impl PathBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn move_to(&mut self, p: Point) {
        self.verbs.push(VERB_MOVE);
        self.points.push(p);
    }

    pub fn line_to(&mut self, p: Point) {
        self.verbs.push(VERB_LINE);
        self.points.push(p);
    }

    pub fn cubic_to(&mut self, c1: Point, c2: Point, p: Point) {
        self.verbs.push(VERB_CUBIC);
        self.points.extend_from_slice(&[c1, c2, p]);
    }

    /// Curva de un contenido de página. Una Bézier que solo recorre su cuerda
    /// es ese segmento (ISO 32000, 8.5.3.2): se guarda como línea para que los
    /// reconocedores vean los rectángulos y polígonos que hay detrás.
    ///
    /// Sin punto anterior a la vista (principio de un trozo o tras `h`) se deja
    /// como curva; las costuras entre trozos las repasa `append_path`.
    pub(crate) fn curve_to(&mut self, c1: Point, c2: Point, p: Point) {
        match (self.verbs.last(), self.points.last()) {
            (Some(&v), Some(&from)) if v != VERB_CLOSE && is_segment(from, c1, c2, p) => {
                self.line_to(p)
            }
            _ => self.cubic_to(c1, c2, p),
        }
    }

    pub fn close(&mut self) {
        if !self.verbs.is_empty() && self.verbs.last() != Some(&VERB_CLOSE) {
            self.verbs.push(VERB_CLOSE);
        }
    }

    /// Añade el rectángulo como `move`, tres `line` y `close`.
    pub fn rect(&mut self, r: Rect) {
        self.move_to(Point::new(r.x0(), r.y0()));
        self.line_to(Point::new(r.x1(), r.y0()));
        self.line_to(Point::new(r.x1(), r.y1()));
        self.line_to(Point::new(r.x0(), r.y1()));
        self.close();
    }

    pub fn finish(self) -> PathData {
        PathData {
            verbs: self.verbs,
            points: self.points,
        }
    }
}

/// Si los dos controles caen sobre la cuerda, en orden, la curva la recorre
/// sin retroceder.
fn is_segment(from: Point, c1: Point, c2: Point, to: Point) -> bool {
    let (dx, dy) = (to.x - from.x, to.y - from.y);
    let len2 = dx * dx + dy * dy;
    // Posición del control a lo largo de la cuerda, si está en su recta.
    let along = |c: Point| {
        if c.x == from.x && c.y == from.y {
            return Some(0.0);
        }
        if c.x == to.x && c.y == to.y {
            return Some(len2);
        }
        let (cx, cy) = (c.x - from.x, c.y - from.y);
        (cx * dy == cy * dx).then_some(cx * dx + cy * dy)
    };
    match (along(c1), along(c2)) {
        (Some(a), Some(b)) if len2 > 0.0 => 0.0 <= a && a <= b && b <= len2,
        // Cuerda nula: solo el punto repetido.
        (Some(_), Some(_)) => c1 == from && c2 == from,
        _ => false,
    }
}

/// Une a un trazado abierto lo leído después. Si la costura es una curva, que
/// se leyó sin conocer su punto inicial, se normaliza ahora: el resultado no
/// depende de por dónde se cortó el contenido.
pub(crate) fn append_path(
    verbs: &mut Vec<u8>,
    points: &mut Vec<Point>,
    next_verbs: &[u8],
    next_points: &[Point],
) {
    let (verbs_start, start) = (verbs.len(), points.len());
    let first_is_cubic = next_verbs.first() == Some(&VERB_CUBIC);
    // Un primer control sin número es el punto actual, que aquí ya se conoce.
    let inherited = first_is_cubic && next_points.first().is_some_and(|c| c.x.is_nan());
    let seam = match (verbs.last(), points.last(), next_points) {
        (Some(&v), Some(&from), [c1, c2, to, ..])
            if v != VERB_CLOSE
                && first_is_cubic
                && is_segment(from, if inherited { from } else { *c1 }, *c2, *to) =>
        {
            Some(*to)
        }
        _ => None,
    };
    match seam {
        Some(to) => {
            verbs.push(VERB_LINE);
            points.push(to);
            verbs.extend_from_slice(&next_verbs[1..]);
            points.extend_from_slice(&next_points[POINTS_CUBIC..]);
        }
        None => {
            verbs.extend_from_slice(next_verbs);
            points.extend_from_slice(next_points);
            if inherited {
                points[start] = current_point(&verbs[..verbs_start], &points[..start]);
            }
        }
    }
}

/// Punto actual tras un trazado no vacío: el último, o el inicio del
/// subtrazado si acaba cerrado.
fn current_point(verbs: &[u8], points: &[Point]) -> Point {
    let last = points
        .last()
        .copied()
        .unwrap_or(Point::new(f64::NAN, f64::NAN));
    if verbs.last() != Some(&VERB_CLOSE) {
        return last;
    }
    let mut end = points.len();
    for &verb in verbs.iter().rev() {
        match verb {
            VERB_MOVE => return points.get(end.wrapping_sub(1)).copied().unwrap_or(last),
            VERB_LINE => end = end.saturating_sub(1),
            VERB_CUBIC => end = end.saturating_sub(POINTS_CUBIC),
            _ => {}
        }
    }
    last
}

/// Todos los trazados de una escena en dos vectores compactos.
#[derive(Debug, Clone, Default)]
pub struct PathStore {
    pub(crate) verbs: Vec<u8>,
    pub(crate) points: Vec<Point>,
    pub(crate) spans: Vec<PathSpan>,
}

#[derive(Debug, Clone)]
pub(crate) struct PathSpan {
    pub(crate) verbs: Range<usize>,
    pub(crate) points: Range<usize>,
}

impl PathStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Añade un trazado y devuelve su identificador.
    pub fn add(&mut self, path: PathData) -> PathId {
        self.add_slice(&path.verbs, &path.points)
    }

    /// Añade un trazado copiando sus vectores, que quedan libres para reusar.
    pub(crate) fn add_slice(&mut self, verbs: &[u8], points: &[Point]) -> PathId {
        let verb_start = self.verbs.len();
        let point_start = self.points.len();
        self.verbs.extend_from_slice(verbs);
        self.points.extend_from_slice(points);
        let span = PathSpan {
            verbs: verb_start..self.verbs.len(),
            points: point_start..self.points.len(),
        };
        self.spans.push(span);
        PathId((self.spans.len() - 1) as u32)
    }

    /// Devuelve el trazado con ese identificador, si existe.
    pub fn get(&self, id: PathId) -> Option<PathRef<'_>> {
        let span = self.spans.get(id.index())?;
        Some(PathRef {
            verbs: &self.verbs[span.verbs.clone()],
            points: &self.points[span.points.clone()],
        })
    }

    pub fn len(&self) -> usize {
        self.spans.len()
    }

    pub fn is_empty(&self) -> bool {
        self.spans.is_empty()
    }
}

/// Vista prestada de un trazado dentro de `PathStore`.
#[derive(Debug, Clone, Copy)]
pub struct PathRef<'a> {
    pub(crate) verbs: &'a [u8],
    pub(crate) points: &'a [Point],
}

impl<'a> PathRef<'a> {
    /// Número de puntos del trazado.
    pub fn point_count(&self) -> usize {
        self.points.len()
    }

    pub fn segments(&self) -> Segments<'a> {
        Segments {
            verbs: self.verbs,
            points: self.points,
            vi: 0,
            pi: 0,
        }
    }

    /// Caja envolvente de todos los puntos y puntos de control.
    pub fn bbox(&self) -> Option<Rect> {
        bbox_points(self.points)
    }
}

fn bbox_points(points: &[Point]) -> Option<Rect> {
    let first = points.first()?;
    let mut min_x = first.x;
    let mut min_y = first.y;
    let mut max_x = first.x;
    let mut max_y = first.y;
    for p in &points[1..] {
        min_x = min_x.min(p.x);
        min_y = min_y.min(p.y);
        max_x = max_x.max(p.x);
        max_y = max_y.max(p.y);
    }
    Some(Rect::new(min_x, min_y, max_x, max_y))
}

/// Iterador de segmentos de un trazado.
pub struct Segments<'a> {
    verbs: &'a [u8],
    points: &'a [Point],
    vi: usize,
    pi: usize,
}

impl Iterator for Segments<'_> {
    type Item = Segment;

    fn next(&mut self) -> Option<Segment> {
        let verb = *self.verbs.get(self.vi)?;
        self.vi += 1;
        match verb {
            VERB_MOVE => {
                let p = *self.points.get(self.pi)?;
                self.pi += 1;
                Some(Segment::Move(p))
            }
            VERB_LINE => {
                let p = *self.points.get(self.pi)?;
                self.pi += 1;
                Some(Segment::Line(p))
            }
            VERB_CUBIC => {
                let c1 = *self.points.get(self.pi)?;
                let c2 = *self.points.get(self.pi + 1)?;
                let p = *self.points.get(self.pi + 2)?;
                self.pi += POINTS_CUBIC;
                Some(Segment::Cubic(c1, c2, p))
            }
            VERB_CLOSE => Some(Segment::Close),
            _ => None,
        }
    }
}

/// Modo de relleno de un trazado.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FillRule {
    #[default]
    NonZero,
    EvenOdd,
}

/// Extremo de una línea.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LineCap {
    #[default]
    Butt,
    Round,
    Square,
}

/// Unión entre dos segmentos.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LineJoin {
    #[default]
    Miter,
    Round,
    Bevel,
}

/// Modo de mezcla del PDF.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Blend {
    #[default]
    Normal,
    Multiply,
    Screen,
    Overlay,
    Darken,
    Lighten,
    ColorDodge,
    ColorBurn,
    HardLight,
    SoftLight,
    Difference,
    Exclusion,
    Hue,
    Saturation,
    Color,
    Luminosity,
}

/// Estilo de trazo.
#[derive(Debug, Clone, PartialEq)]
pub struct StrokeStyle {
    pub width: f64,
    pub cap: LineCap,
    pub join: LineJoin,
    pub miter_limit: f64,
    pub dash: Vec<f64>,
    pub dash_phase: f64,
}

/// Grupo de transparencia.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Group {
    pub isolated: bool,
    pub knockout: bool,
}

/// Patrón de mosaico en la tabla de la escena.
#[derive(Debug, Clone, PartialEq)]
pub struct Tiling {
    pub cell: NodeId,
    pub to_node: Matrix,
    pub bbox: Rect,
    pub x_step: f64,
    pub y_step: f64,
}

/// Forma de pintar.
#[derive(Debug, Clone, PartialEq)]
pub enum Paint {
    Rgb([f32; 3]),
    Tiling(TilingId),
    /// El sitio de una pieza omitida; se decide al acabar la escena.
    Mark,
}

/// Serie de glifos: una por cada `Tj`, `TJ`, `'` o `"`.
///
/// `to_node` lleva del espacio del contorno del glifo al nodo. Ese espacio de
/// entrada está en unidades de em, con el eje x a lo largo de la línea de base
/// del texto. Cada `RunGlyph.x` es la coordenada horizontal en ese mismo
/// espacio (unidades de em, desde el origen de la serie), de modo que el glifo
/// se dibuja aplicando `to_node` al contorno desplazado a `(gx + x, gy)`.
#[derive(Debug, Clone, PartialEq)]
pub struct GlyphRun {
    pub to_node: Matrix,
    pub paint: PaintId,
    pub glyphs: Range<u32>,
}

/// Glifo dentro de una serie.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RunGlyph {
    pub glyph: GlyphId,
    pub x: f32,
}

const _: () = assert!(std::mem::size_of::<Op>() <= 24);
const _: () = assert!(std::mem::size_of::<RunGlyph>() == 8);

/// Operación de un nodo.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Op {
    Fill {
        path: PathId,
        to_node: MatrixId,
        rule: FillRule,
        paint: PaintId,
        state: StateId,
    },
    Stroke {
        path: PathId,
        to_node: MatrixId,
        style: StrokeId,
        paint: PaintId,
        state: StateId,
    },
    Shade {
        shading: ShadingId,
        to_node: MatrixId,
        state: StateId,
    },
    /// Pinta una imagen sobre el cuadrado unidad en coordenadas de la imagen.
    ///
    /// La primera fila de la imagen está arriba, junto a `y = 1` (ISO 32000,
    /// 8.9.5), de modo que un punto `(x, y)` del cuadrado unidad toma la fila
    /// `floor((1 - y) * alto)` y la columna `floor(x * ancho)`.
    Image {
        image: ImageId,
        to_node: MatrixId,
        state: StateId,
    },
    Glyphs {
        run: RunId,
        state: StateId,
    },
    Child {
        node: NodeId,
        to_node: MatrixId,
        state: StateId,
    },
}

/// Nodo del grafo de la escena.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Node {
    pub bbox: Option<Rect>,
    pub group: Option<Group>,
    pub ops: Vec<Op>,
}

/// Estado gráfico persistente.
#[derive(Debug, Clone, PartialEq)]
pub struct State {
    pub clip: Option<ClipId>,
    pub blend: Blend,
    pub fill_alpha: f32,
    pub stroke_alpha: f32,
    pub soft_mask: Option<SoftMask>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            clip: None,
            blend: Blend::Normal,
            fill_alpha: 1.0,
            stroke_alpha: 1.0,
            soft_mask: None,
        }
    }
}

/// Pila de recortes: cada uno apunta al anterior.
#[derive(Debug, Clone, PartialEq)]
pub struct Clip {
    pub parent: Option<ClipId>,
    pub path: PathId,
    pub to_node: Matrix,
    pub rule: FillRule,
}

/// Máscara de suavizado.
#[derive(Debug, Clone, PartialEq)]
pub struct SoftMask {
    pub node: NodeId,
    pub to_node: Matrix,
    /// `None`: luminosidad sobre negro y sin función de transferencia.
    pub params: Option<Arc<MaskParams>>,
}

impl SoftMask {
    /// La máscara vale 0 en todas partes: su matriz aplasta el grupo y fuera
    /// de él no queda nada.
    pub fn is_blank(&self) -> bool {
        self.params.is_none() && self.to_node.invert().is_none()
    }
}

/// Datos de una imagen: RGB ya decodificado o un rango Flate del archivo.
#[derive(Clone)]
pub enum ImageData {
    Rgb(Arc<[u8]>),
    Flate {
        source: Source,
        range: Range<usize>,
        /// El predictor que hay que deshacer tras inflar.
        predictor: Option<Predictor>,
        /// Puesta si al dibujarla no llega entera.
        cut: Cut,
    },
    /// Todavía sin leer: la construcción de la escena la sustituye al acabar.
    Pending(Arc<crate::content::deferred::PendingImage>),
    /// RGB ya decodificado con la máscara propia de la imagen.
    Masked {
        rgb: Arc<[u8]>,
        alpha: ImageAlpha,
    },
}

/// Alfa propio de una imagen (`/SMask` o `/Mask`): un plano de 8 bits que
/// cubre el mismo cuadrado unidad, con su propio tamaño.
#[derive(Clone)]
pub struct ImageAlpha {
    pub width: u32,
    pub height: u32,
    pub interpolate: bool,
    /// Viene de `/SMask`, que sustituye a la máscara del estado.
    pub replaces_soft_mask: bool,
    /// `width * height` bytes, de arriba abajo.
    pub data: Arc<[u8]>,
    /// El mismo plano promediado a menos tamaño, cuando alguien lo pide.
    pub levels: AlphaLevels,
}

/// Los niveles de un `ImageAlpha`, compartidos entre sus copias.
pub type AlphaLevels = Arc<std::sync::OnceLock<Vec<ImageAlpha>>>;

impl ImageAlpha {
    /// Muestra más cercana al punto `(x, y)` del cuadrado unidad.
    pub(crate) fn at(&self, x: f64, y: f64) -> f32 {
        let (width, height) = (self.width as usize, self.height as usize);
        let col = ((x * width as f64) as usize).min(width.saturating_sub(1));
        let row = (((1.0 - y) * height as f64) as usize).min(height.saturating_sub(1));
        self.data
            .get(row * width + col)
            .map_or(0.0, |&v| f32::from(v) / 255.0)
    }
}

/// Imagen de la escena, siempre RGB de 8 bits por canal.
#[derive(Clone)]
pub struct ImageSource {
    pub width: u32,
    pub height: u32,
    pub interpolate: bool,
    pub data: ImageData,
}

impl ImageSource {
    /// Las muestras RGB en memoria y el alfa propio, si lo hay.
    pub(crate) fn decoded(&self) -> Result<(&[u8], Option<&ImageAlpha>), Error> {
        let (rgb, alpha) = match &self.data {
            ImageData::Rgb(rgb) => (rgb, None),
            ImageData::Masked { rgb, alpha } => (rgb, Some(alpha)),
            ImageData::Flate { .. } | ImageData::Pending(_) => {
                return Err(Error::Unsupported("imagen con datos Flate".into()));
            }
        };
        let needed = (self.width as usize)
            .checked_mul(self.height as usize)
            .and_then(|n| n.checked_mul(3))
            .ok_or_else(|| Error::Invalid("dimensiones de imagen desbordadas".into()))?;
        if rgb.len() < needed {
            return Err(Error::Invalid("datos de imagen incompletos".into()));
        }
        Ok((rgb, alpha))
    }
}

/// Grafo sin ciclos que describe una página.
#[derive(Clone)]
pub struct Scene {
    pub root: NodeId,
    pub nodes: Vec<Node>,
    pub paths: PathStore,
    pub states: Vec<State>,
    pub clips: Vec<Clip>,
    pub shadings: Vec<Shading>,
    pub images: Vec<ImageSource>,
    pub strokes: Vec<StrokeStyle>,
    pub matrices: Vec<Matrix>,
    pub paints: Vec<Paint>,
    pub tilings: Vec<Tiling>,
    pub runs: Vec<GlyphRun>,
    pub glyphs: Vec<RunGlyph>,
    /// Algún `/ExtGState` puso `/AIS true`: el alfa y las máscaras son forma.
    /// Solo se distingue de la opacidad dentro de un grupo knockout.
    pub alpha_is_shape: bool,
    /// Texto que no se pudo dibujar al construirla.
    pub lost_text: LostText,
    /// Piezas de un fichero dañado que se han omitido al construirla.
    pub skipped: u32,
}

/// Fuentes que se nombran en un aviso como mucho, y bytes de cada nombre.
const MAX_WARNED_FONTS: usize = 8;
const MAX_WARNED_NAME: usize = 64;

/// Caracteres que se dejaron en hueco por no haber con qué dibujarlos.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LostText {
    pub chars: u64,
    pub fonts: std::collections::BTreeSet<String>,
}

impl LostText {
    /// Cuenta un carácter de la fuente `name`, que viene del fichero.
    pub fn add(&mut self, name: &[u8]) {
        self.chars = self.chars.saturating_add(1);
        let name = &name[..name.len().min(MAX_WARNED_NAME)];
        let name = String::from_utf8_lossy(name);
        // Sin caracteres de control: el aviso acaba en una terminal.
        let mut name: String = name.chars().filter(|c| !c.is_control()).collect();
        if name.is_empty() {
            name.push_str("sin nombre");
        }
        if self.fonts.len() < MAX_WARNED_FONTS {
            self.fonts.insert(name);
        }
    }

    pub fn merge(&mut self, other: &mut Self) {
        self.chars = self.chars.saturating_add(other.chars);
        other.chars = 0;
        self.fonts.append(&mut other.fonts);
        while self.fonts.len() > MAX_WARNED_FONTS {
            self.fonts.pop_last();
        }
    }
}

impl Default for Scene {
    fn default() -> Self {
        Self::new()
    }
}

impl Scene {
    /// Escena vacía con un nodo raíz sin operaciones.
    pub fn new() -> Self {
        Self {
            root: NodeId(0),
            nodes: vec![Node::default()],
            paths: PathStore::new(),
            states: Vec::new(),
            clips: Vec::new(),
            shadings: Vec::new(),
            images: Vec::new(),
            strokes: Vec::new(),
            matrices: vec![Matrix::identity()],
            paints: Vec::new(),
            tilings: Vec::new(),
            runs: Vec::new(),
            glyphs: Vec::new(),
            alpha_is_shape: false,
            lost_text: LostText::default(),
            skipped: 0,
        }
    }

    /// Lo que la página no ha podido dibujar tal cual, para quien la muestre.
    pub fn warnings(&self) -> Vec<String> {
        let mut out = Vec::new();
        // Con lo que se ha cortado al dibujar, si ya se ha dibujado.
        let cut = self
            .images
            .iter()
            .filter(|image| matches!(&image.data, ImageData::Flate { cut, .. } if cut.is_set()));
        let skipped = self.skipped.saturating_add(cut.count() as u32);
        if skipped > 0 {
            out.push(format!(
                "contenido dañado: {} sin dibujar",
                match skipped {
                    1 => "1 pieza".into(),
                    n => format!("{n} piezas"),
                }
            ));
        }
        let lost = &self.lost_text;
        if lost.chars == 0 {
            return out;
        }
        let fonts: Vec<&str> = lost.fonts.iter().map(String::as_str).collect();
        let what = if lost.chars == 1 {
            "carácter"
        } else {
            "caracteres"
        };
        out.push(format!(
            "{} {what} sin letra que dibujar: fuentes {}",
            lost.chars,
            fonts.join(", ")
        ));
        out
    }

    pub fn add_node(&mut self, node: Node) -> NodeId {
        let id = NodeId(self.nodes.len() as u32);
        self.nodes.push(node);
        id
    }

    pub fn add_path(&mut self, path: PathData) -> PathId {
        self.paths.add(path)
    }

    pub(crate) fn add_path_slice(&mut self, verbs: &[u8], points: &[Point]) -> PathId {
        self.paths.add_slice(verbs, points)
    }

    pub fn add_state(&mut self, state: State) -> StateId {
        let id = StateId(self.states.len() as u32);
        self.states.push(state);
        id
    }

    pub fn add_clip(&mut self, clip: Clip) -> ClipId {
        let id = ClipId(self.clips.len() as u32);
        self.clips.push(clip);
        id
    }

    pub fn add_shading(&mut self, shading: Shading) -> ShadingId {
        let id = ShadingId(self.shadings.len() as u32);
        self.shadings.push(shading);
        id
    }

    pub fn add_image(&mut self, image: ImageSource) -> ImageId {
        let id = ImageId(self.images.len() as u32);
        self.images.push(image);
        id
    }

    pub fn add_stroke(&mut self, style: StrokeStyle) -> StrokeId {
        let id = StrokeId(self.strokes.len() as u32);
        self.strokes.push(style);
        id
    }

    pub fn add_matrix(&mut self, matrix: Matrix) -> MatrixId {
        let id = MatrixId(self.matrices.len() as u32);
        self.matrices.push(matrix);
        id
    }

    pub fn add_paint(&mut self, paint: Paint) -> PaintId {
        let id = PaintId(self.paints.len() as u32);
        self.paints.push(paint);
        id
    }

    pub fn add_tiling(&mut self, tiling: Tiling) -> TilingId {
        let id = TilingId(self.tilings.len() as u32);
        self.tilings.push(tiling);
        id
    }

    pub fn add_run(&mut self, run: GlyphRun) -> RunId {
        let id = RunId(self.runs.len() as u32);
        self.runs.push(run);
        id
    }

    /// Comprueba que todos los identificadores existen, que los rangos de las
    /// series y las tablas nuevas son válidos, y que no hay ciclos en el grafo
    /// de nodos ni en la cadena de recortes. No usa recursión.
    pub fn validate(&self) -> Result<(), Error> {
        if self.nodes.is_empty() {
            return Err(Error::Invalid("la escena no tiene nodo raíz".into()));
        }
        self.check_id(self.root, self.nodes.len(), "raíz")?;
        let knockout = |node: &Node| node.group.is_some_and(|group| group.knockout);
        if self.alpha_is_shape && self.nodes.iter().any(knockout) {
            return Err(Error::Unsupported("AIS con un grupo knockout".into()));
        }
        if self.matrices.first() != Some(&Matrix::identity()) {
            return Err(Error::Invalid(
                "la tabla de matrices no empieza por la identidad".into(),
            ));
        }
        for paint in &self.paints {
            if let Paint::Tiling(tiling) = paint {
                self.check_id(*tiling, self.tilings.len(), "mosaico")?;
            }
        }
        for tiling in &self.tilings {
            self.check_id(tiling.cell, self.nodes.len(), "celda de patrón")?;
        }
        for (ri, run) in self.runs.iter().enumerate() {
            self.check_id(run.paint, self.paints.len(), "pintura de serie")?;
            let start = run.glyphs.start as usize;
            let end = run.glyphs.end as usize;
            if start > end || end > self.glyphs.len() {
                return Err(Error::Invalid(format!(
                    "rango de glifos de la serie {ri} fuera de la tabla"
                )));
            }
        }
        for state in &self.states {
            if let Some(clip) = state.clip {
                self.check_id(clip, self.clips.len(), "recorte")?;
            }
            if let Some(mask) = &state.soft_mask {
                self.check_id(mask.node, self.nodes.len(), "nodo de máscara")?;
            }
        }

        let threads = crate::pool::thread_count();
        let mut edges: Vec<Vec<usize>> = vec![Vec::new(); self.nodes.len()];
        for (ni, node) in self.nodes.iter().enumerate() {
            if threads > 1 && node.ops.len() >= 50_000 {
                let mut collected: Vec<Result<Vec<usize>, Error>> = Vec::new();
                let chunk_len = node.ops.len().div_ceil(threads);
                std::thread::scope(|scope| {
                    let mut handles = Vec::new();
                    for slice in node.ops.chunks(chunk_len) {
                        handles.push(scope.spawn(move || self.validate_ops_slice(slice)));
                    }
                    for handle in handles {
                        match handle.join() {
                            Ok(result) => collected.push(result),
                            Err(payload) => std::panic::resume_unwind(payload),
                        }
                    }
                });
                for result in collected {
                    edges[ni].extend(result?);
                }
            } else {
                edges[ni].extend(self.validate_ops_slice(&node.ops)?);
            }
        }
        check_cycles(&edges, "ciclo en el grafo de nodos")?;

        for clip in &self.clips {
            self.check_id(clip.path, self.paths.len(), "trazado de recorte")?;
            if let Some(parent) = clip.parent {
                self.check_id(parent, self.clips.len(), "recorte padre")?;
            }
        }
        check_clip_cycles(&self.clips)?;
        Ok(())
    }

    fn check_id<T>(&self, id: T, len: usize, name: &str) -> Result<(), Error>
    where
        T: IdIndex,
    {
        if id.index() >= len {
            return Err(Error::Invalid(format!(
                "el identificador de {name} {} no existe",
                id.index()
            )));
        }
        Ok(())
    }

    fn validate_ops_slice(&self, ops: &[Op]) -> Result<Vec<usize>, Error> {
        let mut edges = Vec::new();
        for op in ops {
            match op {
                Op::Fill {
                    path,
                    to_node,
                    paint,
                    state,
                    ..
                } => {
                    self.check_id(*path, self.paths.len(), "trazado")?;
                    self.check_id(*to_node, self.matrices.len(), "matriz")?;
                    self.check_id(*state, self.states.len(), "estado")?;
                    self.collect_paint_edge(*paint, &mut edges)?;
                    self.collect_state_edge(*state, &mut edges)?;
                }
                Op::Stroke {
                    path,
                    to_node,
                    style,
                    paint,
                    state,
                    ..
                } => {
                    self.check_id(*path, self.paths.len(), "trazado")?;
                    self.check_id(*to_node, self.matrices.len(), "matriz")?;
                    self.check_id(*style, self.strokes.len(), "estilo de trazo")?;
                    self.check_id(*state, self.states.len(), "estado")?;
                    self.collect_paint_edge(*paint, &mut edges)?;
                    self.collect_state_edge(*state, &mut edges)?;
                }
                Op::Shade {
                    shading,
                    to_node,
                    state,
                } => {
                    self.check_id(*shading, self.shadings.len(), "sombreado")?;
                    self.check_id(*to_node, self.matrices.len(), "matriz")?;
                    self.check_id(*state, self.states.len(), "estado")?;
                    self.collect_state_edge(*state, &mut edges)?;
                }
                Op::Image {
                    image,
                    to_node,
                    state,
                } => {
                    self.check_id(*image, self.images.len(), "imagen")?;
                    self.check_id(*to_node, self.matrices.len(), "matriz")?;
                    self.check_id(*state, self.states.len(), "estado")?;
                    self.collect_state_edge(*state, &mut edges)?;
                }
                Op::Glyphs { run, state } => {
                    self.check_id(*run, self.runs.len(), "serie de glifos")?;
                    self.check_id(*state, self.states.len(), "estado")?;
                    let paint = self.runs[run.index()].paint;
                    self.collect_paint_edge(paint, &mut edges)?;
                    self.collect_state_edge(*state, &mut edges)?;
                }
                Op::Child {
                    node,
                    to_node,
                    state,
                } => {
                    self.check_id(*node, self.nodes.len(), "nodo hijo")?;
                    self.check_id(*to_node, self.matrices.len(), "matriz")?;
                    self.check_id(*state, self.states.len(), "estado")?;
                    edges.push(node.index());
                    self.collect_state_edge(*state, &mut edges)?;
                }
            }
        }
        Ok(edges)
    }

    fn collect_paint_edge(&self, paint: PaintId, edges: &mut Vec<usize>) -> Result<(), Error> {
        self.check_id(paint, self.paints.len(), "pintura")?;
        if let Paint::Tiling(tiling) = &self.paints[paint.index()] {
            self.check_id(*tiling, self.tilings.len(), "mosaico")?;
            let cell = self.tilings[tiling.index()].cell;
            self.check_id(cell, self.nodes.len(), "celda de patrón")?;
            edges.push(cell.index());
        }
        Ok(())
    }

    fn collect_state_edge(&self, state: StateId, edges: &mut Vec<usize>) -> Result<(), Error> {
        if let Some(mask) = &self.states[state.index()].soft_mask {
            self.check_id(mask.node, self.nodes.len(), "nodo de máscara")?;
            edges.push(mask.node.index());
        }
        Ok(())
    }
}

trait IdIndex {
    fn index(&self) -> usize;
}

macro_rules! impl_id_index {
    ($($name:ident),*) => {
        $(impl IdIndex for $name {
            fn index(&self) -> usize {
                self.0 as usize
            }
        })*
    };
}

impl_id_index!(
    NodeId, PathId, StateId, ClipId, ShadingId, ImageId, StrokeId, GlyphId, MatrixId, PaintId,
    TilingId, RunId
);

fn check_cycles(edges: &[Vec<usize>], message: &str) -> Result<(), Error> {
    let mut color = vec![0u8; edges.len()];
    for start in 0..edges.len() {
        if color[start] != 0 {
            continue;
        }
        color[start] = 1;
        let mut stack: Vec<(usize, usize)> = vec![(start, 0)];
        while let Some((u, next)) = stack.last_mut() {
            if *next < edges[*u].len() {
                let v = edges[*u][*next];
                *next += 1;
                match color[v] {
                    0 => {
                        color[v] = 1;
                        stack.push((v, 0));
                    }
                    1 => return Err(Error::Invalid(message.into())),
                    _ => {}
                }
            } else {
                color[*u] = 2;
                stack.pop();
            }
        }
    }
    Ok(())
}

fn check_clip_cycles(clips: &[Clip]) -> Result<(), Error> {
    let mut color = vec![0u8; clips.len()];
    for start in 0..clips.len() {
        if color[start] != 0 {
            continue;
        }
        let mut path = Vec::new();
        let mut current = Some(start);
        while let Some(i) = current {
            match color[i] {
                0 => {
                    color[i] = 1;
                    path.push(i);
                    current = clips[i].parent.map(|p| p.index());
                }
                1 => return Err(Error::Invalid("ciclo en los recortes".into())),
                _ => break,
            }
        }
        for i in path {
            color[i] = 2;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn point(x: f64, y: f64) -> Point {
        Point::new(x, y)
    }

    fn curve(c1: Point, c2: Point, to: Point) -> Segment {
        let mut b = PathBuilder::new();
        b.move_to(point(1.0, 1.0));
        b.curve_to(c1, c2, to);
        b.finish().segments().nth(1).unwrap()
    }

    #[test]
    fn straight_curves_become_lines() {
        let (from, to) = (point(1.0, 1.0), point(5.0, 3.0));
        let (third, half) = (point(2.0, 1.5), point(3.0, 2.0));
        for (c1, c2) in [
            (from, to),
            (from, from),
            (to, to),
            (third, half),
            (half, half),
        ] {
            assert_eq!(curve(c1, c2, to), Segment::Line(to), "{c1:?} {c2:?}");
        }
        // Fuera de la cuerda, más allá de un extremo o en orden contrario.
        let (off, past) = (point(3.0, 2.5), point(7.0, 4.0));
        let before = point(-1.0, 0.0);
        for (c1, c2) in [
            (off, to),
            (from, off),
            (from, past),
            (before, to),
            (half, third),
        ] {
            assert_eq!(
                curve(c1, c2, to),
                Segment::Cubic(c1, c2, to),
                "{c1:?} {c2:?}"
            );
        }
        assert_eq!(curve(from, from, from), Segment::Line(from));
        assert_eq!(curve(off, from, from), Segment::Cubic(off, from, from));
    }

    #[test]
    fn appended_curve_learns_its_start() {
        let unknown = point(f64::NAN, f64::NAN);
        let (a, b, c) = (point(0.0, 0.0), point(4.0, 0.0), point(4.0, 4.0));
        let join = |prior: &dyn Fn(&mut PathBuilder), c1: Point, c2: Point| {
            let mut head = PathBuilder::new();
            prior(&mut head);
            let (mut verbs, mut points) = (head.verbs, head.points);
            append_path(&mut verbs, &mut points, &[VERB_CUBIC], &[c1, c2, c]);
            let data = PathData { verbs, points };
            data.segments().last().unwrap()
        };
        let open = |h: &mut PathBuilder| {
            h.move_to(a);
            h.line_to(b);
        };
        assert_eq!(join(&open, unknown, c), Segment::Line(c));
        assert_eq!(join(&open, b, c), Segment::Line(c));
        let off = point(9.0, 9.0);
        assert_eq!(join(&open, unknown, off), Segment::Cubic(b, off, c));
        // Tras cerrar, el punto actual es el inicio del subtrazado.
        let closed = |h: &mut PathBuilder| {
            open(h);
            h.close();
        };
        assert_eq!(join(&closed, unknown, c), Segment::Cubic(a, c, c));
    }

    #[test]
    fn builder_and_segments() {
        let mut b = PathBuilder::new();
        b.move_to(point(1.0, 2.0));
        b.line_to(point(3.0, 4.0));
        b.cubic_to(point(5.0, 6.0), point(7.0, 8.0), point(9.0, 10.0));
        b.close();
        let data = b.finish();
        let segs: Vec<Segment> = data.segments().collect();
        assert_eq!(
            segs,
            vec![
                Segment::Move(point(1.0, 2.0)),
                Segment::Line(point(3.0, 4.0)),
                Segment::Cubic(point(5.0, 6.0), point(7.0, 8.0), point(9.0, 10.0)),
                Segment::Close,
            ]
        );
        assert_eq!(data.bbox(), Some(Rect::new(1.0, 2.0, 9.0, 10.0)));
    }

    #[test]
    fn rect_and_store() {
        let mut b = PathBuilder::new();
        b.rect(Rect::new(10.0, 20.0, 0.0, 5.0));
        let mut store = PathStore::new();
        let id = store.add(b.finish());
        assert_eq!(store.len(), 1);
        let p = store.get(id).unwrap();
        assert_eq!(p.segments().count(), 5);
        assert_eq!(p.bbox(), Some(Rect::new(0.0, 5.0, 10.0, 20.0)));
        assert!(store.get(PathId(9)).is_none());
        let mut empty = PathBuilder::new();
        empty.close();
        assert!(empty.finish().is_empty());
    }

    fn scene_with_fill() -> Scene {
        let mut scene = Scene::new();
        let mut b = PathBuilder::new();
        b.rect(Rect::new(0.0, 0.0, 1.0, 1.0));
        let path = scene.add_path(b.finish());
        let state = scene.add_state(State::default());
        let paint = scene.add_paint(Paint::Rgb([1.0, 0.0, 0.0]));
        let filled = scene.root;
        scene.nodes[filled.index()].ops.push(Op::Fill {
            path,
            to_node: MatrixId(0),
            rule: FillRule::NonZero,
            paint,
            state,
        });
        scene
    }

    #[test]
    fn validates_correct_scene() {
        let scene = scene_with_fill();
        assert!(scene.validate().is_ok());
    }

    #[test]
    fn detects_missing_ids() {
        let mut scene = scene_with_fill();
        scene.nodes[0].ops.push(Op::Child {
            node: NodeId(77),
            to_node: MatrixId(0),
            state: StateId(0),
        });
        assert!(scene.validate().is_err());

        let mut scene = scene_with_fill();
        scene.states.clear();
        assert!(scene.validate().is_err());

        let mut scene = scene_with_fill();
        scene.strokes.clear();
        scene.nodes[0].ops.push(Op::Stroke {
            path: PathId(0),
            to_node: MatrixId(0),
            style: StrokeId(4),
            paint: PaintId(0),
            state: StateId(0),
        });
        assert!(scene.validate().is_err());
    }

    #[test]
    fn detects_node_cycle_without_recursion() {
        let mut scene = Scene::new();
        let state = scene.add_state(State::default());
        let a = scene.add_node(Node::default());
        let b = scene.add_node(Node::default());
        scene.nodes[a.index()].ops.push(Op::Child {
            node: b,
            to_node: MatrixId(0),
            state,
        });
        scene.nodes[b.index()].ops.push(Op::Child {
            node: a,
            to_node: MatrixId(0),
            state,
        });
        assert!(scene.validate().is_err());

        let mut large = Scene::new();
        let state = large.add_state(State::default());
        let mut previous = large.root;
        for _ in 0..20_000 {
            let n = large.add_node(Node::default());
            large.nodes[previous.index()].ops.push(Op::Child {
                node: n,
                to_node: MatrixId(0),
                state,
            });
            previous = n;
        }
        assert!(large.validate().is_ok());
        large.nodes[previous.index()].ops.push(Op::Child {
            node: large.root,
            to_node: MatrixId(0),
            state,
        });
        assert!(large.validate().is_err());
    }

    #[test]
    fn detects_pattern_and_clip_cycle() {
        let mut scene = Scene::new();
        let state = scene.add_state(State::default());
        let a = scene.add_node(Node::default());
        let tiling = scene.add_tiling(Tiling {
            cell: a,
            to_node: Matrix::identity(),
            bbox: Rect::new(0.0, 0.0, 10.0, 10.0),
            x_step: 10.0,
            y_step: 10.0,
        });
        let paint = scene.add_paint(Paint::Tiling(tiling));
        let run = scene.add_run(GlyphRun {
            to_node: Matrix::identity(),
            paint,
            glyphs: 0..0,
        });
        scene.nodes[a.index()].ops.push(Op::Glyphs { run, state });
        assert!(scene.validate().is_err());

        let mut scene = Scene::new();
        let b = PathBuilder::new();
        let path = scene.add_path(b.finish());
        let c1 = scene.add_clip(Clip {
            parent: Some(ClipId(0)),
            path,
            to_node: Matrix::identity(),
            rule: FillRule::EvenOdd,
        });
        assert_eq!(c1, ClipId(0));
        assert!(scene.validate().is_err());

        let mut scene = Scene::new();
        let mut b = PathBuilder::new();
        b.rect(Rect::new(0.0, 0.0, 1.0, 1.0));
        let path = scene.add_path(b.finish());
        let c0 = scene.add_clip(Clip {
            parent: None,
            path,
            to_node: Matrix::identity(),
            rule: FillRule::NonZero,
        });
        let c1 = scene.add_clip(Clip {
            parent: Some(c0),
            path,
            to_node: Matrix::identity(),
            rule: FillRule::EvenOdd,
        });
        scene.add_state(State {
            clip: Some(c1),
            ..State::default()
        });
        assert!(scene.validate().is_ok());
    }

    #[test]
    fn detects_missing_mask() {
        let mut scene = Scene::new();
        let a = scene.add_node(Node::default());
        let mask_node = scene.add_node(Node::default());
        let base = scene.add_state(State::default());
        scene.shadings.push(Shading {
            kind: crate::shading::ShadingKind::LatticeMesh {
                columns: 1,
                rows: 1,
                vertices: Vec::new().into(),
            },
            background: None,
            bbox: None,
        });
        scene.states.push(State {
            soft_mask: Some(SoftMask {
                node: NodeId(99),
                to_node: Matrix::identity(),
                params: None,
            }),
            ..State::default()
        });
        scene.nodes[a.index()].ops.push(Op::Shade {
            shading: ShadingId(0),
            to_node: MatrixId(0),
            state: StateId(1),
        });
        assert!(scene.validate().is_err());

        scene.states[1].soft_mask = Some(SoftMask {
            node: mask_node,
            to_node: Matrix::identity(),
            params: None,
        });
        scene.nodes[mask_node.index()].ops.push(Op::Shade {
            shading: ShadingId(0),
            to_node: MatrixId(0),
            state: base,
        });
        scene.nodes[a.index()].ops.push(Op::Child {
            node: mask_node,
            to_node: MatrixId(0),
            state: base,
        });
        assert!(scene.validate().is_ok());
    }

    #[test]
    fn compact_type_sizes() {
        assert!(std::mem::size_of::<Op>() <= 24);
        assert_eq!(std::mem::size_of::<RunGlyph>(), 8);
        assert_eq!(std::mem::size_of::<GlyphRun>(), 64);
        assert_eq!(std::mem::size_of::<Paint>(), 16);
    }

    fn scene_with_glyph_run() -> Scene {
        let mut scene = Scene::new();
        let state = scene.add_state(State::default());
        let paint = scene.add_paint(Paint::Rgb([0.0, 0.0, 0.0]));
        scene.glyphs.push(RunGlyph {
            glyph: GlyphId(0),
            x: 0.0,
        });
        let run = scene.add_run(GlyphRun {
            to_node: Matrix::identity(),
            paint,
            glyphs: 0..1,
        });
        let root = scene.root;
        scene.nodes[root.index()]
            .ops
            .push(Op::Glyphs { run, state });
        scene
    }

    #[test]
    fn validates_new_tables_and_ranges() {
        assert!(scene_with_glyph_run().validate().is_ok());

        let mut missing_matrix = scene_with_fill();
        let Op::Fill { to_node, .. } = &mut missing_matrix.nodes[0].ops[0] else {
            panic!();
        };
        *to_node = MatrixId(9);
        assert!(missing_matrix.validate().is_err());

        let mut missing_paint = scene_with_fill();
        let Op::Fill { paint, .. } = &mut missing_paint.nodes[0].ops[0] else {
            panic!();
        };
        *paint = PaintId(9);
        assert!(missing_paint.validate().is_err());

        let mut missing_identity = scene_with_fill();
        missing_identity.matrices[0] = Matrix::scale(2.0, 2.0);
        assert!(missing_identity.validate().is_err());

        let mut missing_tiling = scene_with_fill();
        let bad_paint = missing_tiling.add_paint(Paint::Tiling(TilingId(4)));
        let Op::Fill { paint, .. } = &mut missing_tiling.nodes[0].ops[0] else {
            panic!();
        };
        *paint = bad_paint;
        assert!(missing_tiling.validate().is_err());

        let mut missing_cell = scene_with_fill();
        let tiling = missing_cell.add_tiling(Tiling {
            cell: NodeId(9),
            to_node: Matrix::identity(),
            bbox: Rect::new(0.0, 0.0, 1.0, 1.0),
            x_step: 1.0,
            y_step: 1.0,
        });
        let bad_paint = missing_cell.add_paint(Paint::Tiling(tiling));
        let Op::Fill { paint, .. } = &mut missing_cell.nodes[0].ops[0] else {
            panic!();
        };
        *paint = bad_paint;
        assert!(missing_cell.validate().is_err());

        let mut bad_range = scene_with_glyph_run();
        bad_range.glyphs.clear();
        assert!(bad_range.validate().is_err());

        let mut reversed_range = scene_with_glyph_run();
        reversed_range.runs[0].glyphs = std::ops::Range { start: 1, end: 0 };
        assert!(reversed_range.validate().is_err());

        let mut missing_run = scene_with_glyph_run();
        let Op::Glyphs { run, .. } = &mut missing_run.nodes[0].ops[0] else {
            panic!();
        };
        *run = RunId(9);
        assert!(missing_run.validate().is_err());

        let mut missing_run_paint = scene_with_glyph_run();
        missing_run_paint.runs[0].paint = PaintId(9);
        assert!(missing_run_paint.validate().is_err());
    }
}
