//! Construcción de la `Scene`, deduplicación de nodos y estado, y caché de
//! recursos.

use crate::color::{Space, cmyk};
use crate::content::deferred;
use crate::content::extgstate::parse_extgstate;
use crate::content::lenient::{Failed, Skips, is_damage};
use crate::content::meshes::{MeshBudget, is_lattice};
use crate::content::optional::{self, OptionalContent};
use crate::content::resources::{
    ExtGStateDef, FontDef, FormDef, FormResources, PaintType, ParsedPattern, PatternHeader,
    ResourceScopeId, SoftMaskAction, parse_color_space_name, parse_color_space_obj, parse_font,
    parse_form_def, parse_pattern_header,
};
use crate::content::room;
use crate::content::state::{
    ColorSpace, ColorValue, ColorValueKey, FontDefId, GraphicsState, PatternColor, PatternColorKey,
    PatternDefId, StateKey, StrokeMap, blend_code, clip_key, line_cap_code, line_join_code,
    matrix_bits, state_key, stroke_key,
};
use crate::document::Document;
use crate::error::Error;
use crate::filters::{Cap, STREAM_LIMIT};
use crate::geom::{Matrix, Rect};
use crate::pages::PageInfo;
use crate::scene::{
    Blend, Clip, ClipId, ImageId, MatrixId, Node, NodeId, Op, Paint, PaintId, PathId, Scene,
    ShadingId, SoftMask, State, StateId, StrokeId, StrokeStyle, Tiling, TilingId,
};
use crate::soft_mask::MaskParams;
use crate::syntax::{Dict, Obj, ObjRef, Stream};
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::sync::Arc;

pub const MAX_DEPTH: usize = 300;

#[derive(Clone)]
pub struct ResourceTable {
    pub dict: Arc<Dict>,
    pub fonts: HashMap<Vec<u8>, FontDefId>,
    pub extgstates: HashMap<Vec<u8>, Arc<ExtGStateDef>>,
    pub patterns: Vec<((Vec<u8>, bool), PatternDefId)>,
    pub colorspaces: HashMap<Vec<u8>, ColorSpace>,
    pub shadings: HashMap<(Vec<u8>, bool), ShadingId>,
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
        /// Los recursos de ese ámbito: al rehacer un trozo en paralelo, la
        /// celda la construye quien no los ha visto.
        resources: Option<Arc<Dict>>,
    },
    Shading {
        ext_gstate: Option<Arc<ExtGStateDef>>,
        shading: ShadingId,
        matrix: Matrix,
        /// El `/Background` del sombreado: al rehacer un trozo en paralelo,
        /// `shading` puede no estar en la escena que se construye.
        background: Option<[f32; 3]>,
    },
}

/// Nodo, matriz y parámetros de la máscara heredada.
type SoftMaskKey = (u32, [u64; 6], Option<Arc<MaskParams>>);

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
    soft_mask: Option<SoftMaskKey>,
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
            fill_space: state.fill_space.clone(),
            fill_color: state.fill_color.key(),
            stroke_space: state.stroke_space.clone(),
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
                .map(|m| (m.node.0, matrix_bits(m.to_node), m.params.clone())),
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

/// Estado inicial de un formulario y su clave de caché. Tiene marco propio para
/// que los temporales no queden en la pila durante la recursión.
#[inline(never)]
fn form_inputs(
    def: &FormDef,
    effective_scope: ResourceScopeId,
    parent_state: &GraphicsState,
    placement: Matrix,
) -> (NodeKey, Box<GraphicsState>) {
    let mut initial = Box::new(parent_state.clone());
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
                params: mask.params.clone(),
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
    (key, initial)
}

