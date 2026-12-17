//! Lectura del `/Group` de la página.
//!
//! `PageInfo` no guarda el diccionario de la página, así que se localiza en el
//! árbol recorriéndolo sin recursión y comparando sus `/Contents`.

use crate::content::resources::parse_group_value;
use crate::document::Document;
use crate::error::Error;
use crate::pages::PageInfo;
use crate::scene::Group;
use crate::syntax::{Dict, Obj, ObjRef};

fn contents_match(doc: &Document, dict: &Dict, expected: &[ObjRef]) -> Result<bool, Error> {
    let Some(raw) = dict.get(b"Contents") else {
        return Ok(expected.is_empty());
    };
    let resolved = doc.deref(raw)?;
    match resolved {
        Obj::Null => Ok(expected.is_empty()),
        Obj::Stream(_) => match raw.as_ref() {
            Some(r) => Ok(expected.len() == 1 && expected[0] == r),
            None => Ok(false),
        },
        Obj::Array(items) => {
            if items.len() != expected.len() {
                return Ok(false);
            }
            for (item, want) in items.iter().zip(expected.iter()) {
                match item.as_ref() {
                    Some(r) if r == *want => {}
                    _ => return Ok(false),
                }
            }
            Ok(true)
        }
        _ => Ok(false),
    }
}

pub fn page_group(doc: &Document, page: &PageInfo) -> Result<Option<Group>, Error> {
    let trailer = doc.trailer()?;
    let catalog_ref = trailer
        .get(b"Root")
        .and_then(Obj::as_ref)
        .ok_or(Error::Missing("Root"))?;
    let catalog = doc.resolve(catalog_ref)?;
    let catalog_dict = catalog
        .as_dict()
        .ok_or_else(|| Error::Invalid("catálogo no es diccionario".into()))?;
    let pages_ref = catalog_dict
        .get(b"Pages")
        .and_then(Obj::as_ref)
        .ok_or(Error::Missing("Pages"))?;
    let limit = doc.object_count().saturating_mul(4).saturating_add(64);
    let mut stack: Vec<ObjRef> = vec![pages_ref];
    let mut steps = 0usize;
    while let Some(reference) = stack.pop() {
        steps += 1;
        if steps > limit {
            return Err(Error::Invalid(
                "árbol de páginas con ciclo o demasiado profundo".into(),
            ));
        }
        let obj = doc.resolve(reference)?;
        let Some(dict) = obj.as_dict() else {
            continue;
        };
        let kids_raw = match dict.get(b"Kids") {
            None => None,
            Some(raw) => {
                if matches!(doc.deref(raw)?, Obj::Null) {
                    None
                } else {
                    Some(raw)
                }
            }
        };
        let Some(kids_raw) = kids_raw else {
            if contents_match(doc, dict, &page.contents)? {
                return parse_group_value(doc, dict.get(b"Group"));
            }
            continue;
        };
        let kids_obj = doc.deref(kids_raw)?;
        let kids = kids_obj
            .as_array()
            .ok_or_else(|| Error::Invalid("Kids no es array".into()))?;
        for kid in kids.iter().rev() {
            let child = kid
                .as_ref()
                .ok_or_else(|| Error::Invalid("kid no es referencia".into()))?;
            stack.push(child);
        }
    }
    Ok(None)
}
