//! Tipos de la página ya entendida, sin lógica de dibujo.

use crate::error::Error;
use crate::geom::{Matrix, Point, Rect};
use crate::shading::Shading;
use crate::source::Source;
use std::ops::Range;
use std::sync::Arc;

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

const VERB_MOVE: u8 = 0;
const VERB_LINE: u8 = 1;
const VERB_CUBIC: u8 = 2;
const VERB_CLOSE: u8 = 3;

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
    verbs: Vec<u8>,
    points: Vec<Point>,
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
}

/// Constructor de un trazado.
#[derive(Debug, Clone, Default)]
pub struct PathBuilder {
    verbs: Vec<u8>,
    points: Vec<Point>,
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

/// Todos los trazados de una escena en dos vectores compactos.
#[derive(Debug, Clone, Default)]
pub struct PathStore {
    verbs: Vec<u8>,
    points: Vec<Point>,
    spans: Vec<PathSpan>,
}

#[derive(Debug, Clone)]
struct PathSpan {
    verbs: Range<usize>,
    points: Range<usize>,
}

impl PathStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Añade un trazado y devuelve su identificador.
    pub fn add(&mut self, path: PathData) -> PathId {
        let verb_start = self.verbs.len();
        let point_start = self.points.len();
        self.verbs.extend_from_slice(&path.verbs);
        self.points.extend_from_slice(&path.points);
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
    verbs: &'a [u8],
    points: &'a [Point],
}

impl<'a> PathRef<'a> {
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

/// Forma de pintar.
#[derive(Debug, Clone, PartialEq)]
pub enum Paint {
    Rgb([f32; 3]),
    Tiling {
        cell: NodeId,
        to_node: Matrix,
        bbox: Rect,
        x_step: f64,
        y_step: f64,
    },
}

/// Operación de un nodo.
#[derive(Debug, Clone, PartialEq)]
pub enum Op {
    Fill {
        path: PathId,
        to_node: Matrix,
        rule: FillRule,
        paint: Paint,
        state: StateId,
    },
    Stroke {
        path: PathId,
        to_node: Matrix,
        style: StrokeId,
        paint: Paint,
        state: StateId,
    },
    Shade {
        shading: ShadingId,
        to_node: Matrix,
        state: StateId,
    },
    /// Pinta una imagen sobre el cuadrado unidad en coordenadas de la imagen.
    ///
    /// La primera fila de la imagen está arriba, junto a `y = 1` (ISO 32000,
    /// 8.9.5), de modo que un punto `(x, y)` del cuadrado unidad toma la fila
    /// `floor((1 - y) * alto)` y la columna `floor(x * ancho)`.
    Image {
        image: ImageId,
        to_node: Matrix,
        state: StateId,
    },
    Glyph {
        glyph: GlyphId,
        to_node: Matrix,
        paint: Paint,
        state: StateId,
    },
    Child {
        node: NodeId,
        to_node: Matrix,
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
}

/// Datos de una imagen: RGB ya decodificado o un rango Flate del archivo.
#[derive(Clone)]
pub enum ImageData {
    Rgb(Arc<[u8]>),
    Flate { source: Source, range: Range<usize> },
}

/// Imagen de la escena, siempre RGB de 8 bits por canal.
#[derive(Clone)]
pub struct ImageSource {
    pub width: u32,
    pub height: u32,
    pub interpolate: bool,
    pub data: ImageData,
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
        }
    }

    pub fn add_node(&mut self, node: Node) -> NodeId {
        let id = NodeId(self.nodes.len() as u32);
        self.nodes.push(node);
        id
    }