pub struct Builder<'d> {
    pub doc: &'d Document,
    pub scene: Scene,
    /// Capas ocultas, leídas la primera vez que hacen falta.
    optional_content: Option<OptionalContent>,
    resource_tables: HashMap<ResourceScopeId, ResourceTable>,
    /// La clave dice además si es de una máscara de luminosidad, donde CMYK se
    /// convierte de otra forma; igual en las otras cachés con color.
    node_cache: HashMap<(NodeKey, bool), NodeId>,
    /// Hasta qué escala valen las cajas de los nodos de formulario.
    pub(crate) room: room::Room,
    state_cache: HashMap<StateKey, StateId>,
    last_matrix: Option<(Matrix, MatrixId)>,
    last_paint: Option<(Paint, PaintId)>,
    last_tiling: Option<(Tiling, TilingId)>,
    last_state: Option<(State, StateId)>,
    clip_cache: HashMap<crate::content::state::ClipKey, ClipId>,
    transfers: super::soft_mask::TransferTables,
    stroke_cache: StrokeMap<StrokeId>,
    active: Vec<ObjRef>,
    forms: HashMap<ObjRef, Arc<FormDef>>,
    fonts: Vec<FontDef>,
    font_refs: HashMap<ObjRef, FontDefId>,
    patterns: Vec<PatternInfo>,
    shading_refs: HashMap<(ObjRef, bool), ShadingId>,
    image_refs: HashMap<(ObjRef, bool), Option<ImageId>>,
    /// Las plantillas pendientes ya puestas en la escena, por objeto y color.
    pub(crate) stencil_refs: HashMap<(ObjRef, [u32; 3]), ImageId>,
    /// El trazado de cada plantilla con patrón o degradado; `None` si no pinta.
    pub(crate) stencil_paths: HashMap<ObjRef, Option<PathId>>,
    /// Si lo de ahora son anotaciones, los bytes de imagen que han leído.
    pub(crate) annotation_bytes: Option<usize>,
    prefetched_streams: HashMap<ObjRef, Vec<u8>>,
    prefetched_headers: HashMap<ObjRef, crate::content::resources::PatternHeader>,
    /// Bytes de contenido descomprimido que se están ejecutando.
    live_content: usize,
    prefetched_shadings: HashMap<ObjRef, crate::shading::Shading>,
    /// Vértices de retícula que la página lleva.
    pub(crate) meshes: MeshBudget,
    /// Texto pintado glifo a glifo: trazados, recorte y topes.
    pub(crate) text: crate::content::embedded_text::OutlineText,
    /// Fallos del fichero ya perdonados y el primero de ellos.
    pub(crate) skips: Skips,
    /// Nodos a los que les falta algo, con cuánto se saltó al construirlos.
    pub(crate) torn_nodes: HashMap<NodeId, u32>,
    /// Recursos que ya fallaron, con su error.
    pub(crate) failed: HashMap<Failed, Error>,
    /// Máscaras suaves que no se pudieron construir enteras.
    pub(crate) broken_masks: HashMap<ObjRef, Option<Error>>,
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
            stencil_refs: HashMap::new(),
            stencil_paths: HashMap::new(),
            annotation_bytes: None,
            optional_content: None,
            resource_tables: HashMap::new(),
            node_cache: HashMap::new(),
            room: room::Room::default(),
            state_cache: HashMap::new(),
            last_matrix: Some((Matrix::identity(), MatrixId(0))),
            last_paint: None,
            last_tiling: None,
            last_state: None,
            clip_cache: HashMap::new(),
            transfers: Default::default(),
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
            live_content: 0,
            skips: Skips::default(),
            failed: HashMap::new(),
            torn_nodes: HashMap::new(),
            broken_masks: HashMap::new(),
            prefetched_shadings: HashMap::new(),
            meshes: Default::default(),
            text: Default::default(),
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

    pub(crate) fn category_dict(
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
        self.remembered_name("Font", scope, name, |b| b.read_font(scope, name))
    }

    fn read_font(&mut self, scope: ResourceScopeId, name: &[u8]) -> Result<FontDefId, Error> {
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
        let def = self.remembered(reference, |b| parse_font(b.doc, &raw))?;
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
        let def = Arc::new(parse_extgstate(self.doc, raw, &mut self.transfers)?);
        if let Some(table) = self.resource_tables.get_mut(&scope) {
            table.extgstates.insert(name.to_vec(), def.clone());
        }
        Ok(def)
    }

    /// `/OC`: indica si ese grupo o pertenencia está oculto.
    pub fn is_hidden(&mut self, object: &Obj) -> bool {
        let doc = self.doc;
        self.optional_content
            .get_or_insert_with(|| OptionalContent::load(doc))
            .is_hidden(doc, object)
    }

    /// `BDC /OC /nombre`: el nombre se busca en `/Properties`. Si falta, se ve.
    pub fn hidden_properties(
        &mut self,
        scope: ResourceScopeId,
        name: &[u8],
    ) -> Result<bool, Error> {
        let object = self
            .category_dict(scope, b"Properties")?
            .and_then(|dict| dict.get(name).cloned());
        Ok(object.is_some_and(|object| self.is_hidden(&object)))
    }

    pub fn get_colorspace(
        &mut self,
        scope: ResourceScopeId,
        name: &[u8],
    ) -> Result<ColorSpace, Error> {
        self.remembered_name("ColorSpace", scope, name, |b| {
            b.read_colorspace(scope, name)
        })
    }

    fn read_colorspace(
        &mut self,
        scope: ResourceScopeId,
        name: &[u8],
    ) -> Result<ColorSpace, Error> {
        if let Some(cs) = self
            .resource_tables
            .get(&scope)
            .and_then(|t| t.colorspaces.get(name))
        {
            return Ok(cs.clone());
        }
        let Some(dict) = self.category_dict(scope, b"ColorSpace")? else {
            return parse_color_space_name(name);
        };
        let cs = match dict.get(name) {
            Some(raw) => parse_color_space_obj(self.doc, raw)?,
            None => parse_color_space_name(name)?,
        };
        if let Some(table) = self.resource_tables.get_mut(&scope) {
            table.colorspaces.insert(name.to_vec(), cs.clone());
        }
        Ok(cs)
    }

    pub fn get_shading(&mut self, scope: ResourceScopeId, name: &[u8]) -> Result<ShadingId, Error> {
        self.remembered_name("Shading", scope, name, |b| b.read_shading(scope, name))
    }

    fn read_shading(&mut self, scope: ResourceScopeId, name: &[u8]) -> Result<ShadingId, Error> {
        if let Some(&id) = self
            .resource_tables
            .get(&scope)
            .and_then(|t| t.shadings.get(&(name.to_vec(), cmyk::device_formula())))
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
            table
                .shadings
                .insert((name.to_vec(), cmyk::device_formula()), id);
        }
        Ok(id)
    }

    pub fn get_shading_from_obj(&mut self, raw: &Obj) -> Result<ShadingId, Error> {
        let reference = raw.as_ref();
        let formula = cmyk::device_formula() && self.formula_matters(raw);
        if let Some(r) = reference
            && let Some(&id) = self.shading_refs.get(&(r, formula))
        {
            return Ok(id);
        }
        // Lo anticipado se convirtió con los colores de la página.
        let prefetched = reference
            .filter(|_| !formula)
            .and_then(|r| self.prefetched_shadings.remove(&r));
        let shading = self.meshes.take(self.doc, raw, prefetched)?;
        let id = self.scene.add_shading(shading);
        if let Some(r) = reference {
            self.shading_refs.insert((r, formula), id);
        }
        Ok(id)
    }

    /// `Space::formula_matters` del diccionario de `raw`, imagen o sombreado.
    fn formula_matters(&self, raw: &Obj) -> bool {
        let Ok(resolved) = self.doc.deref(raw) else {
            return true;
        };
        let stream = resolved.as_stream().map(|stream| &stream.dict);
        let dict = stream.or_else(|| resolved.as_dict());
        dict.is_none_or(|dict| Space::formula_matters(self.doc, dict))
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
        self.remembered(reference, |b| b.read_form_def(reference))
    }

    fn read_form_def(&mut self, reference: ObjRef) -> Result<Arc<FormDef>, Error> {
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
        let formula = cmyk::device_formula() && self.formula_matters(&Obj::Ref(reference));
        let key = (reference, formula);
        if let Some(&id) = self.image_refs.get(&key) {
            // `None`: ya se intentó y está rota; no se vuelve a decodificar.
            return id.ok_or(Error::Missing("XObject Image roto"));
        }
        let loaded = self.load_image_id(reference);
        if loaded.as_ref().map_err(is_damage).err() != Some(false) {
            self.image_refs.insert(key, loaded.as_ref().ok().copied());
        }
        loaded
    }

    fn load_image_id(&mut self, reference: ObjRef) -> Result<ImageId, Error> {
        let resolved = self.doc.resolve(reference)?;
        let stream = resolved
            .as_stream()
            .cloned()
            .map(Arc::new)
            .ok_or_else(|| Error::Invalid("XObject Image no es un flujo".into()))?;
        let image =
            deferred::placeholder(self.doc, reference, stream, self.annotation_bytes.as_mut())?;
        Ok(self.scene.add_image(image))
    }

    /// Si se está construyendo ya el formulario `object`.
    pub(crate) fn is_active(&self, object: ObjRef) -> bool {
        self.active.contains(&object)
    }

    pub fn get_pattern_def(
        &mut self,
        scope: ResourceScopeId,
        name: &[u8],
    ) -> Result<PatternDefId, Error> {
        self.remembered_name("Pattern", scope, name, |b| b.read_pattern_def(scope, name))
    }

    fn read_pattern_def(
        &mut self,
        scope: ResourceScopeId,
        name: &[u8],
    ) -> Result<PatternDefId, Error> {
        if let Some(id) = self
            .resource_tables
            .get(&scope)
            .and_then(|t| {
                let formula = cmyk::device_formula();
                let same = |((key, of), _): &&((Vec<u8>, bool), PatternDefId)| {
                    key.as_slice() == name && *of == formula
                };
                t.patterns.iter().find(same)
            })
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
            None => match raw.as_ref() {
                Some(r) => self.remembered(r, |b| parse_pattern_header(b.doc, raw))?,
                None => parse_pattern_header(self.doc, raw)?,
            },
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
                self.add_tiling_pattern(header, effective_scope)
            }
            ParsedPattern::Shading {
                shading,
                matrix,
                ext_gstate,
            } => self.add_shading_pattern(&shading, matrix, ext_gstate)?,
        };
        if let Some(table) = self.resource_tables.get_mut(&scope) {
            table
                .patterns
                .push(((name.to_vec(), cmyk::device_formula()), id));
        }
        Ok(id)
    }

    fn add_tiling_pattern(
        &mut self,
        header: PatternHeader,
        scope: ResourceScopeId,
    ) -> PatternDefId {
        let id = PatternDefId(self.patterns.len() as u32);
        let table = self.resource_tables.get(&scope);
        self.patterns.push(PatternInfo::Tiling {
            object: header.object,
            stream: header.stream,
            bbox: header.stream_bbox,
            x_step: header.x_step,
            y_step: header.y_step,
            matrix: header.matrix,
            paint_type: header.paint_type,
            effective_scope: scope,
            resources: table.map(|table| table.dict.clone()),
        });
        id
    }

    fn add_shading_pattern(
        &mut self,
        shading: &Obj,
        matrix: Matrix,
        ext_gstate: Option<Obj>,
    ) -> Result<PatternDefId, Error> {
        let shading = self.get_shading_from_obj(shading)?;
        let ext_gstate = match ext_gstate {
            Some(obj) => Some(Arc::new(parse_extgstate(
                self.doc,
                &obj,
                &mut self.transfers,
            )?)),
            None => None,
        };
        let background = self.scene.shadings[shading.index()].background;
        let id = PatternDefId(self.patterns.len() as u32);
        self.patterns.push(PatternInfo::Shading {
            background,
            shading,
            matrix,
            ext_gstate,
        });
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
        let (key, initial) = form_inputs(def, effective_scope, parent_state, placement);
        let key = (key, cmyk::device_formula());
        let outer = self.room.enter(placement);
        if let Some(&id) = self.node_cache.get(&key)
            && self.room.fits(id)
        {
            self.room.leave(outer);
            self.reuse_node(id);
            return Ok(id);
        }
        // Un error perdonado sigue: la escala vuelve a ser la de fuera.
        if depth > MAX_DEPTH {
            self.room.leave(outer);
            return Err(Error::Invalid(format!(
                "más de {MAX_DEPTH} niveles de anidamiento"
            )));
        }
        if self.active.contains(&def.object) {
            self.room.leave(outer);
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
        let before = self.skips.count();
        let source = (def.object, &*def.stream);
        let boxed = self.room.boxed();
        let result = self.execute_stream(source, None, effective_scope, initial, depth);
        self.active.pop();
        self.room.mark(boxed, node_id);
        self.room.leave(outer);
        self.built_node(node_id, before);
        let ops = result?;
        self.scene.nodes[node_id.index()].ops = ops;
        self.node_cache.insert(key, node_id);
        Ok(node_id)
    }

    /// Lo que hace falta para construir la celda, con sus recursos a mano.
    fn tiling_cell(
        &mut self,
        def_id: PatternDefId,
    ) -> Result<(ObjRef, Arc<Stream>, Rect, PaintType, ResourceScopeId), Error> {
        let PatternInfo::Tiling {
            object,
            stream,
            bbox,
            paint_type,
            effective_scope,
            resources,
            ..
        } = self.pattern_info(def_id).clone()
        else {
            return Err(Error::Invalid(
                "un patrón de sombreado no tiene celda".into(),
            ));
        };
        if let Some(dict) = resources {
            self.ensure_scope(effective_scope, dict);
        }
        Ok((object, stream, bbox, paint_type, effective_scope))
    }

    pub fn build_pattern_cell(
        &mut self,
        def_id: PatternDefId,
        color: Option<PatternColor>,
        depth: usize,
    ) -> Result<NodeId, Error> {
        let (object, stream, bbox, paint_type, effective_scope) = self.tiling_cell(def_id)?;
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
        let key = (key, cmyk::device_formula());
        if let Some(&id) = self.node_cache.get(&key) {
            self.reuse_node(id);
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
        let mut initial = Box::new(GraphicsState::default());
        if paint_type == PaintType::Uncolored {
            let chosen = color.expect("color comprobado");
            initial.fill_space = ColorSpace::Device(chosen.space);
            initial.fill_color = ColorValue::Rgb(chosen.rgb);
            initial.stroke_space = ColorSpace::Device(chosen.space);
            initial.stroke_color = ColorValue::Rgb(chosen.rgb);
        }
        self.active.push(object);
        let decoded = self.prefetched_streams.remove(&object);
        let before = self.skips.count();
        let source = (object, &*stream);
        // La celda se repite a la escala del patrón: sin cajas dentro.
        let outer = self.room.unknown();
        let result = self.execute_stream(source, decoded, effective_scope, initial, depth);
        self.room.leave(outer);
        self.active.pop();
        self.built_node(node_id, before);
        let ops = result?;
        self.scene.nodes[node_id.index()].ops = ops;
        self.node_cache.insert(key, node_id);
        Ok(node_id)
    }

    /// Descomprime un flujo de contenido. Junto con los que aún se están
    /// ejecutando no puede pasar de `STREAM_LIMIT`, que acota la memoria.
    fn load_content(&mut self, stream: &Stream) -> Result<Vec<u8>, Error> {
        let left = STREAM_LIMIT.saturating_sub(self.live_content);
        let data = self.doc.stream_data_capped(stream, Cap::strict(left))?;
        self.live_content += data.len();
        Ok(data)
    }

    /// Ejecuta el contenido de un formulario o de una celda de patrón, ya
    /// descomprimido (`decoded`) o por descomprimir.
    fn execute_stream(
        &mut self,
        (object, stream): (ObjRef, &Stream),
        decoded: Option<Vec<u8>>,
        scope: ResourceScopeId,
        initial: Box<GraphicsState>,
        depth: usize,
    ) -> Result<Vec<Op>, Error> {
        let bytes = match decoded {
            Some(bytes) => bytes,
            // Un flujo que no se descomprime se intenta una sola vez.
            None => self.remembered_content(object, |b| b.load_content(stream))?,
        };
        self.note_partial(stream);
        let len = bytes.len();
        let ops = self.execute_content(&[bytes], scope, initial, depth);
        self.live_content = self.live_content.saturating_sub(len);
        ops
    }

    fn load_content_at(&mut self, reference: ObjRef) -> Result<Vec<u8>, Error> {
        let resolved = self.doc.resolve(reference)?;
        let stream = resolved
            .as_stream()
            .ok_or_else(|| Error::Invalid("Contents no es un flujo".into()))?;
        let content = self.load_content(stream)?;
        self.note_partial(stream);
        Ok(content)
    }

    fn load_content_chunks(&mut self, page: &PageInfo) -> Result<Vec<Vec<u8>>, Error> {
        let mut chunks = Vec::with_capacity(page.contents.len());
        for reference in &page.contents {
            // Un flujo ilegible no se lleva los demás.
            match self.load_content_at(*reference) {
                Ok(chunk) => chunks.push(chunk),
                Err(error) => self.forgive(error)?,
            }
        }
        if chunks.is_empty() {
            self.skips.check_something_drawn(&mut self.scene)?;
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
        crate::content::parallel::build_scene_parallel(self.doc, page, chunks, options, self.skips)
    }

    pub fn build_page_scene_with_options_stats(
        mut self,
        page: &PageInfo,
        options: crate::content::ParallelOptions,
    ) -> Result<(Scene, crate::content::ParallelStats), Error> {
        self.ensure_scope(ResourceScopeId::Page, page.resources.clone());
        let chunks = self.load_content_chunks(page)?;
        crate::content::parallel::build_scene_parallel_stats(
            self.doc, page, chunks, options, self.skips,
        )
    }

    /// Devuelve los flujos en bruto si todo el contenido son FlateDecode sin
    /// predictor y suficientemente grandes para ir en flujo.
    pub(crate) fn raw_flate_contents<'a>(&'a self, page: &PageInfo) -> Option<Vec<&'a [u8]>> {
        const STREAM_MIN_COMPRESSED: usize = 8 << 20;
        if page.contents.is_empty() || optional::is_declared(self.doc) {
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
        // Cada retícula puede llenar ella sola el tope: con muchas, de una en una.
        let mut lattices = 0;
        items.retain(|(_, value)| {
            !is_lattice(self.doc, value) || {
                lattices += 1;
                lattices <= LARGE_SHADINGS_AT_ONCE
            }
        });
        if items.is_empty() {
            return;
        }
        let doc = self.doc;
        let (large, small): (Vec<_>, Vec<_>) = items
            .into_iter()
            .partition(|(_, value)| stream_len(doc, value) >= LARGE_SHADING_STREAM);
        let parsed = crate::pool::parallel_map(small.len(), |i| {
            crate::shading::Shading::parse(doc, &small[i].1)
        });
        let large_parsed = parse_large_shadings(doc, &large);
        let results = small
            .into_iter()
            .zip(parsed)
            .chain(large.into_iter().zip(large_parsed));
        for ((r, _), result) in results {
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
            return crate::content::parallel::build_scene_parallel(
                self.doc, page, chunks, options, self.skips,
            );
        }
        if total < 1 << 20 {
            self.prefetch_patterns(page);
            self.reserve_pattern_tables();
        }
        self.scene.nodes[0].bbox = None;
        self.scene.nodes[0].group = page.group;
        let initial = GraphicsState::default();
        let ops = self.execute_content(&chunks, ResourceScopeId::Page, Box::new(initial), 0)?;
        self.scene.nodes[0].ops = ops;
        self.skips.check_something_drawn(&mut self.scene)?;
        self.scene.validate()?;
        Ok(self.scene)
    }

    fn prefetch_patterns(&mut self, page: &PageInfo) {
        if let Some((streams, headers)) =
            crate::content::prefetch::prefetch_pattern_streams(self.doc, &page.resources)
        {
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
            SoftMaskAction::Broken => {
                state.soft_mask = Some(self.blank_mask());
                Ok(())
            }
            SoftMaskAction::Mask { form, params } => {
                let luminosity = MaskParams::luminosity(params.as_deref());
                let _formula = cmyk::use_device_formula(luminosity);
                let built = self.whole_mask(*form, state, scope, ctm, depth)?;
                state.soft_mask = Some(match built {
                    Some((node, to_node)) => SoftMask {
                        node,
                        to_node,
                        params: params.clone(),
                    },
                    None => self.blank_mask(),
                });
                Ok(())
            }
        }
    }
}

/// Flujos de sombreado a partir de este tamaño comprimido se infla cada uno en
/// paralelo por dentro y se leen de [`LARGE_SHADINGS_AT_ONCE`] en
/// [`LARGE_SHADINGS_AT_ONCE`].
const LARGE_SHADING_STREAM: usize = 8 << 20;

/// El inflado en paralelo no llena los núcleos (la cadena tiene tramos en
/// serie), así que dos a la vez acaban antes que uno detrás de otro. Más
/// sumarían memoria en vuelo sin núcleos que usar.
const LARGE_SHADINGS_AT_ONCE: usize = 2;

/// Lee los sombreados grandes por grupos, el primero de cada grupo en el hilo
/// que llama; los resultados van en el orden de `items`.
fn parse_large_shadings(
    doc: &Document,
    items: &[(ObjRef, Obj)],
) -> Vec<Result<crate::shading::Shading, Error>> {
    let parse = |(_, value): &(ObjRef, Obj)| crate::shading::Shading::parse(doc, value);
    let at_once = LARGE_SHADINGS_AT_ONCE.min(crate::pool::thread_count());
    let mut parsed = Vec::with_capacity(items.len());
    for group in items.chunks(at_once) {
        std::thread::scope(|scope| {
            let rest: Vec<_> = group[1..]
                .iter()
                .map(|item| scope.spawn(move || parse(item)))
                .collect();
            parsed.push(parse(&group[0]));
            for handle in rest {
                parsed.push(
                    handle
                        .join()
                        .unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
                );
            }
        });
    }
    parsed
}

/// Bytes comprimidos del flujo de `value`, o 0 si no es un flujo.
fn stream_len(doc: &Document, value: &Obj) -> usize {
    doc.deref(value)
        .ok()
        .and_then(|obj| {
            obj.as_stream()
                .and_then(|stream| doc.raw_stream(stream).ok().map(<[u8]>::len))
        })
        .unwrap_or(0)
}

#[cfg(test)]
mod large_shading_tests {
    use super::{Document, Obj, ObjRef, parse_large_shadings};
    use crate::shading::ShadingKind;

    fn document(bodies: &[String]) -> Document {
        let mut all = vec![
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [] /Count 0 >>".to_string(),
        ];
        all.extend_from_slice(bodies);
        let mut pdf = String::from("%PDF-1.4\n");
        let mut table = format!("xref\n0 {}\n0000000000 65535 f \n", all.len() + 1);
        for (i, body) in all.iter().enumerate() {
            table.push_str(&format!("{:010} 00000 n \n", pdf.len()));
            pdf.push_str(&format!("{} 0 obj\n{body}\nendobj\n", i + 1));
        }
        let start = pdf.len();
        pdf.push_str(&table);
        pdf.push_str(&format!(
            "trailer\n<< /Root 1 0 R /Size {} >>\nstartxref\n{start}\n%%EOF\n",
            all.len() + 1
        ));
        Document::from_bytes(pdf.into_bytes()).unwrap()
    }

    #[test]
    fn concurrent_reading_keeps_order_and_errors() {
        let axial = |x: u32| {
            format!(
                "<< /ShadingType 2 /ColorSpace /DeviceGray /Coords [0 0 {x} 0] \
                 /Function << /FunctionType 2 /Domain [0 1] /N 1 >> >>"
            )
        };
        let bodies = [
            axial(1),
            axial(2),
            "<< /ShadingType 9 >>".to_string(),
            axial(4),
            axial(5),
        ];
        let doc = document(&bodies);
        let items: Vec<(ObjRef, Obj)> = (3..8)
            .map(|num| ObjRef { num, r#gen: 0 })
            .map(|r| (r, Obj::Ref(r)))
            .collect();
        let ends: Vec<Option<f64>> = parse_large_shadings(&doc, &items)
            .into_iter()
            .map(|parsed| match parsed.map(|s| s.kind) {
                Ok(ShadingKind::Axial { coords, .. }) => Some(coords[2]),
                _ => None,
            })
            .collect();
        assert_eq!(ends, [Some(1.0), Some(2.0), None, Some(4.0), Some(5.0)]);
    }
}
