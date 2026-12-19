//! Árbol de páginas y herencia de atributos de página.

mod index;

use crate::document::Document;
use crate::error::Error;
use crate::geom::Rect;
use crate::scene::Group;
use crate::syntax::{Dict, Obj, ObjRef};
pub use index::ChainProfile;
use index::{ChainIndex, Indexed, PageIndex, Probe};
use std::sync::{Arc, OnceLock};

/// Secuencias de objetos distintas que el recorrido sin índice puede tocar antes
/// de construir el índice estructural. En `infinito`, leer 128 secuencias cuesta
/// unos 31 ms y construir el índice unos 200 ms.
const INDEX_STREAM_THRESHOLD: usize = 128;

/// Coste medido del recorrido seguro por nodo de la cadena en `infinito`
/// (con la carga de su caché de object streams): página 1000, 154 µs por nodo;
/// página 100, 424 µs por nodo. Se usa la menor (154 µs = 154 000 ns), la
/// estimación más prudente de las dos: subestima el ahorro.
const SAFE_WALK_NS_PER_NODE: u64 = 154_000;
/// Coste medido de construir el índice de cadena con todos los hilos en
/// `infinito` (10 núcleos, carga 7-10): mínimo 52 ms, mediana 53 ms. Se usa
/// algo más que la mediana, 55 ms, la estimación más prudente.
const CHAIN_BUILD_NS: u64 = 55_000_000;
/// Margen: el índice debe costar al menos la mitad que el recorrido seguro.
const CHAIN_BUILD_MARGIN: u64 = 2;

/// Giro de la página en sentido horario.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Rotate {
    #[default]
    Deg0,
    Deg90,
    Deg180,
    Deg270,
}

impl Rotate {
    /// Grados en sentido horario: 0, 90, 180 o 270.
    pub fn degrees(self) -> u16 {
        match self {
            Rotate::Deg0 => 0,
            Rotate::Deg90 => 90,
            Rotate::Deg180 => 180,
            Rotate::Deg270 => 270,
        }
    }
}

/// Una página, con la herencia ya resuelta.
#[derive(Debug, Clone)]
pub struct PageInfo {
    pub media_box: Rect,
    pub rotate: Rotate,
    pub user_unit: f64,
    pub resources: Arc<Dict>,
    pub contents: Vec<ObjRef>,
    pub group: Option<Group>,
}

/// Árbol de páginas de un documento.
pub struct PageTree {
    root: ObjRef,
    count: u32,
    index: OnceLock<Option<Arc<PageIndex>>>,
    chain: OnceLock<Option<Arc<ChainIndex>>>,
}

fn parse_rect(doc: &Document, value: &Obj) -> Result<Rect, Error> {
    let obj = doc.deref(value)?;
    let array = obj
        .as_array()
        .ok_or_else(|| Error::Invalid("MediaBox no es array".into()))?;
    if array.len() != 4 {
        return Err(Error::Invalid("MediaBox con longitud distinta de 4".into()));
    }
    let mut values = [0.0f64; 4];
    for (i, item) in array.iter().enumerate() {
        let n = doc.deref(item)?;
        let v = n
            .as_f64()
            .ok_or_else(|| Error::Invalid("MediaBox con valor no numérico".into()))?;
        if !v.is_finite() {
            return Err(Error::Invalid("MediaBox no finito".into()));
        }
        values[i] = v;
    }
    Ok(Rect::new(values[0], values[1], values[2], values[3]))
}

fn parse_rotate(doc: &Document, value: &Obj) -> Result<Rotate, Error> {
    let obj = doc.deref(value)?;
    let n = obj
        .as_i64()
        .ok_or_else(|| Error::Invalid("Rotate no es entero".into()))?;
    if n % 90 != 0 {
        return Err(Error::Invalid("Rotate no es múltiplo de 90".into()));
    }
    match n.rem_euclid(360) {
        0 => Ok(Rotate::Deg0),
        90 => Ok(Rotate::Deg90),
        180 => Ok(Rotate::Deg180),
        270 => Ok(Rotate::Deg270),
        _ => Err(Error::Invalid("Rotate no válido".into())),
    }
}

fn parse_resources(doc: &Document, value: &Obj) -> Result<Arc<Dict>, Error> {
    let obj = doc.deref(value)?;
    match obj {
        Obj::Dict(d) => Ok(d),
        _ => Err(Error::Invalid("Resources no es diccionario".into())),
    }
}

fn group_optional(doc: &Document, dict: &Dict, key: &[u8]) -> Result<Option<Obj>, Error> {
    let Some(raw) = dict.get(key) else {
        return Ok(None);
    };
    let resolved = doc.deref(raw)?;
    if matches!(resolved, Obj::Null) {
        Ok(None)
    } else {
        Ok(Some(resolved))
    }
}

/// Analiza un `/Group` de transparencia. Un valor nulo o ausente no es grupo.
pub(crate) fn parse_group_value(
    doc: &Document,
    value: Option<&Obj>,
) -> Result<Option<Group>, Error> {
    let Some(raw) = value else {
        return Ok(None);
    };
    let resolved = doc.deref(raw)?;
    let dict = match resolved {
        Obj::Null => return Ok(None),
        Obj::Dict(d) => d,
        _ => return Err(Error::Invalid("Group no es diccionario".into())),
    };
    let s = group_optional(doc, &dict, b"S")?.ok_or(Error::Missing("Group /S"))?;
    let name = s
        .as_name()
        .ok_or_else(|| Error::Invalid("Group /S no es nombre".into()))?;
    if name != b"Transparency" {
        return Err(Error::Unsupported(format!(
            "Group /S /{}",
            String::from_utf8_lossy(name)
        )));
    }
    let isolated = match group_optional(doc, &dict, b"I")? {
        None => false,
        Some(v) => v
            .as_bool()
            .ok_or_else(|| Error::Invalid("Group /I no es booleano".into()))?,
    };
    let knockout = match group_optional(doc, &dict, b"K")? {
        None => false,
        Some(v) => v
            .as_bool()
            .ok_or_else(|| Error::Invalid("Group /K no es booleano".into()))?,
    };
    Ok(Some(Group { isolated, knockout }))
}

fn parse_user_unit(doc: &Document, dict: &Dict) -> Result<f64, Error> {
    let Some(value) = dict.get(b"UserUnit") else {
        return Ok(1.0);
    };
    let obj = doc.deref(value)?;
    if matches!(obj, Obj::Null) {
        return Ok(1.0);
    }
    let n = obj
        .as_f64()
        .ok_or_else(|| Error::Invalid("UserUnit no es numérico".into()))?;
    if !n.is_finite() || n <= 0.0 {
        return Err(Error::Invalid("UserUnit no positivo".into()));
    }
    Ok(n)
}

fn collect_contents(doc: &Document, array: &[Obj]) -> Result<Vec<ObjRef>, Error> {
    let mut out = Vec::with_capacity(array.len());
    for item in array {
        match item {
            Obj::Ref(r) => {
                let _ = doc.resolve(*r)?;
                out.push(*r);
            }
            _ => {
                return Err(Error::Invalid(
                    "elemento de Contents no es referencia".into(),
                ));
            }
        }
    }
    Ok(out)
}

fn parse_contents(doc: &Document, dict: &Dict) -> Result<Vec<ObjRef>, Error> {
    let Some(value) = dict.get(b"Contents") else {
        return Ok(Vec::new());
    };
    match value {
        Obj::Null => Ok(Vec::new()),
        Obj::Ref(r) => match doc.resolve(*r)? {
            Obj::Stream(_) => Ok(vec![*r]),
            Obj::Array(a) => collect_contents(doc, &a),
            Obj::Null => Ok(Vec::new()),
            _ => Err(Error::Invalid("Contents no es flujo ni array".into())),
        },
        Obj::Array(a) => collect_contents(doc, a),
        _ => Err(Error::Invalid("Contents no válido".into())),
    }
}

impl PageTree {
    /// Recorre el documento y construye el árbol de páginas.
    pub fn open(doc: &Document) -> Result<Self, Error> {
        let trailer = doc.trailer()?;
        let root_ref = trailer
            .get(b"Root")
            .ok_or(Error::Missing("Root"))?
            .as_ref()
            .ok_or_else(|| Error::Invalid("Root no es referencia".into()))?;
        let catalog = doc.resolve(root_ref)?;
        let catalog_dict = catalog
            .as_dict()
            .ok_or_else(|| Error::Invalid("catálogo no es diccionario".into()))?;
        let root = catalog_dict
            .get(b"Pages")
            .ok_or(Error::Missing("Pages"))?
            .as_ref()
            .ok_or_else(|| Error::Invalid("Pages no es referencia".into()))?;
        let root_obj = doc.resolve(root)?;
        let root_dict = root_obj
            .as_dict()
            .ok_or_else(|| Error::Invalid("nodo raíz de páginas no es diccionario".into()))?;
        let count_obj = root_dict.get(b"Count").ok_or(Error::Missing("Count"))?;
        let count_val = doc.deref(count_obj)?;
        let count = count_val
            .as_i64()
            .and_then(|n| u32::try_from(n).ok())
            .ok_or_else(|| Error::Invalid("Count no válido".into()))?;
        Ok(Self {
            root,
            count,
            index: OnceLock::new(),
            chain: OnceLock::new(),
        })
    }

    /// Número de páginas del documento.
    pub fn len(&self) -> u32 {
        self.count
    }

