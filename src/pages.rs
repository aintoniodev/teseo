//! Árbol de páginas y herencia de atributos de página.

use crate::document::Document;
use crate::error::Error;
use crate::geom::Rect;
use crate::scene::Group;
use crate::syntax::{Dict, Obj, ObjRef};
use std::sync::Arc;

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
        Ok(Self { root, count })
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
            let mut chosen: Option<(ObjRef, Obj)> = None;
            for kid in kids.iter() {
                let kid_ref = kid
                    .as_ref()
                    .ok_or_else(|| Error::Invalid("kid no es referencia".into()))?;
                let kid_obj = doc.resolve(kid_ref)?;
                let kid_dict = kid_obj
                    .as_dict()
                    .ok_or_else(|| Error::Invalid("kid no es diccionario".into()))?;
                let kid_count = if let Some(kids) = kid_dict.get(b"Kids")
                    && !matches!(doc.deref(kids)?, Obj::Null)
                {
                    let count_obj = kid_dict.get(b"Count").ok_or(Error::Missing("Count"))?;
                    let count_val = doc.deref(count_obj)?;
                    count_val
                        .as_i64()
                        .and_then(|n| u32::try_from(n).ok())
                        .ok_or_else(|| Error::Invalid("Count no válido".into()))?
                } else {
                    1
                };
                if remaining > kid_count {
                    remaining -= kid_count;
                    continue;
                }
                chosen = Some((kid_ref, kid_obj));
                break;
            }
            let Some((next_ref, next_obj)) = chosen else {
                return Err(Error::Invalid("Count no coincide con el árbol".into()));
            };
            current_ref = next_ref;
            current_obj = Some(next_obj);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{PageTree, Rotate};
    use crate::document::Document;
    use crate::syntax::{Dict, ObjRef};
    use std::sync::Arc;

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
}
