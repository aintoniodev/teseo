//! Construcción de la `Scene`, deduplicación de nodos y estado, y caché de
//! recursos.

use crate::content::resources::{
    ExtGStateDef, FontDef, FormDef, FormResources, PaintType, ParsedPattern, ResourceScopeId,
    SoftMaskAction, parse_color_space_name, parse_color_space_obj, parse_extgstate, parse_font,
    parse_form_def, parse_image, parse_pattern_header, parse_tiling_pattern_header,
};
use crate::content::state::{
    ColorSpace, ColorValue, ColorValueKey, FontDefId, GraphicsState, PatternColor, PatternColorKey,
    PatternDefId, StateKey, StrokeMap, blend_code, clip_key, line_cap_code, line_join_code,
    matrix_bits, state_key, stroke_key,
};
use crate::document::Document;
use crate::error::Error;
use crate::geom::{Matrix, Rect};
use crate::pages::PageInfo;
use crate::scene::{
    Blend, Clip, ClipId, ImageId, ImageSource, MatrixId, Node, NodeId, Op, Paint, PaintId, PathId,
    Scene, ShadingId, SoftMask, State, StateId, StrokeId, StrokeStyle, Tiling, TilingId,
};
use crate::syntax::{Dict, Obj, ObjRef, Stream};
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

pub const MAX_DEPTH: usize = 300;

#[derive(Clone)]
pub struct ResourceTable {
    pub dict: Arc<Dict>,
    pub fonts: HashMap<Vec<u8>, FontDefId>,
    pub extgstates: HashMap<Vec<u8>, Arc<ExtGStateDef>>,
    pub patterns: Vec<(Vec<u8>, PatternDefId)>,
    pub colorspaces: HashMap<Vec<u8>, ColorSpace>,
    pub shadings: HashMap<Vec<u8>, ShadingId>,
    pub xobjects: HashMap<Vec<u8>, Obj>,
}