    /// Indica si el documento no tiene páginas.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Devuelve la página número `number`, empezando en 1.
    pub fn page(&self, doc: &Document, number: u32) -> Result<PageInfo, Error> {
        if number == 0 || number > self.count {
            return Err(Error::Invalid(format!(
                "página {number} fuera de rango (1..={})",
                self.count
            )));
        }
        if let Some(slot) = self.chain.get() {
            if let Some(chain) = slot {
                return chain.page_info(doc, number);
            }
        } else if self.chain_pays_off(number) {
            let slot = self
                .chain
                .get_or_init(|| ChainIndex::build(doc, self.root, self.count).map(Arc::new));
            if let Some(chain) = slot {
                return chain.page_info(doc, number);
            }
        }
        if let Some(slot) = self.index.get() {
            return match slot {
                Some(index) => self.page_indexed(doc, number, index),
                None => self.page_plain(doc, number),
            };
        }
        let mut tracker = StreamTracker::new(INDEX_STREAM_THRESHOLD);
        match self.page_normal(doc, number, Some(&mut tracker))? {
            WalkResult::Page(page) => Ok(page),
            WalkResult::Build => {
                let built = PageIndex::build(doc).map(Arc::new);
                let slot = self.index.get_or_init(|| built);
                match slot {
                    Some(index) => self.page_indexed(doc, number, index),
                    None => self.page_plain(doc, number),
                }
            }
        }
    }

    /// Construye de nuevo el índice de cadena, sin guardarlo, y devuelve el
    /// reparto de su tiempo; `None` si el árbol no es una cadena. Solo para
    /// medir: `page` construye el índice cuando le compensa.
    #[doc(hidden)]
    pub fn chain_profile(&self, doc: &Document) -> Option<ChainProfile> {
        let probe = Probe::new();
        ChainIndex::build_probed(doc, self.root, self.count, Some(&probe))?;
        Some(probe.finish())
    }

    fn chain_pays_off(&self, number: u32) -> bool {
        // En una cadena el camino seguro visita `number` nodos; en cualquier
        // árbol no pasa de `count`. La menor de las dos cotas es la prudente.
        let nodes = u64::from(number.min(self.count));
        let safe_walk_ns = nodes.saturating_mul(SAFE_WALK_NS_PER_NODE);
        let build_ns = CHAIN_BUILD_NS.saturating_mul(CHAIN_BUILD_MARGIN);
        safe_walk_ns > build_ns && self.count > 1
    }

    fn page_plain(&self, doc: &Document, number: u32) -> Result<PageInfo, Error> {
        match self.page_normal(doc, number, None)? {
            WalkResult::Page(page) => Ok(page),
            WalkResult::Build => unreachable!("sin rastreador no se construye el índice"),
        }
    }

    fn page_normal(
        &self,
        doc: &Document,
        number: u32,
        mut tracker: Option<&mut StreamTracker>,
    ) -> Result<WalkResult, Error> {
        let limit = doc.object_count().max(1);
        let mut steps = 0usize;
        let mut current_ref = self.root;
        let mut current_obj: Option<Obj> = None;
        let mut remaining = number;
        let mut inherited_media: Option<Rect> = None;
        let mut inherited_rotate: Option<Rotate> = None;
        let mut inherited_resources: Option<Arc<Dict>> = None;

        loop {
            steps += 1;
            if steps > limit {
                return Err(Error::Invalid("ciclo en el árbol de páginas".into()));
            }
            let node_obj = match current_obj.take() {
                Some(obj) => obj,
                None => {
                    if let Some(active) = tracker.as_deref_mut()
                        && active.touch(doc, current_ref)
                    {
                        return Ok(WalkResult::Build);
                    }
                    doc.resolve(current_ref)?
                }
            };
            let node_dict = node_obj.as_dict().ok_or_else(|| {
                Error::Invalid("nodo del árbol de páginas no es diccionario".into())
            })?;
            if let Some(v) = node_dict.get(b"MediaBox")
                && !matches!(doc.deref(v)?, Obj::Null)
            {
                inherited_media = Some(parse_rect(doc, v)?);
            }
            if let Some(v) = node_dict.get(b"Rotate")
                && !matches!(doc.deref(v)?, Obj::Null)
            {
                inherited_rotate = Some(parse_rotate(doc, v)?);
            }
            if let Some(v) = node_dict.get(b"Resources")
                && !matches!(doc.deref(v)?, Obj::Null)
            {
                inherited_resources = Some(parse_resources(doc, v)?);
            }

            let kids_value = match node_dict.get(b"Kids") {
                Some(v) if !matches!(doc.deref(v)?, Obj::Null) => Some(v),
                _ => None,
            };
            let Some(kids_value) = kids_value else {
                if remaining != 1 {
                    return Err(Error::Invalid("Count no coincide con el árbol".into()));
                }
                let media_box = inherited_media.ok_or(Error::Missing("MediaBox"))?;
                let rotate = inherited_rotate.unwrap_or(Rotate::Deg0);
                let resources = inherited_resources
                    .clone()
                    .unwrap_or_else(|| Arc::new(Dict::new()));
                let user_unit = parse_user_unit(doc, node_dict)?;
                let contents = parse_contents(doc, node_dict)?;
                let group = parse_group_value(doc, node_dict.get(b"Group"))?;
                return Ok(WalkResult::Page(PageInfo {
                    media_box,
                    rotate,
                    user_unit,
                    resources,
                    contents,
                    group,
                }));
            };

            let kids_obj = doc.deref(kids_value)?;
            let kids = kids_obj
                .as_array()
                .ok_or_else(|| Error::Invalid("Kids no es array".into()))?;
            let mut chosen: Option<Chosen> = None;
            for kid in kids.iter() {
                let kid_ref = kid
                    .as_ref()
                    .ok_or_else(|| Error::Invalid("kid no es referencia".into()))?;
                if let Some(active) = tracker.as_deref_mut()
                    && active.touch(doc, kid_ref)
                {
                    return Ok(WalkResult::Build);
                }
                let kid_obj = doc.resolve(kid_ref)?;
                let kid_count = kid_count_normal(doc, &kid_obj)?;
                if remaining > kid_count {
                    remaining -= kid_count;
                    continue;
                }
                chosen = Some((kid_ref, Some(kid_obj)));
                break;
            }
            let Some((next_ref, next_obj)) = chosen else {
                return Err(Error::Invalid("Count no coincide con el árbol".into()));
            };
            current_ref = next_ref;
            current_obj = next_obj;
        }
    }

    fn page_indexed(
        &self,
        doc: &Document,
        number: u32,
        index: &PageIndex,
    ) -> Result<PageInfo, Error> {
        let limit = doc.object_count().max(1);
        let mut steps = 0usize;
        let mut current_ref = self.root;
        let mut current_obj: Option<Obj> = None;
        let mut remaining = number;
        let mut inherited_media: Option<Rect> = None;
        let mut inherited_rotate: Option<Rotate> = None;
        let mut inherited_resources: Option<Arc<Dict>> = None;

        loop {
            steps += 1;
            if steps > limit {
                return Err(Error::Invalid("ciclo en el árbol de páginas".into()));
            }
            if current_obj.is_none()
                && let Some(Indexed::Node(node)) = indexed_lookup(index, current_ref)
            {
                if let Some(attrs) = node.attrs {
                    if let Some(media) = attrs.media {
                        inherited_media = Some(media);
                    }
                    if let Some(rotate) = attrs.rotate {
                        inherited_rotate = Some(rotate);
                    }
                    if let Some(resources) = &attrs.resources {
                        inherited_resources = Some(Arc::clone(resources));
                    }
                }
                let Some((next_ref, next_obj)) =
                    choose_kids_record(index, doc, node.kids, &mut remaining)?
                else {
                    return Err(Error::Invalid("Count no coincide con el árbol".into()));
                };
                current_ref = next_ref;
                current_obj = next_obj;
                continue;
            }

            let node_obj = match current_obj.take() {
                Some(obj) => obj,
                None => doc.resolve(current_ref)?,
            };
            let node_dict = node_obj.as_dict().ok_or_else(|| {
                Error::Invalid("nodo del árbol de páginas no es diccionario".into())
            })?;
            if let Some(v) = node_dict.get(b"MediaBox")
                && !matches!(doc.deref(v)?, Obj::Null)
            {
                inherited_media = Some(parse_rect(doc, v)?);
            }
            if let Some(v) = node_dict.get(b"Rotate")
                && !matches!(doc.deref(v)?, Obj::Null)
            {
                inherited_rotate = Some(parse_rotate(doc, v)?);
            }
            if let Some(v) = node_dict.get(b"Resources")
                && !matches!(doc.deref(v)?, Obj::Null)
            {
                inherited_resources = Some(parse_resources(doc, v)?);
            }

            let kids_value = match node_dict.get(b"Kids") {
                Some(v) if !matches!(doc.deref(v)?, Obj::Null) => Some(v),
                _ => None,
            };
            let Some(kids_value) = kids_value else {
                if remaining != 1 {
                    return Err(Error::Invalid("Count no coincide con el árbol".into()));
                }
                let media_box = inherited_media.ok_or(Error::Missing("MediaBox"))?;
                let rotate = inherited_rotate.unwrap_or(Rotate::Deg0);
                let resources = inherited_resources
                    .clone()
                    .unwrap_or_else(|| Arc::new(Dict::new()));
                let user_unit = parse_user_unit(doc, node_dict)?;
                let contents = parse_contents(doc, node_dict)?;
                let group = parse_group_value(doc, node_dict.get(b"Group"))?;
                return Ok(PageInfo {
                    media_box,
                    rotate,
                    user_unit,
                    resources,
                    contents,
                    group,
                });
            };

            let kids_obj = doc.deref(kids_value)?;
            let kids = kids_obj
                .as_array()
                .ok_or_else(|| Error::Invalid("Kids no es array".into()))?;
            let Some((next_ref, next_obj)) =
                choose_kids_obj(Some(index), doc, kids, &mut remaining)?
            else {
                return Err(Error::Invalid("Count no coincide con el árbol".into()));
            };
            current_ref = next_ref;
            current_obj = next_obj;
        }
    }
}