    pub fn add_path(&mut self, path: PathData) -> PathId {
        self.paths.add(path)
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

    /// Comprueba que todos los identificadores existen y que no hay ciclos en
    /// el grafo de nodos ni en la cadena de recortes. No usa recursión.
    pub fn validate(&self) -> Result<(), Error> {
        if self.nodes.is_empty() {
            return Err(Error::Invalid("la escena no tiene nodo raíz".into()));
        }
        self.check_id(self.root, self.nodes.len(), "raíz")?;
        for state in &self.states {
            if let Some(clip) = state.clip {
                self.check_id(clip, self.clips.len(), "recorte")?;
            }
            if let Some(mask) = &state.soft_mask {
                self.check_id(mask.node, self.nodes.len(), "nodo de máscara")?;
            }
        }

        let mut edges: Vec<Vec<usize>> = vec![Vec::new(); self.nodes.len()];
        for (ni, node) in self.nodes.iter().enumerate() {
            for op in &node.ops {
                match op {
                    Op::Fill {
                        path, paint, state, ..
                    } => {
                        self.check_id(*path, self.paths.len(), "trazado")?;
                        self.check_id(*state, self.states.len(), "estado")?;
                        self.collect_paint_edges(paint, ni, &mut edges)?;
                        self.collect_state_edges(*state, ni, &mut edges)?;
                    }
                    Op::Stroke {
                        path,
                        style,
                        paint,
                        state,
                        ..
                    } => {
                        self.check_id(*path, self.paths.len(), "trazado")?;
                        self.check_id(*style, self.strokes.len(), "estilo de trazo")?;
                        self.check_id(*state, self.states.len(), "estado")?;
                        self.collect_paint_edges(paint, ni, &mut edges)?;
                        self.collect_state_edges(*state, ni, &mut edges)?;
                    }
                    Op::Shade { shading, state, .. } => {
                        self.check_id(*shading, self.shadings.len(), "sombreado")?;
                        self.check_id(*state, self.states.len(), "estado")?;
                        self.collect_state_edges(*state, ni, &mut edges)?;
                    }
                    Op::Image { image, state, .. } => {
                        self.check_id(*image, self.images.len(), "imagen")?;
                        self.check_id(*state, self.states.len(), "estado")?;
                        self.collect_state_edges(*state, ni, &mut edges)?;
                    }
                    Op::Glyph { paint, state, .. } => {
                        self.check_id(*state, self.states.len(), "estado")?;
                        self.collect_paint_edges(paint, ni, &mut edges)?;
                        self.collect_state_edges(*state, ni, &mut edges)?;
                    }
                    Op::Child { node, state, .. } => {
                        self.check_id(*node, self.nodes.len(), "nodo hijo")?;
                        self.check_id(*state, self.states.len(), "estado")?;
                        edges[ni].push(node.index());
                        self.collect_state_edges(*state, ni, &mut edges)?;
                    }
                }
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

    fn collect_paint_edges(
        &self,
        paint: &Paint,
        from: usize,
        edges: &mut [Vec<usize>],
    ) -> Result<(), Error> {
        if let Paint::Tiling { cell, .. } = paint {
            self.check_id(*cell, self.nodes.len(), "celda de patrón")?;
            edges[from].push(cell.index());
        }
        Ok(())
    }

    fn collect_state_edges(
        &self,
        state: StateId,
        from: usize,
        edges: &mut [Vec<usize>],
    ) -> Result<(), Error> {
        if let Some(mask) = &self.states[state.index()].soft_mask {
            self.check_id(mask.node, self.nodes.len(), "nodo de máscara")?;
            edges[from].push(mask.node.index());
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
    NodeId, PathId, StateId, ClipId, ShadingId, ImageId, StrokeId, GlyphId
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
        let filled = scene.root;
        scene.nodes[filled.index()].ops.push(Op::Fill {
            path,
            to_node: Matrix::identity(),
            rule: FillRule::NonZero,
            paint: Paint::Rgb([1.0, 0.0, 0.0]),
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
            to_node: Matrix::identity(),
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
            to_node: Matrix::identity(),
            style: StrokeId(4),
            paint: Paint::Rgb([0.0; 3]),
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
            to_node: Matrix::identity(),
            state,
        });
        scene.nodes[b.index()].ops.push(Op::Child {
            node: a,
            to_node: Matrix::identity(),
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
                to_node: Matrix::identity(),
                state,
            });
            previous = n;
        }
        assert!(large.validate().is_ok());
        large.nodes[previous.index()].ops.push(Op::Child {
            node: large.root,
            to_node: Matrix::identity(),
            state,
        });
        assert!(large.validate().is_err());
    }

    #[test]
    fn detects_pattern_and_clip_cycle() {
        let mut scene = Scene::new();
        let state = scene.add_state(State::default());
        let a = scene.add_node(Node::default());
        scene.nodes[a.index()].ops.push(Op::Glyph {
            glyph: GlyphId(0),
            to_node: Matrix::identity(),
            paint: Paint::Tiling {
                cell: a,
                to_node: Matrix::identity(),
                bbox: Rect::new(0.0, 0.0, 10.0, 10.0),
                x_step: 10.0,
                y_step: 10.0,
            },
            state,
        });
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
        let state = scene.add_state(State {
            clip: Some(c1),
            ..State::default()
        });
        let _ = state;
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
                vertices: Vec::new(),
            },
            background: None,
            bbox: None,
        });
        scene.states.push(State {
            soft_mask: Some(SoftMask {
                node: NodeId(99),
                to_node: Matrix::identity(),
            }),
            ..State::default()
        });
        scene.nodes[a.index()].ops.push(Op::Shade {
            shading: ShadingId(0),
            to_node: Matrix::identity(),
            state: StateId(1),
        });
        assert!(scene.validate().is_err());

        scene.states[1].soft_mask = Some(SoftMask {
            node: mask_node,
            to_node: Matrix::identity(),
        });
        scene.nodes[mask_node.index()].ops.push(Op::Shade {
            shading: ShadingId(0),
            to_node: Matrix::identity(),
            state: base,
        });
        scene.nodes[a.index()].ops.push(Op::Child {
            node: mask_node,
            to_node: Matrix::identity(),
            state: base,
        });
        assert!(scene.validate().is_ok());
    }
}