impl ResourceTable {
    fn new(dict: Arc<Dict>) -> Self {
        Self {
            dict,
            fonts: HashMap::new(),
            extgstates: HashMap::new(),
            patterns: Vec::new(),
            colorspaces: HashMap::new(),
            shadings: HashMap::new(),
            xobjects: HashMap::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub enum PatternInfo {
    Tiling {
        object: ObjRef,
        stream: Arc<Stream>,
        bbox: Rect,
        x_step: f64,
        y_step: f64,
        matrix: Matrix,
        paint_type: PaintType,
        effective_scope: ResourceScopeId,
    },
    Shading {
        shading: ShadingId,
        matrix: Matrix,
    },
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct InheritedKey {
    line_width: u64,
    line_cap: u8,
    line_join: u8,
    miter_limit: u64,
    dash: Vec<u64>,
    dash_phase: u64,
    fill_space: ColorSpace,
    fill_color: ColorValueKey,
    stroke_space: ColorSpace,
    stroke_color: ColorValueKey,
    char_spacing: u64,
    word_spacing: u64,
    horizontal_scale: u64,
    leading: u64,
    font: Option<FontDefId>,
    font_size: u64,
    render_mode: i64,
    rise: u64,
    blend: u8,
    fill_alpha: u32,
    stroke_alpha: u32,
    soft_mask: Option<(u32, [u64; 6])>,
}

impl InheritedKey {
    fn from_state(state: &GraphicsState) -> Self {
        Self {
            line_width: state.line_width.to_bits(),
            line_cap: line_cap_code(state.line_cap),
            line_join: line_join_code(state.line_join),
            miter_limit: state.miter_limit.to_bits(),
            dash: state.dash.iter().map(|v| v.to_bits()).collect(),
            dash_phase: state.dash_phase.to_bits(),
            fill_space: state.fill_space,
            fill_color: state.fill_color.key(),
            stroke_space: state.stroke_space,
            stroke_color: state.stroke_color.key(),
            char_spacing: state.char_spacing.to_bits(),
            word_spacing: state.word_spacing.to_bits(),
            horizontal_scale: state.horizontal_scale.to_bits(),
            leading: state.leading.to_bits(),
            font: state.font,
            font_size: state.font_size.to_bits(),
            render_mode: state.render_mode,
            rise: state.rise.to_bits(),
            blend: blend_code(state.blend),
            fill_alpha: state.fill_alpha.to_bits(),
            stroke_alpha: state.stroke_alpha.to_bits(),
            soft_mask: state
                .soft_mask
                .as_ref()
                .map(|m| (m.node.0, matrix_bits(m.to_node))),
        }
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct FormNodeKey {
    object: ObjRef,
    resources: ResourceScopeId,
    inherited: InheritedKey,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct PatternNodeKey {
    object: ObjRef,
    resources: ResourceScopeId,
    color: Option<PatternColorKey>,
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum NodeKey {
    Form(Box<FormNodeKey>),
    Pattern(PatternNodeKey),
}

pub struct Builder<'d> {
    pub doc: &'d Document,
    pub scene: Scene,
    resource_tables: HashMap<ResourceScopeId, ResourceTable>,
    node_cache: HashMap<NodeKey, NodeId>,
    state_cache: HashMap<StateKey, StateId>,
    last_matrix: Option<(Matrix, MatrixId)>,
    last_paint: Option<(Paint, PaintId)>,
    last_tiling: Option<(Tiling, TilingId)>,
    last_state: Option<(State, StateId)>,
    clip_cache: HashMap<crate::content::state::ClipKey, ClipId>,
    stroke_cache: StrokeMap<StrokeId>,
    active: Vec<ObjRef>,
    forms: HashMap<ObjRef, Arc<FormDef>>,
    fonts: Vec<FontDef>,
    font_refs: HashMap<ObjRef, FontDefId>,
    patterns: Vec<PatternInfo>,
    shading_refs: HashMap<ObjRef, ShadingId>,
    image_refs: HashMap<ObjRef, ImageId>,
    prefetched_streams: HashMap<ObjRef, Vec<u8>>,
    prefetched_headers: HashMap<ObjRef, crate::content::resources::PatternHeader>,
    prefetched_shadings: HashMap<ObjRef, crate::shading::Shading>,
}

impl<'d> Builder<'d> {
    pub fn new(doc: &'d Document) -> Self {
        Self::new_seeded(doc, Vec::new(), Vec::new(), Scene::new())
    }

    /// Constructor para trozos aislados: reutiliza las tablas de recursos ya
    /// conocidas (fuentes y patrones con identificadores globales) y una escena
    /// sembrada con las entradas previas para que los identificadores nuevos
    /// continúen la numeración global.
    pub(crate) fn new_seeded(
        doc: &'d Document,
        fonts: Vec<FontDef>,
        patterns: Vec<PatternInfo>,
        scene: Scene,
    ) -> Self {
        Self {
            doc,
            scene,
            resource_tables: HashMap::new(),
            node_cache: HashMap::new(),
            state_cache: HashMap::new(),
            last_matrix: Some((Matrix::identity(), MatrixId(0))),
            last_paint: None,
            last_tiling: None,
            last_state: None,
            clip_cache: HashMap::new(),
            stroke_cache: StrokeMap::default(),
            active: Vec::new(),
            forms: HashMap::new(),
            fonts,
            font_refs: HashMap::new(),
            patterns,
            shading_refs: HashMap::new(),
            image_refs: HashMap::new(),
            prefetched_streams: HashMap::new(),
            prefetched_headers: HashMap::new(),
            prefetched_shadings: HashMap::new(),
        }
    }

    pub(crate) fn into_parts(self) -> (Scene, Vec<FontDef>, Vec<PatternInfo>) {
        (self.scene, self.fonts, self.patterns)
    }

    pub fn ensure_scope(&mut self, scope: ResourceScopeId, dict: Arc<Dict>) {
        self.resource_tables
            .entry(scope)
            .or_insert_with(|| ResourceTable::new(dict));
    }

    fn category_dict(
        &self,
        scope: ResourceScopeId,
        category: &[u8],
    ) -> Result<Option<Arc<Dict>>, Error> {
        let Some(table) = self.resource_tables.get(&scope) else {
            return Err(Error::Invalid("ámbito de recursos ausente".into()));
        };
        let dict = table.dict.clone();
        let Some(raw) = dict.get(category) else {
            return Ok(None);
        };
        let resolved = self.doc.deref(raw)?;
        match resolved {
            Obj::Null => Ok(None),
            Obj::Dict(d) => Ok(Some(d)),
            _ => Err(Error::Invalid(format!(
                "recurso /{} no es diccionario",
                String::from_utf8_lossy(category)
            ))),
        }
    }

    pub fn intern_matrix(&mut self, matrix: Matrix) -> MatrixId {
        if let Some((last, id)) = &self.last_matrix
            && *last == matrix
        {
            return *id;
        }
        let id = self.scene.add_matrix(matrix);
        self.last_matrix = Some((matrix, id));
        id
    }

    pub fn intern_paint(&mut self, paint: Paint) -> PaintId {
        if let Some((last, id)) = &self.last_paint
            && *last == paint
        {
            return *id;
        }
        let id = self.scene.add_paint(paint.clone());
        self.last_paint = Some((paint, id));
        id
    }

    pub fn intern_tiling(&mut self, tiling: Tiling) -> TilingId {
        if let Some((last, id)) = &self.last_tiling
            && *last == tiling
        {
            return *id;
        }
        let id = self.scene.add_tiling(tiling.clone());
        self.last_tiling = Some((tiling, id));
        id
    }

    pub fn intern_state(&mut self, state: State) -> StateId {
        if let Some((last, id)) = &self.last_state
            && *last == state
        {
            return *id;
        }
        let key = state_key(&state);
        if let Some(&id) = self.state_cache.get(&key) {
            self.last_state = Some((state, id));
            return id;
        }
        let id = self.scene.add_state(state.clone());
        self.state_cache.insert(key, id);
        self.last_state = Some((state, id));
        id
    }

    pub fn intern_clip(
        &mut self,
        parent: Option<ClipId>,
        path: PathId,
        to_node: Matrix,
        rule: crate::scene::FillRule,
    ) -> ClipId {
        let clip = Clip {
            parent,
            path,
            to_node,
            rule,
        };
        let key = clip_key(&clip);
        if let Some(&id) = self.clip_cache.get(&key) {
            return id;
        }
        let id = self.scene.add_clip(clip);
        self.clip_cache.insert(key, id);
        id
    }

    pub fn intern_stroke(&mut self, style: StrokeStyle) -> StrokeId {
        match self.stroke_cache.entry(stroke_key(&style)) {
            Entry::Occupied(entry) => *entry.get(),
            Entry::Vacant(entry) => *entry.insert(self.scene.add_stroke(style)),
        }
    }

    pub fn get_font(&mut self, scope: ResourceScopeId, name: &[u8]) -> Result<FontDefId, Error> {
        if let Some(id) = self
            .resource_tables
            .get(&scope)
            .and_then(|t| t.fonts.get(name))
            .copied()
        {
            return Ok(id);
        }
        let Some(font_dict) = self.category_dict(scope, b"Font")? else {
            return Err(Error::Invalid(format!(
                "recurso de fuente /{} no encontrado",
                String::from_utf8_lossy(name)
            )));
        };
        let raw = font_dict.get(name).ok_or_else(|| {
            Error::Invalid(format!(
                "recurso de fuente /{} no encontrado",
                String::from_utf8_lossy(name)
            ))
        })?;
        let reference = raw.as_ref();
        let id = if let Some(r) = reference {
            self.get_font_ref(r)?
        } else {
            let def = parse_font(self.doc, raw)?;
            let id = FontDefId(self.fonts.len() as u32);
            self.fonts.push(def);
            id
        };
        if let Some(table) = self.resource_tables.get_mut(&scope) {
            table.fonts.insert(name.to_vec(), id);
        }
        Ok(id)
    }

    pub fn get_font_ref(&mut self, reference: ObjRef) -> Result<FontDefId, Error> {
        if let Some(&id) = self.font_refs.get(&reference) {
            return Ok(id);
        }
        let raw = Obj::Ref(reference);
        let def = parse_font(self.doc, &raw)?;
        let id = FontDefId(self.fonts.len() as u32);
        self.fonts.push(def);
        self.font_refs.insert(reference, id);
        Ok(id)
    }

    pub fn font_def(&self, id: FontDefId) -> &FontDef {
        &self.fonts[id.0 as usize]
    }

    pub fn get_extgstate(
        &mut self,
        scope: ResourceScopeId,
        name: &[u8],
    ) -> Result<Arc<ExtGStateDef>, Error> {
        if let Some(def) = self
            .resource_tables
            .get(&scope)
            .and_then(|t| t.extgstates.get(name))
            .cloned()
        {
            return Ok(def);
        }
        let Some(dict) = self.category_dict(scope, b"ExtGState")? else {
            return Err(Error::Invalid(format!(
                "recurso ExtGState /{} no encontrado",
                String::from_utf8_lossy(name)
            )));
        };
        let raw = dict.get(name).ok_or_else(|| {
            Error::Invalid(format!(
                "recurso ExtGState /{} no encontrado",
                String::from_utf8_lossy(name)
            ))
        })?;
        let def = Arc::new(parse_extgstate(self.doc, raw)?);
        if let Some(table) = self.resource_tables.get_mut(&scope) {
            table.extgstates.insert(name.to_vec(), def.clone());
        }
        Ok(def)
    }

    pub fn get_colorspace(
        &mut self,
        scope: ResourceScopeId,
        name: &[u8],
    ) -> Result<ColorSpace, Error> {
        if let Some(&cs) = self
            .resource_tables
            .get(&scope)
            .and_then(|t| t.colorspaces.get(name))
        {
            return Ok(cs);
        }
        let Some(dict) = self.category_dict(scope, b"ColorSpace")? else {
            return parse_color_space_name(name);
        };
        let cs = match dict.get(name) {
            Some(raw) => parse_color_space_obj(self.doc, raw)?,
            None => parse_color_space_name(name)?,
        };
        if let Some(table) = self.resource_tables.get_mut(&scope) {
            table.colorspaces.insert(name.to_vec(), cs);
        }
        Ok(cs)
    }

    pub fn get_shading(&mut self, scope: ResourceScopeId, name: &[u8]) -> Result<ShadingId, Error> {
        if let Some(&id) = self
            .resource_tables
            .get(&scope)
            .and_then(|t| t.shadings.get(name))
        {
            return Ok(id);
        }
        let Some(dict) = self.category_dict(scope, b"Shading")? else {
            return Err(Error::Invalid(format!(
                "recurso Shading /{} no encontrado",
                String::from_utf8_lossy(name)
            )));
        };
        let raw = dict.get(name).ok_or_else(|| {
            Error::Invalid(format!(
                "recurso Shading /{} no encontrado",
                String::from_utf8_lossy(name)
            ))
        })?;
        let id = self.get_shading_from_obj(raw)?;
        if let Some(table) = self.resource_tables.get_mut(&scope) {
            table.shadings.insert(name.to_vec(), id);
        }
        Ok(id)
    }

    pub fn get_shading_from_obj(&mut self, raw: &Obj) -> Result<ShadingId, Error> {
        let reference = raw.as_ref();
        if let Some(r) = reference
            && let Some(&id) = self.shading_refs.get(&r)
        {
            return Ok(id);
        }
        let shading = if let Some(r) = reference
            && let Some(prefetched) = self.prefetched_shadings.remove(&r)
        {
            prefetched
        } else {
            crate::shading::Shading::parse(self.doc, raw)?
        };
        let id = self.scene.add_shading(shading);
        if let Some(r) = reference {
            self.shading_refs.insert(r, id);
        }
        Ok(id)
    }

    pub fn get_xobject_raw(&mut self, scope: ResourceScopeId, name: &[u8]) -> Result<Obj, Error> {
        if let Some(obj) = self
            .resource_tables
            .get(&scope)
            .and_then(|t| t.xobjects.get(name))
            .cloned()
        {
            return Ok(obj);
        }
        let Some(dict) = self.category_dict(scope, b"XObject")? else {
            return Err(Error::Invalid(format!(
                "recurso XObject /{} no encontrado",
                String::from_utf8_lossy(name)
            )));
        };
        let raw = dict.get(name).ok_or_else(|| {
            Error::Invalid(format!(
                "recurso XObject /{} no encontrado",
                String::from_utf8_lossy(name)
            ))
        })?;
        let obj = raw.clone();
        if let Some(table) = self.resource_tables.get_mut(&scope) {
            table.xobjects.insert(name.to_vec(), obj.clone());
        }
        Ok(obj)
    }

    pub fn get_form_def(&mut self, reference: ObjRef) -> Result<Arc<FormDef>, Error> {
        if let Some(def) = self.forms.get(&reference) {
            return Ok(def.clone());
        }
        let resolved = self.doc.resolve(reference)?;
        let stream = resolved
            .as_stream()
            .cloned()
            .map(Arc::new)
            .ok_or_else(|| Error::Invalid("XObject Form no es un flujo".into()))?;
        let def = Arc::new(parse_form_def(self.doc, reference, stream)?);
        if let FormResources::Own { scope, dict } = &def.resources {
            self.ensure_scope(*scope, dict.clone());
        }
        self.forms.insert(reference, def.clone());
        Ok(def)
    }

    pub fn get_image_id(&mut self, reference: ObjRef) -> Result<ImageId, Error> {
        if let Some(&id) = self.image_refs.get(&reference) {
            return Ok(id);
        }
        let resolved = self.doc.resolve(reference)?;
        let stream = resolved
            .as_stream()
            .cloned()
            .map(Arc::new)
            .ok_or_else(|| Error::Invalid("XObject Image no es un flujo".into()))?;
        let image: ImageSource = parse_image(self.doc, reference, stream)?;
        let id = self.scene.add_image(image);
        self.image_refs.insert(reference, id);
        Ok(id)
    }

    pub fn get_pattern_def(
        &mut self,
        scope: ResourceScopeId,
        name: &[u8],
    ) -> Result<PatternDefId, Error> {
        if let Some(id) = self
            .resource_tables
            .get(&scope)
            .and_then(|t| t.patterns.iter().find(|(key, _)| key.as_slice() == name))
            .map(|(_, id)| *id)
        {
            return Ok(id);
        }
        let Some(dict) = self.category_dict(scope, b"Pattern")? else {
            return Err(Error::Invalid(format!(
                "recurso Pattern /{} no encontrado",
                String::from_utf8_lossy(name)
            )));
        };
        let raw = dict.get(name).ok_or_else(|| {
            Error::Invalid(format!(
                "recurso Pattern /{} no encontrado",
                String::from_utf8_lossy(name)
            ))
        })?;
        // El mismo patrón puede aparecer en los recursos de varios padres: la
        // cabecera se copia para no volver a leer el objeto en cada uno.
        let cached = raw
            .as_ref()
            .and_then(|reference| self.prefetched_headers.get(&reference).cloned());
        let parsed = match cached {
            Some(header) => ParsedPattern::Tiling(header),
            None => parse_pattern_header(self.doc, raw)?,
        };
        let id = match parsed {
            ParsedPattern::Tiling(header) => {
                let effective_scope = match &header.resources {
                    FormResources::Own { scope: own, dict } => {
                        self.ensure_scope(*own, dict.clone());
                        *own
                    }
                    FormResources::Inherit => scope,
                };
                let id = PatternDefId(self.patterns.len() as u32);
                self.patterns.push(PatternInfo::Tiling {
                    object: header.object,
                    stream: header.stream,
                    bbox: header.stream_bbox,
                    x_step: header.x_step,
                    y_step: header.y_step,
                    matrix: header.matrix,
                    paint_type: header.paint_type,
                    effective_scope,
                });
                id
            }
            ParsedPattern::Shading { shading, matrix } => {
                let shading = self.get_shading_from_obj(&shading)?;
                if self.scene.shadings[shading.index()].background.is_some() {
                    return Err(Error::Unsupported(
                        "patrón de sombreado con /Background".into(),
                    ));
                }
                let id = PatternDefId(self.patterns.len() as u32);
                self.patterns.push(PatternInfo::Shading { shading, matrix });
                id
            }
        };
        if let Some(table) = self.resource_tables.get_mut(&scope) {
            table.patterns.push((name.to_vec(), id));
        }
        Ok(id)
    }

    pub fn pattern_info(&self, id: PatternDefId) -> &PatternInfo {
        &self.patterns[id.0 as usize]
    }

    pub fn build_form_node(
        &mut self,
        def: &FormDef,
        caller_scope: ResourceScopeId,
        parent_state: &GraphicsState,
        placement: Matrix,
        depth: usize,
    ) -> Result<NodeId, Error> {
        let effective_scope = match &def.resources {
            FormResources::Own { scope, dict } => {
                self.ensure_scope(*scope, dict.clone());
                *scope
            }
            FormResources::Inherit => caller_scope,
        };
        let mut initial = parent_state.clone();
        initial.ctm = Matrix::identity();
        initial.text_matrix = Matrix::identity();
        initial.text_line_matrix = Matrix::identity();
        initial.clip = None;
        if def.group.is_some() {
            initial.blend = Blend::Normal;
            initial.fill_alpha = 1.0;
            initial.stroke_alpha = 1.0;
            initial.soft_mask = None;
        } else if let Some(mask) = &parent_state.soft_mask {
            if let Some(inverse) = placement.invert() {
                initial.soft_mask = Some(SoftMask {
                    node: mask.node,
                    to_node: mask.to_node.then(inverse),
                });
            } else {
                initial.soft_mask = None;
            }
        }
        let key = NodeKey::Form(Box::new(FormNodeKey {
            object: def.object,
            resources: effective_scope,
            inherited: InheritedKey::from_state(&initial),
        }));
        if let Some(&id) = self.node_cache.get(&key) {
            return Ok(id);
        }
        if depth > MAX_DEPTH {
            return Err(Error::Invalid(format!(
                "más de {MAX_DEPTH} niveles de anidamiento"
            )));
        }
        if self.active.contains(&def.object) {
            return Err(Error::Invalid(
                "ciclo en formularios, patrones o máscaras".into(),
            ));
        }
        let node_id = self.scene.add_node(Node {
            bbox: def.bbox,
            group: def.group,
            ops: Vec::new(),
        });
        self.active.push(def.object);
        let result = (|| -> Result<Vec<Op>, Error> {
            let bytes = self.doc.stream_data_vec(&def.stream)?;
            let chunks = [bytes];
            self.execute_content(&chunks, effective_scope, initial, depth)
        })();
        self.active.pop();
        let ops = result?;
        self.scene.nodes[node_id.index()].ops = ops;
        self.node_cache.insert(key, node_id);
        Ok(node_id)
    }

    pub fn build_pattern_cell(
        &mut self,
        def_id: PatternDefId,
        color: Option<PatternColor>,
        depth: usize,
    ) -> Result<NodeId, Error> {
        let (object, stream, bbox, paint_type, effective_scope) =
            match self.pattern_info(def_id).clone() {
                PatternInfo::Tiling {
                    object,
                    stream,
                    bbox,
                    paint_type,
                    effective_scope,
                    ..
                } => (object, stream, bbox, paint_type, effective_scope),
                PatternInfo::Shading { .. } => {
                    return Err(Error::Invalid(
                        "un patrón de sombreado no tiene celda".into(),
                    ));
                }
            };
        let color_key = match paint_type {
            PaintType::Colored => None,
            PaintType::Uncolored => {
                let chosen = color
                    .ok_or_else(|| Error::Invalid("patrón sin coloración sin color".into()))?;
                Some(chosen.key())
            }
        };
        let key = NodeKey::Pattern(PatternNodeKey {
            object,
            resources: effective_scope,
            color: color_key,
        });
        if let Some(&id) = self.node_cache.get(&key) {
            return Ok(id);
        }
        if depth > MAX_DEPTH {
            return Err(Error::Invalid(format!(
                "más de {MAX_DEPTH} niveles de anidamiento"
            )));
        }
        if self.active.contains(&object) {
            return Err(Error::Invalid(
                "ciclo en formularios, patrones o máscaras".into(),
            ));
        }
        let node_id = self.scene.add_node(Node {
            bbox: Some(bbox),
            group: None,
            ops: Vec::new(),
        });
        let mut initial = GraphicsState::default();
        if paint_type == PaintType::Uncolored {
            let chosen = color.expect("color comprobado");
            initial.fill_space = ColorSpace::Device(chosen.space);
            initial.fill_color = ColorValue::Rgb(chosen.rgb);
            initial.stroke_space = ColorSpace::Device(chosen.space);
            initial.stroke_color = ColorValue::Rgb(chosen.rgb);
        }
        self.active.push(object);
        let decoded = self.prefetched_streams.remove(&object);
        let result = (|| -> Result<Vec<Op>, Error> {
            let bytes = match decoded {
                Some(bytes) => bytes,
                None => self.doc.stream_data_vec(&stream)?,
            };
            let chunks = [bytes];
            self.execute_content(&chunks, effective_scope, initial, depth)
        })();
        self.active.pop();
        let ops = result?;
        self.scene.nodes[node_id.index()].ops = ops;
        self.node_cache.insert(key, node_id);
        Ok(node_id)
    }

    fn load_content_chunks(&self, page: &PageInfo) -> Result<Vec<Vec<u8>>, Error> {
        let mut chunks = Vec::with_capacity(page.contents.len());
        for reference in &page.contents {
            let resolved = self.doc.resolve(*reference)?;
            let stream = resolved
                .as_stream()
                .ok_or_else(|| Error::Invalid("Contents no es un flujo".into()))?;
            chunks.push(self.doc.stream_data_vec(stream)?);
        }
        Ok(chunks)
    }

    pub fn build_page_scene_with_options(
        mut self,
        page: &PageInfo,
        options: crate::content::ParallelOptions,
    ) -> Result<Scene, Error> {
        self.ensure_scope(ResourceScopeId::Page, page.resources.clone());
        let chunks = self.load_content_chunks(page)?;
        crate::content::parallel::build_scene_parallel(self.doc, page, chunks, options)
    }

    pub fn build_page_scene_with_options_stats(
        mut self,
        page: &PageInfo,
        options: crate::content::ParallelOptions,
    ) -> Result<(Scene, crate::content::ParallelStats), Error> {
        self.ensure_scope(ResourceScopeId::Page, page.resources.clone());
        let chunks = self.load_content_chunks(page)?;
        crate::content::parallel::build_scene_parallel_stats(self.doc, page, chunks, options)
    }

    /// Devuelve los flujos en bruto si todo el contenido son FlateDecode sin
    /// predictor y suficientemente grandes para ir en flujo.
    pub(crate) fn raw_flate_contents<'a>(&'a self, page: &PageInfo) -> Option<Vec<&'a [u8]>> {
        const STREAM_MIN_COMPRESSED: usize = 8 << 20;
        if page.contents.is_empty() {
            return None;
        }
        let mut raws = Vec::with_capacity(page.contents.len());
        let mut total = 0usize;
        for reference in &page.contents {
            let resolved = self.doc.resolve(*reference).ok()?;
            let stream = resolved.as_stream()?;
            if let Some(parms) = stream.dict.get(b"DecodeParms") {
                let parms = self.doc.deref(parms).ok()?;
                if !matches!(parms, Obj::Null) {
                    return None;
                }
            }
            let filter = stream.dict.get(b"Filter")?;
            let filter = self.doc.deref(filter).ok()?;
            let flate = match &filter {
                Obj::Name(name) => name.as_ref() == b"FlateDecode",
                Obj::Array(items) => {
                    items.len() == 1
                        && matches!(&items[0], Obj::Name(name) if name.as_ref() == b"FlateDecode")
                }
                _ => false,
            };
            if !flate {
                return None;
            }
            let raw = self.doc.raw_stream(stream).ok()?;
            total = total.saturating_add(raw.len());
            raws.push(raw);
        }
        if total < STREAM_MIN_COMPRESSED {
            return None;
        }
        Some(raws)
    }

    /// Anticipa en paralelo los sombreados referenciados por la página para
    /// solapar sus flujos grandes; los identificadores se asignan igualmente
    /// cuando el contenido los usa.
    fn prefetch_shadings(&mut self) {
        let Ok(Some(dict)) = self.category_dict(ResourceScopeId::Page, b"Shading") else {
            return;
        };
        let mut items: Vec<(ObjRef, Obj)> = Vec::new();
        for (_name, value) in dict.iter() {
            if let Obj::Ref(r) = value
                && !items.iter().any(|(seen, _)| seen == r)
            {
                items.push((*r, value.clone()));
            }
        }
        if items.is_empty() {
            return;
        }
        let doc = self.doc;
        let parsed = crate::pool::parallel_map(items.len(), |i| {
            crate::shading::Shading::parse(doc, &items[i].1)
        });
        for ((r, _), result) in items.into_iter().zip(parsed) {
            if let Ok(shading) = result {
                self.prefetched_shadings.insert(r, shading);
            }
        }
    }

    pub fn build_page_scene(mut self, page: &PageInfo) -> Result<Scene, Error> {
        self.ensure_scope(ResourceScopeId::Page, page.resources.clone());
        if self.doc.source().len() > 1 << 20 {
            self.prefetch_shadings();
        }
        if let Some(raws) = self.raw_flate_contents(page)
            && let Some(scene) =
                crate::content::parallel::build_scene_streaming(self.doc, page, &raws)?
        {
            return Ok(scene);
        }
        let chunks = self.load_content_chunks(page)?;
        let total: usize = chunks.iter().map(|c| c.len()).sum();
        if total >= 8 << 20 {
            let source = self.doc.source();
            let _ = source.advise(crate::sys::Advice::DontNeed, 0..source.len());
        }
        if let Some(options) = crate::content::parallel::options_for_total(total) {
            return crate::content::parallel::build_scene_parallel(self.doc, page, chunks, options);
        }
        if total < 1 << 20 {
            self.prefetch_patterns(page);
            self.reserve_pattern_tables();
        }
        self.scene.nodes[0].bbox = None;
        self.scene.nodes[0].group = page.group;
        let initial = GraphicsState::default();
        let ops = self.execute_content(&chunks, ResourceScopeId::Page, initial, 0)?;
        self.scene.nodes[0].ops = ops;
        self.scene.validate()?;
        Ok(self.scene)
    }

    fn prefetch_patterns(&mut self, page: &PageInfo) {
        let Some(items) = collect_pattern_streams(self.doc, &page.resources) else {
            return;
        };
        if let Some((streams, headers)) = decode_pattern_streams(self.doc, &items) {
            self.prefetched_streams = streams;
            self.prefetched_headers = headers;
        }
    }

    fn reserve_pattern_tables(&mut self) {
        let count = self.prefetched_streams.len();
        if count == 0 {
            return;
        }
        self.scene.nodes.reserve(count + 1);
        self.scene.matrices.reserve(count * 2 + 16);
        self.scene.paints.reserve(count * 4 + 16);
        self.scene.tilings.reserve(count * 2 + 16);
        self.scene.paths.spans.reserve(count * 4 + 16);
        self.scene.paths.verbs.reserve(count * 24);
        self.scene.paths.points.reserve(count * 32);
        self.resource_tables.reserve(count * 2);
        self.node_cache.reserve(count * 2);
        self.patterns.reserve(count);
    }

    pub fn apply_soft_mask_action(
        &mut self,
        state: &mut GraphicsState,
        scope: ResourceScopeId,
        action: &SoftMaskAction,
        ctm: Matrix,
        depth: usize,
    ) -> Result<(), Error> {
        match action {
            SoftMaskAction::None => {
                state.soft_mask = None;
                Ok(())
            }
            SoftMaskAction::Mask { form } => {
                let def = self.get_form_def(*form)?;
                let placement = def.matrix.then(ctm);
                let node = self.build_form_node(&def, scope, state, placement, depth)?;
                state.soft_mask = Some(SoftMask {
                    node,
                    to_node: placement,
                });
                Ok(())
            }
        }
    }
}

const PATTERN_PREFETCH_MIN: usize = 8;
const PATTERN_PREFETCH_WORKERS: usize = 4;
/// Desde cuántos patrones se descomprimen en paralelo. Con las tablas de
/// Flate reutilizadas, unas decenas de flujos pequeños ya pagan los hilos.
const PATTERN_PREFETCH_PARALLEL_MIN: usize = 32;

fn push_pattern_refs(doc: &Document, resources: &Dict, out: &mut Vec<ObjRef>) -> Option<()> {
    let Some(raw) = resources.get(b"Pattern") else {
        return Some(());
    };
    let resolved = doc.deref(raw).ok()?;
    let Obj::Dict(pattern_dict) = resolved else {
        return None;
    };
    for (_, value) in pattern_dict.iter() {
        if let Some(reference) = value.as_ref() {
            out.push(reference);
        }
    }
    Some(())
}

fn collect_pattern_streams(
    doc: &Document,
    resources: &Arc<Dict>,
) -> Option<Vec<(ObjRef, Arc<Stream>)>> {
    resources.get(b"Pattern")?;
    let mut pending = Vec::new();
    push_pattern_refs(doc, resources, &mut pending)?;
    let mut seen = HashSet::new();
    let mut streams = Vec::new();
    while let Some(reference) = pending.pop() {
        if !seen.insert(reference) {
            continue;
        }
        let resolved = doc.resolve(reference).ok()?;
        let Obj::Stream(stream) = resolved else {
            return None;
        };
        let pattern_type = stream.dict.get(b"PatternType")?;
        let pattern_type = doc.deref(pattern_type).ok()?;
        if pattern_type.as_i64() != Some(1) {
            return None;
        }
        if let Some(raw) = stream.dict.get(b"Resources") {
            let resolved = doc.deref(raw).ok()?;
            let Obj::Dict(own) = resolved else {
                return None;
            };
            push_pattern_refs(doc, &own, &mut pending)?;
        }
        streams.push((reference, stream));
    }
    Some(streams)
}

type DecodedItems = Vec<(
    usize,
    Option<(Vec<u8>, crate::content::resources::PatternHeader)>,
)>;

type PrefetchedPatterns = (
    HashMap<ObjRef, Vec<u8>>,
    HashMap<ObjRef, crate::content::resources::PatternHeader>,
);

fn decode_pattern_streams(
    doc: &Document,
    items: &[(ObjRef, Arc<Stream>)],
) -> Option<PrefetchedPatterns> {
    if items.len() < PATTERN_PREFETCH_MIN {
        return None;
    }
    let bytes_total: usize = items
        .iter()
        .map(|(_, stream)| stream.range.end.saturating_sub(stream.range.start) as usize)
        .sum();
    if items.len() < PATTERN_PREFETCH_PARALLEL_MIN && bytes_total < 1 << 20 {
        let mut streams = HashMap::with_capacity(items.len());
        let mut headers = HashMap::with_capacity(items.len());
        for (reference, stream) in items {
            let data = doc.stream_data_vec(stream).ok()?;
            let header = parse_tiling_pattern_header(doc, *reference, stream.clone()).ok()?;
            streams.insert(*reference, data);
            headers.insert(*reference, header);
        }
        return Some((streams, headers));
    }
    let threads = crate::pool::thread_count()
        .min(items.len())
        .min(PATTERN_PREFETCH_WORKERS);
    let next = AtomicUsize::new(0);
    let results: Mutex<DecodedItems> = Mutex::new(Vec::with_capacity(items.len()));
    let work = || {
        let mut local = Vec::new();
        loop {
            let index = next.fetch_add(1, Ordering::Relaxed);
            if index >= items.len() {
                break;
            }
            let (reference, stream) = &items[index];
            let value = doc.stream_data_vec(stream).ok().and_then(|data| {
                let header = parse_tiling_pattern_header(doc, *reference, stream.clone()).ok()?;
                Some((data, header))
            });
            local.push((index, value));
        }
        results.lock().unwrap().extend(local);
    };
    if threads <= 1 {
        work();
    } else {
        std::thread::scope(|scope| {
            for _ in 0..threads {
                let work = &work;
                scope.spawn(work);
            }
        });
    }
    let mut collected = results.into_inner().unwrap();
    collected.sort_unstable_by_key(|(index, _)| *index);
    let mut streams = HashMap::with_capacity(items.len());
    let mut headers = HashMap::with_capacity(items.len());
    for (index, value) in collected {
        let (data, header) = value?;
        let (reference, _) = &items[index];
        streams.insert(*reference, data);
        headers.insert(*reference, header);
    }
    Some((streams, headers))
}