struct StreamTracker {
    seen: Vec<u32>,
    limit: usize,
}

impl StreamTracker {
    fn new(limit: usize) -> Self {
        Self {
            seen: Vec::new(),
            limit,
        }
    }

    /// Anota la secuencia de objetos que resolvería `reference`; devuelve
    /// `true` cuando se supera el límite y conviene construir el índice.
    fn touch(&mut self, doc: &Document, reference: ObjRef) -> bool {
        let Some(stream) = doc.compressed_stream_of(reference) else {
            return false;
        };
        if self.seen.contains(&stream) {
            return false;
        }
        self.seen.push(stream);
        self.seen.len() > self.limit
    }
}

enum WalkResult {
    Page(PageInfo),
    Build,
}

type Chosen = (ObjRef, Option<Obj>);

fn indexed_lookup<'a>(index: &'a PageIndex, reference: ObjRef) -> Option<Indexed<'a>> {
    if reference.r#gen != 0 {
        return None;
    }
    index.lookup(reference.num)
}

fn kid_count_normal(doc: &Document, kid_obj: &Obj) -> Result<u32, Error> {
    let kid_dict = kid_obj
        .as_dict()
        .ok_or_else(|| Error::Invalid("kid no es diccionario".into()))?;
    if let Some(kids) = kid_dict.get(b"Kids")
        && !matches!(doc.deref(kids)?, Obj::Null)
    {
        let count_obj = kid_dict.get(b"Count").ok_or(Error::Missing("Count"))?;
        let count_val = doc.deref(count_obj)?;
        count_val
            .as_i64()
            .and_then(|n| u32::try_from(n).ok())
            .ok_or_else(|| Error::Invalid("Count no válido".into()))
    } else {
        Ok(1)
    }
}

fn choose_kids_record(
    index: &PageIndex,
    doc: &Document,
    kids: &[ObjRef],
    remaining: &mut u32,
) -> Result<Option<Chosen>, Error> {
    for &kid_ref in kids {
        if let Some(indexed) = indexed_lookup(index, kid_ref) {
            let kid_count = match indexed {
                Indexed::Leaf => 1,
                Indexed::Node(node) => node.count,
            };
            if *remaining > kid_count {
                *remaining -= kid_count;
                continue;
            }
            return Ok(Some((kid_ref, None)));
        }
        let kid_obj = doc.resolve(kid_ref)?;
        let kid_count = kid_count_normal(doc, &kid_obj)?;
        if *remaining > kid_count {
            *remaining -= kid_count;
            continue;
        }
        return Ok(Some((kid_ref, Some(kid_obj))));
    }
    Ok(None)
}

