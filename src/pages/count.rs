//! Cuántas páginas hay bajo un nodo: lo que diga `/Count` y, si falta o no es
//! un número, las hojas que se encuentren.

use crate::document::Document;
use crate::error::Error;
use crate::syntax::{Dict, Obj, ObjRef};
use std::collections::HashSet;

pub(super) fn of(doc: &Document, dict: &Dict) -> Result<u32, Error> {
    let declared = match dict.get(b"Count") {
        Some(value) => doc.deref(value)?.as_i64(),
        None => None,
    };
    match declared.and_then(|n| u32::try_from(n).ok()) {
        Some(count) => Ok(count),
        None => leaves(doc, dict),
    }
}

/// Las hojas bajo `dict`; cada nodo se mira una vez.
fn leaves(doc: &Document, dict: &Dict) -> Result<u32, Error> {
    let Some(kids) = dict.get(b"Kids") else {
        return Ok(1);
    };
    let mut pending: Vec<Obj> = vec![kids.clone()];
    let mut seen: HashSet<ObjRef> = HashSet::new();
    let mut count = 0u32;
    while let Some(item) = pending.pop() {
        if let Obj::Ref(r) = item
            && !seen.insert(r)
        {
            continue;
        }
        match doc.deref(&item)? {
            Obj::Array(kids) => pending.extend(kids.iter().cloned()),
            Obj::Dict(node) => match node.get(b"Kids") {
                Some(kids) => pending.push(kids.clone()),
                None => count = count.saturating_add(1),
            },
            _ => {}
        }
    }
    Ok(count)
}