fn choose_kids_obj(
    index: Option<&PageIndex>,
    doc: &Document,
    kids: &[Obj],
    remaining: &mut u32,
) -> Result<Option<Chosen>, Error> {
    for kid in kids {
        let kid_ref = kid
            .as_ref()
            .ok_or_else(|| Error::Invalid("kid no es referencia".into()))?;
        if let Some(index) = index
            && let Some(indexed) = indexed_lookup(index, kid_ref)
        {
            let kid_count = match indexed {
                Indexed::Leaf => 1,
                Indexed::Node(node) => node.count,
            };
            if *remaining > kid_count {
                *remaining -= kid_count;
                continue;
            }
            return Ok(Some((kid_ref, None)));
        }
        let kid_obj = doc.resolve(kid_ref)?;
        let kid_count = kid_count_normal(doc, &kid_obj)?;
        if *remaining > kid_count {
            *remaining -= kid_count;
            continue;
        }
        return Ok(Some((kid_ref, Some(kid_obj))));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::index::{ChainIndex, Indexed, PageIndex};
    use super::{PageInfo, PageTree, Rotate};
    use crate::document::Document;
    use crate::error::Error;
    use crate::geom::Rect;
    use crate::syntax::{Dict, ObjRef};
    use std::sync::{Arc, OnceLock};

    #[derive(Clone, Copy)]
    enum Place {
        Direct,
        Stream(usize),
    }

    struct Spec {
        num: u32,
        body: String,
        place: Place,
    }

    fn spec(num: u32, body: &str, place: Place) -> Spec {
        Spec {
            num,
            body: body.to_string(),
            place,
        }
    }

    struct Built {
        bytes: Vec<u8>,
        xref_offset: u64,
        xref_num: u32,
    }

    fn zlib_stored(input: &[u8]) -> Vec<u8> {
        let mut out = vec![0x78, 0x01];
        let mut pos = 0usize;
        loop {
            let end = (pos + 65_535).min(input.len());
            let last = end == input.len();
            let len = (end - pos) as u16;
            out.push(if last { 1 } else { 0 });
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&(!len).to_le_bytes());
            out.extend_from_slice(&input[pos..end]);
            pos = end;
            if last {
                break;
            }
        }
        let (mut a, mut b) = (1u32, 0u32);
        for &byte in input {
            a = (a + u32::from(byte)) % 65_521;
            b = (b + a) % 65_521;
        }
        let adler = (b << 16) | a;
        out.extend_from_slice(&adler.to_be_bytes());
        out
    }

    fn write_direct(out: &mut Vec<u8>, num: u32, body: &[u8]) -> u64 {
        let offset = out.len() as u64;
        out.extend_from_slice(format!("{num} 0 obj\n").as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
        offset
    }

    fn write_object_stream(
        out: &mut Vec<u8>,
        stream_num: u32,
        items: &[(u32, String)],
    ) -> (u64, Vec<(u32, u32)>) {
        let mut header = String::new();
        let mut pos = 0usize;
        let mut locations = Vec::new();
        for (index, (num, body)) in items.iter().enumerate() {
            header.push_str(&format!("{num} {pos} "));
            pos += body.len() + 1;
            locations.push((*num, index as u32));
        }
        header.push('\n');
        let first = header.len();
        let mut data = header.into_bytes();
        for (index, (_, body)) in items.iter().enumerate() {
            if index > 0 {
                data.push(b'\n');
            }
            data.extend_from_slice(body.as_bytes());
        }
        let compressed = zlib_stored(&data);
        let mut body = format!(
            "<< /Type /ObjStm /N {} /First {first} /Filter /FlateDecode /Length {} >>\nstream\n",
            items.len(),
            compressed.len()
        )
        .into_bytes();
        body.extend_from_slice(&compressed);
        body.extend_from_slice(b"\nendstream");
        let offset = write_direct(out, stream_num, &body);
        (offset, locations)
    }

    #[derive(Clone, Copy)]
    enum TestEntry {
        Absent,
        Free,
        Direct(u64),
        Compressed(u32, u32),
        Here,
    }

    fn write_xref_stream(
        out: &mut Vec<u8>,
        xref_num: u32,
        size: u32,
        root: u32,
        ranges: &[(u32, Vec<TestEntry>)],
        prev: Option<u64>,
    ) -> u64 {
        let offset = out.len() as u64;
        let mut index = Vec::new();
        let mut data = Vec::new();
        for (first, entries) in ranges {
            index.push(first.to_string());
            index.push(entries.len().to_string());
            for entry in entries {
                let (ty, f2, f3) = match *entry {
                    TestEntry::Absent => (3u8, 0u64, 0u64),
                    TestEntry::Free => (0, 0, 0),
                    TestEntry::Direct(offset) => (1, offset, 0),
                    TestEntry::Compressed(stream, index) => {
                        (2, u64::from(stream), u64::from(index))
                    }
                    TestEntry::Here => (1, offset, 0),
                };
                data.push(ty);
                data.extend_from_slice(&f2.to_be_bytes()[2..]);
                data.extend_from_slice(&f3.to_be_bytes()[6..]);
            }
        }
        let compressed = zlib_stored(&data);
        let prev_text = prev.map(|p| format!(" /Prev {p}")).unwrap_or_default();
        let dict = format!(
            "<< /Type /XRef /Size {size} /Root {root} 0 R{prev_text} /W [1 6 2] /Index [{}] /Filter /FlateDecode /Length {} >>\nstream\n",
            index.join(" "),
            compressed.len()
        );
        let mut body = dict.into_bytes();
        body.extend_from_slice(&compressed);
        body.extend_from_slice(b"\nendstream");
        let written = write_direct(out, xref_num, &body);
        assert_eq!(written, offset);
        out.extend_from_slice(format!("startxref\n{offset}\n%%EOF\n").as_bytes());
        offset
    }

    fn build_stream_pdf(specs: &[Spec]) -> Built {
        let max_num = specs.iter().map(|s| s.num).max().unwrap();
        let group_count = specs
            .iter()
            .filter_map(|s| match s.place {
                Place::Direct => None,
                Place::Stream(group) => Some(group + 1),
            })
            .max()
            .unwrap_or(0);
        let mut groups: Vec<Vec<(u32, String)>> = vec![Vec::new(); group_count];
        for item in specs {
            if let Place::Stream(group) = item.place {
                groups[group].push((item.num, item.body.clone()));
            }
        }
        let stream_base = max_num + 1;
        let xref_num = stream_base + group_count as u32;
        let mut out = b"%PDF-1.5\n".to_vec();
        let mut table = vec![TestEntry::Absent; xref_num as usize + 1];
        table[0] = TestEntry::Free;
        for item in specs {
            if matches!(item.place, Place::Direct) {
                let offset = write_direct(&mut out, item.num, item.body.as_bytes());
                table[item.num as usize] = TestEntry::Direct(offset);
            }
        }
        for (group, items) in groups.iter().enumerate() {
            if items.is_empty() {
                continue;
            }
            let stream_num = stream_base + group as u32;
            let (offset, locations) = write_object_stream(&mut out, stream_num, items);
            table[stream_num as usize] = TestEntry::Direct(offset);
            for (num, index) in locations {
                table[num as usize] = TestEntry::Compressed(stream_num, index);
            }
        }
        table[xref_num as usize] = TestEntry::Here;
        let xref_offset =
            write_xref_stream(&mut out, xref_num, xref_num + 1, 1, &[(0, table)], None);
        Built {
            bytes: out,
            xref_offset,
            xref_num,
        }
    }

    fn error_kind(error: &Error) -> u8 {
        match error {
            Error::Io(_) => 0,
            Error::Syntax { .. } => 1,
            Error::Unsupported(_) => 2,
            Error::Missing(_) => 3,
            Error::Invalid(_) => 4,
        }
    }

    fn assert_same_page(left: &Result<PageInfo, Error>, right: &Result<PageInfo, Error>) {
        match (left, right) {
            (Ok(a), Ok(b)) => {
                assert_eq!(a.media_box, b.media_box);
                assert_eq!(a.rotate, b.rotate);
                assert_eq!(a.user_unit.to_bits(), b.user_unit.to_bits());
                assert_eq!(a.resources, b.resources);
                assert_eq!(a.contents, b.contents);
                assert_eq!(a.group, b.group);
            }
            (Err(a), Err(b)) => assert_eq!(error_kind(a), error_kind(b), "{a} frente a {b}"),
            _ => panic!("caminos distintos: {left:?} frente a {right:?}"),
        }
    }

    fn check_both_paths(doc: &Document, tree: &PageTree, number: u32) -> Result<PageInfo, Error> {
        let plain = tree.page_plain(doc, number);
        let index = PageIndex::build(doc).expect("índice construido");
        let indexed = tree.page_indexed(doc, number, &index);
        assert_same_page(&plain, &indexed);
        plain
    }

    fn check_both_error(doc: &Document, tree: &PageTree, number: u32) -> Error {
        let plain = tree.page_plain(doc, number);
        let index = PageIndex::build(doc).expect("índice construido");
        let indexed = tree.page_indexed(doc, number, &index);
        assert_same_page(&plain, &indexed);
        match (plain, indexed) {
            (Err(a), Err(_)) => a,
            _ => panic!("se esperaba error en los dos caminos"),
        }
    }

    fn build_classic(objects: &[Vec<u8>], trailer_extra: &str) -> Vec<u8> {
        let mut out = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        for (i, body) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} {} obj\n", i + 1, 0).as_bytes());
            out.extend_from_slice(body);
            out.extend_from_slice(b"\nendobj\n");
        }
        let xref_off = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n", objects.len() + 1).as_bytes());
        out.extend_from_slice(b"0000000000 65535 f \n");
        for off in offsets {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R {} >>\nstartxref\n{}\n%%EOF\n",
                objects.len() + 1,
                trailer_extra,
                xref_off
            )
            .as_bytes(),
        );
        out
    }

    #[test]
    fn inheritance_three_levels_and_missing_contents() {
        let objects = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 2 /MediaBox [0 0 500 600] /Rotate 90 /Resources << /Font << >> >> /UserUnit 3 >>".to_vec(),
            b"<< /Type /Pages /Parent 2 0 R /Kids [4 0 R 5 0 R] /Count 2 /Rotate -90 /Resources << /XObject << >> >> /UserUnit 4 >>".to_vec(),
            b"<< /Type /Page /Parent 3 0 R /MediaBox [10 20 110 220] /UserUnit 2.5 >>".to_vec(),
            b"<< /Type /Page /Parent 3 0 R /Contents 6 0 R >>".to_vec(),
            b"<< /Length 1 >>\nstream\nq\nendstream".to_vec(),
        ];
        let pdf = build_classic(&objects, "");
        let doc = Document::from_bytes(pdf).unwrap();
        let tree = PageTree::open(&doc).unwrap();
        assert_eq!(tree.len(), 2);
        let p1 = tree.page(&doc, 1).unwrap();
        assert_eq!((p1.media_box.x0(), p1.media_box.y1()), (10.0, 220.0));
        assert_eq!(p1.rotate, Rotate::Deg270);
        assert_eq!(p1.user_unit, 2.5);
        assert!(p1.resources.get(b"Font").is_none());
        assert!(p1.resources.get(b"XObject").is_some());
        assert!(p1.contents.is_empty());

        let p2 = tree.page(&doc, 2).unwrap();
        assert_eq!((p2.media_box.x0(), p2.media_box.y1()), (0.0, 600.0));
        assert_eq!(p2.rotate, Rotate::Deg270);
        assert_eq!(p2.user_unit, 1.0);
        assert!(p2.resources.get(b"XObject").is_some());
        assert_eq!(p2.contents, vec![ObjRef { num: 6, r#gen: 0 }]);
    }

    #[test]
    fn same_contents_keep_own_group_and_group_is_not_inherited() {
        let objects = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R] /Count 3 /MediaBox [0 0 10 10] /Group << /S /Transparency /I true /K true >> >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /Contents 6 0 R /Group << /S /Transparency /I false /K true >> >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /Contents 6 0 R /Group << /S /Transparency /I true /K false >> >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /Contents 6 0 R >>".to_vec(),
            b"<< /Length 1 >>\nstream\nq\nendstream".to_vec(),
        ];
        let doc = Document::from_bytes(build_classic(&objects, "")).unwrap();
        let tree = PageTree::open(&doc).unwrap();
        let p1 = tree.page(&doc, 1).unwrap();
        let p2 = tree.page(&doc, 2).unwrap();
        let p3 = tree.page(&doc, 3).unwrap();
        assert_eq!(
            p1.group,
            Some(crate::scene::Group {
                isolated: false,
                knockout: true
            })
        );
        assert_eq!(
            p2.group,
            Some(crate::scene::Group {
                isolated: true,
                knockout: false
            })
        );
        assert_eq!(p3.group, None, "el Group del padre no se hereda");
        assert_eq!(p1.contents, p2.contents);
    }

    #[test]
    fn rotation_over_360_and_negative() {
        let objects = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 10 10] >>".to_vec(),
            b"<< /Type /Page /Rotate 450 >>".to_vec(),
            b"<< /Type /Page /Rotate -270 >>".to_vec(),
        ];
        let doc = Document::from_bytes(build_classic(&objects, "")).unwrap();
        let tree = PageTree::open(&doc).unwrap();
        assert_eq!(tree.page(&doc, 1).unwrap().rotate, Rotate::Deg90);
        assert_eq!(tree.page(&doc, 2).unwrap().rotate, Rotate::Deg90);
    }

    #[test]
    fn contents_in_array() {
        let objects = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /MediaBox [0 0 10 10] /Contents [4 0 R 5 0 R] >>".to_vec(),
            b"<< /Length 1 >>\nstream\nq\nendstream".to_vec(),
            b"<< /Length 1 >>\nstream\nQ\nendstream".to_vec(),
        ];
        let doc = Document::from_bytes(build_classic(&objects, "")).unwrap();
        let tree = PageTree::open(&doc).unwrap();
        let p = tree.page(&doc, 1).unwrap();
        assert_eq!(
            p.contents,
            vec![ObjRef { num: 4, r#gen: 0 }, ObjRef { num: 5, r#gen: 0 }]
        );
    }

    #[test]
    fn cycle_in_kids_is_error() {
        let objects = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [2 0 R] /Count 1 /MediaBox [0 0 10 10] >>".to_vec(),
        ];
        let doc = Document::from_bytes(build_classic(&objects, "")).unwrap();
        let tree = PageTree::open(&doc).unwrap();
        assert!(tree.page(&doc, 1).is_err());
    }

    #[test]
    fn deep_tree_without_recursion() {
        let depth = 5000u32;
        let total = 1 + depth as usize * 2;
        let mut objects = vec![Vec::new(); total];
        objects[0] = b"<< /Type /Catalog /Pages 2 0 R >>".to_vec();
        for level in 0..depth {
            let node_num = level + 2;
            let page_num = depth + 2 + level;
            let count = depth - level;
            let next = if level + 1 < depth {
                format!("{} 0 R", node_num + 1)
            } else {
                String::new()
            };
            objects[node_num as usize - 1] = format!(
                "<< /Type /Pages /Kids [{} 0 R {}] /Count {} /MediaBox [0 0 20 30] /Rotate 90 /UserUnit 7 >>",
                page_num, next, count
            )
            .into_bytes();
            objects[page_num as usize - 1] =
                format!("<< /Type /Page /Parent {} 0 R /UserUnit 1 >>", node_num).into_bytes();
        }
        let doc = Document::from_bytes(build_classic(&objects, "")).unwrap();
        let tree = PageTree::open(&doc).unwrap();
        assert_eq!(tree.len(), depth);
        let p = tree.page(&doc, depth).unwrap();
        assert_eq!(p.media_box.width(), 20.0);
        assert_eq!(p.rotate, Rotate::Deg90);
        assert_eq!(p.user_unit, 1.0);
        let p1 = tree.page(&doc, 1).unwrap();
        assert_eq!(p1.media_box.height(), 30.0);
        assert_eq!(p1.resources, Arc::new(Dict::new()));
    }

    #[test]
    fn hostile_inputs_pages() {
        let objects = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /MediaBox [0 0 10 10] >>".to_vec(),
        ];
        let base = build_classic(&objects, "");
        let mut state = 0x1234_5678_9abc_def0u64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for i in 0..3000 {
            let mut bytes = base.clone();
            if i % 2 == 0 {
                let cut = (next() as usize) % (bytes.len() + 1);
                bytes.truncate(cut);
            } else {
                for _ in 0..(1 + next() % 8) {
                    let pos = (next() as usize) % bytes.len();
                    bytes[pos] = (next() & 0xff) as u8;
                }
            }
            if let Ok(doc) = Document::from_bytes(bytes)
                && let Ok(tree) = PageTree::open(&doc)
            {
                let _ = tree.page(&doc, 1);
                let _ = tree.page(&doc, 0);
                let _ = tree.page(&doc, u32::MAX);
            }
        }
    }
    #[test]
    fn null_values_are_treated_as_missing() {
        let objects = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 500 600] /Rotate 90 /Resources << /Font << >> >> >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox null /Rotate null /Resources null /UserUnit null /Kids null /Contents null >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox 99 0 R /Rotate 98 0 R /Resources 97 0 R /UserUnit 96 0 R /Contents 95 0 R >>".to_vec(),
        ];
        let doc = Document::from_bytes(build_classic(&objects, "")).unwrap();
        let tree = PageTree::open(&doc).unwrap();
        assert_eq!(tree.len(), 2);
        for number in 1..=2 {
            let page = tree.page(&doc, number).unwrap();
            assert_eq!(
                (
                    page.media_box.x0(),
                    page.media_box.y0(),
                    page.media_box.x1(),
                    page.media_box.y1()
                ),
                (0.0, 0.0, 500.0, 600.0)
            );
            assert_eq!(page.rotate, Rotate::Deg90);
            assert!(page.resources.get(b"Font").is_some());
            assert_eq!(page.user_unit, 1.0);
            assert!(page.contents.is_empty());
        }
    }

    #[test]
    #[ignore = "requiere los PDFs reales de pdf-arena"]
    fn real_pdfs_against_mupdf() {
        let dir = match std::env::var_os("TESEO_ARENA_OUT") {
            Some(value) => std::path::PathBuf::from(value),
            None => std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join(".arena")
                .join("out"),
        };
        if !dir.exists() {
            return;
        }
        let names = [
            "singularidad_babel.pdf",
            "singularidad_fractal.pdf",
            "singularidad_guiones.pdf",
            "singularidad_oraculo.pdf",
            "singularidad_ovillo.pdf",
            "singularidad_abismo.pdf",
            "singularidad_malla.pdf",
            "singularidad_gigapixel.pdf",
            "singularidad_infinito.pdf",
        ];
        for name in names {
            let path = dir.join(name);
            let t = std::time::Instant::now();
            let doc = match Document::open(&path) {
                Ok(d) => d,
                Err(e) => {
                    println!("{name}: ERROR ABRIR {e}");
                    continue;
                }
            };
            let open_s = t.elapsed().as_secs_f64();
            let tree = match PageTree::open(&doc) {
                Ok(t) => t,
                Err(e) => {
                    println!("{name}: ERROR ARBOL {e}");
                    continue;
                }
            };
            let t = std::time::Instant::now();
            let page = tree.page(&doc, 1);
            let page_s = t.elapsed().as_secs_f64();
            match page {
                Ok(p) => println!(
                    "{name}: paginas={} open={:.6}s p1={:.6}s MediaBox=[{:.3},{:.3},{:.3},{:.3}] Rotate={} UserUnit={} resources={} contents={}",
                    tree.len(),
                    open_s,
                    page_s,
                    p.media_box.x0(),
                    p.media_box.y0(),
                    p.media_box.x1(),
                    p.media_box.y1(),
                    p.rotate.degrees(),
                    p.user_unit,
                    p.resources.len(),
                    p.contents.len()
                ),
                Err(e) => println!(
                    "{name}: paginas={} open={:.6}s p1 ERROR {e}",
                    tree.len(),
                    open_s
                ),
            }
            if name == "singularidad_infinito.pdf" {
                let pages = std::env::var("TESEO_INFINITY_PAGES")
                    .unwrap_or_else(|_| "1,2,1000,982335,999999".into());
                for text in pages.split(',') {
                    let Ok(n) = text.trim().parse::<u32>() else {
                        continue;
                    };
                    let t = std::time::Instant::now();
                    match tree.page(&doc, n) {
                        Ok(p) => println!(
                            "infinito p{n}: {:.6}s MediaBox=[{:.3},{:.3},{:.3},{:.3}] Rotate={} UserUnit={}",
                            t.elapsed().as_secs_f64(),
                            p.media_box.x0(),
                            p.media_box.y0(),
                            p.media_box.x1(),
                            p.media_box.y1(),
                            p.rotate.degrees(),
                            p.user_unit
                        ),
                        Err(e) => println!("infinito p{n}: ERROR {e}"),
                    }
                }
            }
        }
    }

    #[test]
    #[ignore = "requiere los PDFs reales de pdf-arena"]
    fn real_infinito_index_matches_plain_and_generator() {
        let dir = match std::env::var_os("TESEO_ARENA_OUT") {
            Some(value) => std::path::PathBuf::from(value),
            None => std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join(".arena")
                .join("out"),
        };
        let path = dir.join("singularidad_infinito.pdf");
        if !path.exists() {
            return;
        }
        let doc = Document::open(&path).unwrap();
        let tree = PageTree::open(&doc).unwrap();
        assert_eq!(tree.len(), 1_000_000);
        let index = PageIndex::build(&doc).expect("índice de infinito");
        let mut state = 0x1234_5678_9abc_def0u64;
        for _ in 0..200 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let number = 1 + (state % 3000) as u32;
            let plain = tree.page_plain(&doc, number);
            let indexed = tree.page_indexed(&doc, number, &index);
            assert_same_page(&plain, &indexed);
        }
        for (number, expected_box, expected_rotate) in [
            (982_335u32, Rect::new(0.0, 0.0, 612.0, 792.0), Rotate::Deg0),
            (999_999, Rect::new(0.0, 0.0, 595.0, 842.0), Rotate::Deg90),
        ] {
            let plain = tree.page_plain(&doc, number);
            let indexed = tree.page_indexed(&doc, number, &index);
            assert_same_page(&plain, &indexed);
            let page = plain.unwrap();
            assert_eq!(page.media_box, expected_box, "MediaBox de {number}");
            assert_eq!(page.rotate, expected_rotate, "Rotate de {number}");
            assert_eq!(page.user_unit, 1.0);
            assert!(page.resources.get(b"Font").is_some());
            assert!(page.resources.get(b"XObject").is_some());
            assert_eq!(page.contents.len(), 1);
            let content = doc.resolve(page.contents[0]).unwrap();
            let bytes = doc.stream_data(content.as_stream().unwrap()).unwrap();
            let text = String::from_utf8_lossy(&bytes);
            let needle = format!("(Pagina {number} de 1000000)");
            assert!(
                text.contains(&needle),
                "el contenido de {number} no cita su página"
            );
        }
    }

    #[test]
    fn indexed_chain_mixed_and_inherited_matches_plain() {
        let pdf = build_stream_pdf(&[
            spec(1, "<< /Type /Catalog /Pages 2 0 R >>", Place::Direct),
            spec(
                2,
                "<< /Type /Pages /Kids [10 0 R 3 0 R] /Count 4 /MediaBox [0 0 500 600] /Rotate 90 /Resources << /Font << >> >> /UserUnit 3 >>",
                Place::Direct,
            ),
            spec(
                3,
                "<< /Type /Pages /Kids [11 0 R 4 0 R] /Count 3 /Rotate 270 /Resources << /XObject << >> >> >>",
                Place::Stream(0),
            ),
            spec(
                4,
                "<< /Type /Pages /Kids [12 0 R 5 0 R] /Count 2 /MediaBox [0 0 100 200] >>",
                Place::Stream(1),
            ),
            spec(
                5,
                "<< /Type /Pages /Kids [13 0 R] /Count 1 /Rotate null >>",
                Place::Stream(0),
            ),
            spec(
                10,
                "<< /Type /Page /Parent 2 0 R /UserUnit 2 >>",
                Place::Stream(1),
            ),
            spec(
                11,
                "<< /Type /Page /Parent 3 0 R /MediaBox [0 0 300 400] >>",
                Place::Direct,
            ),
            spec(
                12,
                "<< /Type /Page /Parent 4 0 R /MediaBox [0 0 50 60] /Rotate 180 >>",
                Place::Stream(0),
            ),
            spec(
                13,
                "<< /Type /Page /Parent 5 0 R /Rotate null >>",
                Place::Stream(1),
            ),
        ]);
        let doc = Document::from_bytes(pdf.bytes).unwrap();
        let tree = PageTree::open(&doc).unwrap();
        assert_eq!(tree.len(), 4);
        let index = PageIndex::build(&doc).expect("índice");
        assert!(matches!(index.lookup(3), Some(Indexed::Node(_))));
        assert!(matches!(index.lookup(10), Some(Indexed::Leaf)));
        assert!(index.lookup(2).is_none(), "objeto directo fuera del índice");

        let p1 = check_both_paths(&doc, &tree, 1).unwrap();
        assert_eq!(p1.media_box, Rect::new(0.0, 0.0, 500.0, 600.0));
        assert_eq!(p1.rotate, Rotate::Deg90);
        assert_eq!(p1.user_unit, 2.0);
        assert!(p1.resources.get(b"Font").is_some());
        assert!(p1.resources.get(b"XObject").is_none());

        let p2 = check_both_paths(&doc, &tree, 2).unwrap();
        assert_eq!(p2.media_box, Rect::new(0.0, 0.0, 300.0, 400.0));
        assert_eq!(p2.rotate, Rotate::Deg270);
        assert_eq!(p2.user_unit, 1.0);
        assert!(p2.resources.get(b"XObject").is_some());
        assert!(p2.resources.get(b"Font").is_none());

        let p3 = check_both_paths(&doc, &tree, 3).unwrap();
        assert_eq!(p3.media_box, Rect::new(0.0, 0.0, 50.0, 60.0));
        assert_eq!(p3.rotate, Rotate::Deg180);
        assert!(p3.resources.get(b"XObject").is_some());

        let p4 = check_both_paths(&doc, &tree, 4).unwrap();
        assert_eq!(p4.media_box, Rect::new(0.0, 0.0, 100.0, 200.0));
        assert_eq!(p4.rotate, Rotate::Deg270);
        assert_eq!(p4.user_unit, 1.0);
        assert!(p4.resources.get(b"XObject").is_some());
    }

    #[test]
    fn indexed_balanced_tree_matches_plain() {
        let pdf = build_stream_pdf(&[
            spec(1, "<< /Type /Catalog /Pages 2 0 R >>", Place::Direct),
            spec(
                2,
                "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 8 /MediaBox [0 0 40 50] >>",
                Place::Stream(0),
            ),
            spec(
                3,
                "<< /Type /Pages /Kids [5 0 R 6 0 R] /Count 4 >>",
                Place::Stream(1),
            ),
            spec(
                4,
                "<< /Type /Pages /Kids [7 0 R 8 0 R] /Count 4 >>",
                Place::Stream(0),
            ),
            spec(
                5,
                "<< /Type /Pages /Kids [20 0 R 21 0 R] /Count 2 /Rotate 90 >>",
                Place::Stream(1),
            ),
            spec(
                6,
                "<< /Type /Pages /Kids [22 0 R 23 0 R] /Count 2 >>",
                Place::Stream(0),
            ),
            spec(
                7,
                "<< /Type /Pages /Kids [24 0 R 25 0 R] /Count 2 >>",
                Place::Stream(1),
            ),
            spec(
                8,
                "<< /Type /Pages /Kids [26 0 R 27 0 R] /Count 2 >>",
                Place::Stream(0),
            ),
            spec(20, "<< /Type /Page /Parent 5 0 R >>", Place::Stream(0)),
            spec(
                21,
                "<< /Type /Page /Parent 5 0 R /UserUnit 2 >>",
                Place::Direct,
            ),
            spec(22, "<< /Type /Page /Parent 6 0 R >>", Place::Stream(1)),
            spec(23, "<< /Type /Page /Parent 6 0 R >>", Place::Stream(0)),
            spec(24, "<< /Type /Page /Parent 7 0 R >>", Place::Stream(1)),
            spec(25, "<< /Type /Page /Parent 7 0 R >>", Place::Direct),
            spec(26, "<< /Type /Page /Parent 8 0 R >>", Place::Stream(0)),
            spec(27, "<< /Type /Page /Parent 8 0 R >>", Place::Stream(1)),
        ]);
        let doc = Document::from_bytes(pdf.bytes).unwrap();
        let tree = PageTree::open(&doc).unwrap();
        assert_eq!(tree.len(), 8);
        let index = PageIndex::build(&doc).expect("índice");
        assert!(matches!(
            index.lookup(2),
            Some(Indexed::Node(node)) if node.count == 8
        ));
        for number in 1..=8 {
            let page = check_both_paths(&doc, &tree, number).unwrap();
            assert_eq!(page.media_box, Rect::new(0.0, 0.0, 40.0, 50.0));
            let expected_rotate = if number <= 2 {
                Rotate::Deg90
            } else {
                Rotate::Deg0
            };
            assert_eq!(page.rotate, expected_rotate, "página {number}");
            let expected_unit = if number == 2 { 2.0 } else { 1.0 };
            assert_eq!(page.user_unit, expected_unit);
        }
    }

    #[test]
    fn incremental_update_ignores_old_node_copy_in_stream() {
        let base = build_stream_pdf(&[
            spec(1, "<< /Type /Catalog /Pages 2 0 R >>", Place::Direct),
            spec(
                2,
                "<< /Type /Pages /Kids [3 0 R] /Count 2 /MediaBox [0 0 600 700] >>",
                Place::Direct,
            ),
            spec(
                3,
                "<< /Type /Pages /Kids [10 0 R 11 0 R] /Count 2 /Rotate 90 >>",
                Place::Stream(0),
            ),
            spec(10, "<< /Type /Page /Parent 3 0 R >>", Place::Stream(0)),
            spec(11, "<< /Type /Page /Parent 3 0 R >>", Place::Stream(1)),
        ]);
        let old_body = b"<< /Type /Pages /Kids [10 0 R 11 0 R] /Count 2 /Rotate 90 >>";
        let old_doc = Document::from_bytes(base.bytes.clone()).unwrap();
        let old_tree = PageTree::open(&old_doc).unwrap();
        let old_page = check_both_paths(&old_doc, &old_tree, 1).unwrap();
        assert_eq!(old_page.rotate, Rotate::Deg90);

        let mut bytes = base.bytes.clone();
        let new_node =
            "<< /Type /Pages /Kids [10 0 R 11 0 R] /Count 2 /Rotate 0 /MediaBox [0 0 111 222] >>"
                .to_string();
        let new_stream_num = base.xref_num + 1;
        let new_xref_num = new_stream_num + 1;
        let (stream_offset, locations) =
            write_object_stream(&mut bytes, new_stream_num, &[(3, new_node)]);
        assert_eq!(locations, vec![(3, 0)]);
        let ranges = vec![
            (3, vec![TestEntry::Compressed(new_stream_num, 0)]),
            (new_stream_num, vec![TestEntry::Direct(stream_offset)]),
            (new_xref_num, vec![TestEntry::Here]),
        ];
        write_xref_stream(
            &mut bytes,
            new_xref_num,
            new_xref_num + 1,
            1,
            &ranges,
            Some(base.xref_offset),
        );
        assert!(bytes.starts_with(&base.bytes), "la actualización se añade");
        assert!(
            bytes.windows(old_body.len()).any(|w| w == old_body),
            "la copia vieja sigue físicamente en su secuencia"
        );
        let doc = Document::from_bytes(bytes).unwrap();
        let tree = PageTree::open(&doc).unwrap();
        assert_eq!(tree.len(), 2);
        let index = PageIndex::build(&doc).expect("índice");
        match index.lookup(3) {
            Some(Indexed::Node(node)) => {
                assert_eq!(node.count, 2);
                let attrs = node.attrs.expect("atributos del nodo nuevo");
                assert_eq!(attrs.rotate, Some(Rotate::Deg0));
                assert_eq!(attrs.media, Some(Rect::new(0.0, 0.0, 111.0, 222.0)));
            }
            _ => panic!("falta el registro del nodo actualizado"),
        }
        for number in 1..=2 {
            let page = check_both_paths(&doc, &tree, number).unwrap();
            assert_eq!(page.media_box, Rect::new(0.0, 0.0, 111.0, 222.0));
            assert_eq!(page.rotate, Rotate::Deg0);
        }
    }

    #[test]
    fn cycles_false_counts_and_missing_children_match() {
        let cycle_pdf = build_stream_pdf(&[
            spec(1, "<< /Type /Catalog /Pages 2 0 R >>", Place::Direct),
            spec(
                2,
                "<< /Type /Pages /Kids [2 0 R] /Count 1 /MediaBox [0 0 10 10] >>",
                Place::Stream(0),
            ),
        ]);
        let cycle_doc = Document::from_bytes(cycle_pdf.bytes).unwrap();
        let cycle_tree = PageTree::open(&cycle_doc).unwrap();
        let error = check_both_error(&cycle_doc, &cycle_tree, 1);
        assert!(matches!(error, Error::Invalid(_)), "{error}");

        let count_pdf = build_stream_pdf(&[
            spec(1, "<< /Type /Catalog /Pages 2 0 R >>", Place::Direct),
            spec(
                2,
                "<< /Type /Pages /Kids [10 0 R 11 0 R] /Count 5 /MediaBox [0 0 10 10] >>",
                Place::Stream(0),
            ),
            spec(10, "<< /Type /Page /Parent 2 0 R >>", Place::Stream(0)),
            spec(11, "<< /Type /Page /Parent 2 0 R >>", Place::Stream(0)),
        ]);
        let count_doc = Document::from_bytes(count_pdf.bytes).unwrap();
        let count_tree = PageTree::open(&count_doc).unwrap();
        assert_eq!(count_tree.len(), 5);
        let error = check_both_error(&count_doc, &count_tree, 3);
        assert!(matches!(error, Error::Invalid(_)), "{error}");
        let page = check_both_paths(&count_doc, &count_tree, 1).unwrap();
        assert_eq!(page.rotate, Rotate::Deg0);

        let missing_pdf = build_stream_pdf(&[
            spec(1, "<< /Type /Catalog /Pages 2 0 R >>", Place::Direct),
            spec(
                2,
                "<< /Type /Pages /Kids [99 0 R] /Count 1 /MediaBox [0 0 10 10] >>",
                Place::Stream(0),
            ),
        ]);
        let missing_doc = Document::from_bytes(missing_pdf.bytes).unwrap();
        let missing_tree = PageTree::open(&missing_doc).unwrap();
        let error = check_both_error(&missing_doc, &missing_tree, 1);
        assert!(matches!(error, Error::Invalid(_)), "{error}");
    }

    fn shuffled_chain_numbers(count: usize) -> (Vec<u32>, Vec<u32>, u32) {
        let mut numbers: Vec<u32> = (2..2 + 2 * count as u32 + 1).collect();
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        for i in (1..numbers.len()).rev() {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let j = (state >> 33) as usize % (i + 1);
            numbers.swap(i, j);
        }
        let resources = numbers.pop().unwrap();
        let (nodes, pages) = numbers.split_at(count);
        (nodes.to_vec(), pages.to_vec(), resources)
    }

    fn chain_specs(
        count: usize,
        nodes: &[u32],
        pages: &[u32],
        resources: u32,
        edit: impl FnOnce(&mut [Spec]),
    ) -> Vec<Spec> {
        let mut specs = vec![spec(1, "<< /Type /Catalog /Pages 2 0 R >>", Place::Direct)];
        specs[0].body = format!("<< /Type /Catalog /Pages {} 0 R >>", nodes[0]);
        for k in 0..count {
            let kids = if k + 1 < count {
                format!("[{} 0 R {} 0 R]", pages[k], nodes[k + 1])
            } else {
                format!("[{} 0 R]", pages[k])
            };
            let mut pairs = vec![
                ("/Type".to_string(), "/Pages".to_string()),
                ("/Kids".to_string(), kids),
                ("/Count".to_string(), (count - k).to_string()),
            ];
            if k > 0 {
                pairs.push(("/Parent".to_string(), format!("{} 0 R", nodes[k - 1])));
            }
            if k == 0 {
                pairs.push(("/MediaBox".to_string(), "[0 0 500 600]".to_string()));
                pairs.push(("/Resources".to_string(), format!("{} 0 R", resources)));
            }
            if k == 10 {
                pairs.push(("/Rotate".to_string(), "90".to_string()));
            }
            if k == 150 {
                pairs.push(("/MediaBox".to_string(), "[0 0 100 200]".to_string()));
            }
            if k == 200 {
                pairs.push(("/Rotate".to_string(), "270".to_string()));
            }
            if k == 250 {
                pairs.push((
                    "/Resources".to_string(),
                    "<< /Font << /F1 77 0 R >> >>".to_string(),
                ));
            }
            if k % 3 == 1 {
                pairs.reverse();
            }
            let separator = if k % 2 == 0 { " " } else { "\n" };
            let body: String = pairs
                .iter()
                .map(|(key, value)| format!("{key}{separator}{value}"))
                .collect::<Vec<_>>()
                .join(separator);
            specs.push(spec(nodes[k], &format!("<< {body} >>"), Place::Stream(0)));
            let mut page_pairs = vec![
                ("/Type".to_string(), "/Page".to_string()),
                ("/Parent".to_string(), format!("{} 0 R", nodes[k])),
            ];
            if k == 5 {
                page_pairs.push(("/MediaBox".to_string(), "[10 20 110 220]".to_string()));
            }
            if k == 6 {
                page_pairs.push(("/Rotate".to_string(), "null".to_string()));
            }
            if k == 7 {
                page_pairs.push(("/Rotate".to_string(), "180".to_string()));
            }
            let page_body: String = page_pairs
                .iter()
                .map(|(key, value)| format!("{key}{separator}{value}"))
                .collect::<Vec<_>>()
                .join(separator);
            specs.push(spec(
                pages[k],
                &format!("<< {page_body} >>"),
                Place::Stream(0),
            ));
        }
        specs.push(spec(
            resources,
            "<< /Font << >> /XObject << >> >>",
            Place::Stream(0),
        ));
        edit(&mut specs);
        specs
    }

    fn chain_document(specs: Vec<Spec>) -> (Document, PageTree) {
        let built = build_stream_pdf(&specs);
        let doc = Document::from_bytes(built.bytes).unwrap();
        let tree = PageTree::open(&doc).unwrap();
        (doc, tree)
    }

    fn force_chain(doc: &Document, tree: &PageTree) -> bool {
        let built = tree
            .chain
            .get_or_init(|| ChainIndex::build(doc, tree.root, tree.count).map(Arc::new))
            .is_some();
        // La construcción medida debe decidir lo mismo y contar cada nodo una vez.
        let profile = tree.chain_profile(doc);
        assert_eq!(profile.is_some(), built, "medir cambia el resultado");
        if let Some(profile) = profile {
            assert_eq!(profile.nodes, u64::from(tree.count));
            assert!(profile.inflated_bytes > 0 && profile.objects >= profile.nodes);
        }
        built
    }

    #[test]
    fn chain_with_shuffled_numbers_and_distant_inheritance() {
        let count = 300usize;
        let (nodes, pages, resources) = shuffled_chain_numbers(count);
        let specs = chain_specs(count, &nodes, &pages, resources, |_| {});
        let (doc, tree) = chain_document(specs);
        assert!(
            tree.chain.get().is_none(),
            "abrir no construye el índice perezoso"
        );
        assert!(
            force_chain(&doc, &tree),
            "el árbol en cadena debe usar el índice de cadena"
        );
        for number in 1..=count as u32 {
            let chain = tree.page(&doc, number);
            let plain = tree.page_plain(&doc, number);
            assert_same_page(&chain, &plain);
        }
        let p1 = tree.page(&doc, 1).unwrap();
        assert_eq!(p1.media_box, Rect::new(0.0, 0.0, 500.0, 600.0));
        assert_eq!(p1.rotate, Rotate::Deg0);
        assert!(p1.resources.get(b"XObject").is_some());
        let p6 = tree.page(&doc, 6).unwrap();
        assert_eq!(p6.media_box, Rect::new(10.0, 20.0, 110.0, 220.0));
        let p7 = tree.page(&doc, 7).unwrap();
        assert_eq!(
            p7.rotate,
            Rotate::Deg0,
            "/Rotate null no hereda el del padre"
        );
        let p8 = tree.page(&doc, 8).unwrap();
        assert_eq!(p8.rotate, Rotate::Deg180);
        let p11 = tree.page(&doc, 11).unwrap();
        assert_eq!(p11.rotate, Rotate::Deg90);
        let p151 = tree.page(&doc, 151).unwrap();
        assert_eq!(p151.media_box, Rect::new(0.0, 0.0, 100.0, 200.0));
        let p201 = tree.page(&doc, 201).unwrap();
        assert_eq!(p201.rotate, Rotate::Deg270);
        let p250 = tree.page(&doc, 250).unwrap();
        assert!(p250.resources.get(b"XObject").is_some());
        let p300 = tree.page(&doc, 300).unwrap();
        assert_eq!(p300.media_box, Rect::new(0.0, 0.0, 100.0, 200.0));
        assert_eq!(p300.rotate, Rotate::Deg270);
        assert!(p300.resources.get(b"Font").is_some());
        assert!(p300.resources.get(b"XObject").is_none());
    }

    #[test]
    fn lazy_chain_is_not_built_at_open_or_shallow_page() {
        let count = 300usize;
        let (nodes, pages, resources) = shuffled_chain_numbers(count);
        let specs = chain_specs(count, &nodes, &pages, resources, |_| {});
        let (doc, tree) = chain_document(specs);
        assert!(tree.chain.get().is_none(), "abrir no construye el índice");
        let shallow = tree.page(&doc, 1).unwrap();
        assert!(
            tree.chain.get().is_none(),
            "una página cerca de la raíz sigue por el recorrido normal"
        );
        assert_same_page(&Ok(shallow), &tree.page_plain(&doc, 1));
        let second = tree.page(&doc, 2).unwrap();
        assert!(tree.chain.get().is_none());
        assert_same_page(&Ok(second), &tree.page_plain(&doc, 2));
    }

    #[test]
    fn chain_rule_depends_on_page_and_tree_count() {
        let tree = PageTree {
            root: crate::syntax::ObjRef { num: 2, r#gen: 0 },
            count: 1_000_000,
            index: OnceLock::new(),
            chain: OnceLock::new(),
        };
        assert!(!tree.chain_pays_off(1));
        assert!(!tree.chain_pays_off(500));
        assert!(tree.chain_pays_off(1000));
        assert!(tree.chain_pays_off(500_000));
        assert!(tree.chain_pays_off(1_000_000));
        let small = PageTree {
            root: crate::syntax::ObjRef { num: 2, r#gen: 0 },
            count: 100,
            index: OnceLock::new(),
            chain: OnceLock::new(),
        };
        assert!(!small.chain_pays_off(100));
        assert!(!small.chain_pays_off(101));
    }

    #[test]
    fn chain_cycle_falls_back_and_reports_error() {
        let count = 300usize;
        let (nodes, pages, resources) = shuffled_chain_numbers(count);
        let specs = chain_specs(count, &nodes, &pages, resources, |specs| {
            let last = nodes[count - 1];
            let target = specs.iter_mut().find(|s| s.num == last).unwrap();
            target.body = format!(
                "<< /Type /Pages /Kids [{} 0 R] /Count 1 >>",
                nodes[count - 1]
            );
        });
        let (doc, tree) = chain_document(specs);
        assert!(!force_chain(&doc, &tree));
        assert!(matches!(
            tree.page(&doc, count as u32),
            Err(Error::Invalid(_))
        ));
        let error = check_both_error(&doc, &tree, count as u32);
        assert!(matches!(error, Error::Invalid(_)), "{error}");
    }

    #[test]
    fn chain_false_count_falls_back_and_never_wrong_page() {
        for wrong in [(300usize - 20 - 1) as u32, 999_999] {
            let count = 300usize;
            let (nodes, pages, resources) = shuffled_chain_numbers(count);
            let specs = chain_specs(count, &nodes, &pages, resources, |specs| {
                let target_num = nodes[20];
                let target = specs.iter_mut().find(|s| s.num == target_num).unwrap();
                let old = format!("/Count {}", count - 20);
                assert!(target.body.contains(&old));
                target.body = target.body.replacen(&old, &format!("/Count {wrong}"), 1);
            });
            let (doc, tree) = chain_document(specs);
            assert!(!force_chain(&doc, &tree));
            for number in [1, 20, 21, 22, 100, 300] {
                let chain = tree.page(&doc, number);
                let plain = tree.page_plain(&doc, number);
                assert_same_page(&chain, &plain);
            }
        }
    }

    fn assert_chain_matches_plain(doc: &Document, tree: &PageTree, count: usize) {
        for number in 1..=count as u32 {
            let chain = tree.page(doc, number);
            let plain = tree.page_plain(doc, number);
            assert_same_page(&chain, &plain);
        }
    }

    #[test]
    fn chain_with_nodes_the_fast_scanner_rejects() {
        let count = 300usize;
        let (nodes, pages, resources) = shuffled_chain_numbers(count);
        let specs = chain_specs(count, &nodes, &pages, resources, |specs| {
            // Formas que el camino rápido no reconoce y el analizador general
            // sí: comentarios, signos, claves desconocidas, cadenas con `/`.
            let shapes = [
                "<< /Type /Pages % comentario /Otra\n/Kids % otro\n[{page} 0 R {next} 0 R] /Count {count} >>",
                "<< /Count +{count} /Kids [{page} 0 R {next} 0 R] /Type /Pages >>",
                "<< /Kids [{page} 0 R%x\n {next} 0 R] /Count {count} >>",
                "<< /Kids [{page}\t0\tR {next}\r\n0\rR] /Count\t{count} /Extra (texto /Otra) >>",
                "<</Kids[{page} 0 R {next} 0 R]/Count {count}/Parent<</Foo 1>>/Type/Pages>>",
                "<< /Kids [{page} 00 R {next} 0 R] /Count 000{count} /Rotate 0 >>",
            ];
            for (i, k) in (40..100).step_by(7).enumerate() {
                let body = shapes[i % shapes.len()]
                    .replace("{page}", &pages[k].to_string())
                    .replace("{next}", &nodes[k + 1].to_string())
                    .replace("{count}", &(count - k).to_string());
                let target = specs.iter_mut().find(|s| s.num == nodes[k]).unwrap();
                target.body = body;
            }
        });
        let (doc, tree) = chain_document(specs);
        assert!(
            force_chain(&doc, &tree),
            "los nodos raros pasan por el analizador general"
        );
        assert_chain_matches_plain(&doc, &tree, count);
    }

    #[test]
    fn chain_nodes_at_end_of_object_streams() {
        let count = 300usize;
        let (nodes, pages, resources) = shuffled_chain_numbers(count);
        for split in [false, true] {
            let specs = chain_specs(count, &nodes, &pages, resources, |specs| {
                // Todos los nodos al final de su object stream; con `split`,
                // los nodos de profundidad impar van a un segundo flujo. El
                // último objeto de cada flujo es un nodo sin blanco detrás.
                specs.sort_by_key(|s| nodes.contains(&s.num));
                for s in specs.iter_mut() {
                    let depth = nodes.iter().position(|&n| n == s.num);
                    if split && depth.is_some_and(|d| d % 2 == 1) {
                        s.place = Place::Stream(1);
                    }
                }
            });
            let (doc, tree) = chain_document(specs);
            assert!(force_chain(&doc, &tree), "división {split}");
            assert_chain_matches_plain(&doc, &tree, count);
        }
    }

    fn update_nodes(base: &Built, updates: &[(u32, String)]) -> Document {
        let mut bytes = base.bytes.clone();
        let stream_num = base.xref_num + 1;
        let xref_num = stream_num + 1;
        let (stream_offset, locations) = write_object_stream(&mut bytes, stream_num, updates);
        let mut ranges: Vec<(u32, Vec<TestEntry>)> = locations
            .iter()
            .map(|&(num, index)| (num, vec![TestEntry::Compressed(stream_num, index)]))
            .collect();
        ranges.sort_by_key(|(num, _)| *num);
        ranges.push((stream_num, vec![TestEntry::Direct(stream_offset)]));
        ranges.push((xref_num, vec![TestEntry::Here]));
        write_xref_stream(
            &mut bytes,
            xref_num,
            xref_num + 1,
            1,
            &ranges,
            Some(base.xref_offset),
        );
        Document::from_bytes(bytes).unwrap()
    }

    #[test]
    fn chain_incremental_update_uses_only_the_current_copy() {
        let count = 300usize;
        let (nodes, pages, resources) = shuffled_chain_numbers(count);
        let base = build_stream_pdf(&chain_specs(count, &nodes, &pages, resources, |_| {}));
        let node_body = |k: usize, extra: &str, count_value: usize| {
            format!(
                "<< /Type /Pages /Kids [{} 0 R {} 0 R] /Count {count_value} /Parent {} 0 R{extra} >>",
                pages[k],
                nodes[k + 1],
                nodes[k - 1]
            )
        };
        // La copia nueva del nodo 100 añade un giro; la vieja sigue en el
        // primer object stream con el mismo `/Count` y no debe contar dos veces.
        let doc = update_nodes(&base, &[(nodes[100], node_body(100, " /Rotate 180", 200))]);
        assert!(doc.is_incremental());
        let tree = PageTree::open(&doc).unwrap();
        assert!(force_chain(&doc, &tree), "la copia vieja se ignora");
        assert_chain_matches_plain(&doc, &tree, count);
        assert_eq!(tree.page(&doc, 101).unwrap().rotate, Rotate::Deg180);
        assert_eq!(tree.page(&doc, 200).unwrap().rotate, Rotate::Deg180);
        assert_eq!(tree.page(&doc, 201).unwrap().rotate, Rotate::Deg270);

        // Si la copia nueva rompe la cadena, se cae al recorrido seguro.
        let broken = update_nodes(&base, &[(nodes[100], node_body(100, "", 7))]);
        let tree = PageTree::open(&broken).unwrap();
        assert!(!force_chain(&broken, &tree));
        for number in [1, 100, 101, 102, 300] {
            let chain = tree.page(&broken, number);
            let plain = tree.page_plain(&broken, number);
            assert_same_page(&chain, &plain);
        }
    }

    #[test]
    fn chain_page_out_of_range_errors() {
        let count = 300usize;
        let (nodes, pages, resources) = shuffled_chain_numbers(count);
        let specs = chain_specs(count, &nodes, &pages, resources, |_| {});
        let (doc, tree) = chain_document(specs);
        assert!(force_chain(&doc, &tree));
        for number in [0, count as u32 + 1, u32::MAX] {
            let error = tree.page(&doc, number).unwrap_err();
            assert!(matches!(error, Error::Invalid(_)), "{error}");
        }
    }

    #[test]
    #[ignore = "requiere los PDFs reales de pdf-arena"]
    fn real_infinito_chain_matches_indexed_and_generator() {
        let dir = match std::env::var_os("TESEO_ARENA_OUT") {
            Some(value) => std::path::PathBuf::from(value),
            None => std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join(".arena")
                .join("out"),
        };
        let path = dir.join("singularidad_infinito.pdf");
        if !path.exists() {
            return;
        }
        let doc = Document::open(&path).unwrap();
        let lazy = PageTree::open(&doc).unwrap();
        assert!(lazy.chain.get().is_none());
        let shallow = lazy.page(&doc, 1).unwrap();
        assert!(shallow.resources.get(b"Font").is_some());
        assert!(
            lazy.chain.get().is_none(),
            "la página 1 no debe construir el índice de cadena"
        );
        let tree = PageTree::open(&doc).unwrap();
        let index = PageIndex::build(&doc).expect("índice general");
        let first = tree.page(&doc, 999_999);
        assert!(
            matches!(tree.chain.get(), Some(Some(_))),
            "la página 999.999 debe construir el índice de cadena"
        );
        assert_same_page(&first, &tree.page_indexed(&doc, 999_999, &index));
        for number in [1u32, 2, 1000, 500_000, 982_335, 1_000_000] {
            let chain = tree.page(&doc, number);
            let indexed = tree.page_indexed(&doc, number, &index);
            assert_same_page(&chain, &indexed);
        }
        let deep = tree.page(&doc, 999_999).unwrap();
        assert_eq!(deep.media_box, Rect::new(0.0, 0.0, 595.0, 842.0));
        assert_eq!(deep.rotate, Rotate::Deg90);
        assert!(deep.resources.get(b"Font").is_some());
        assert!(deep.resources.get(b"XObject").is_some());
        let error = tree.page(&doc, 1_000_001).unwrap_err();
        assert!(matches!(error, Error::Invalid(_)), "{error}");
    }
}
