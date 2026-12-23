//! Cuántas páginas hay bajo un nodo: lo que diga `/Count` y, si falta o no es
//! un número, las hojas que se encuentren.

use crate::document::Document;
use crate::error::Error;
use crate::syntax::{Dict, Obj, ObjRef};
use std::collections::HashSet;

pub(super) fn of(doc: &Document, node: ObjRef, dict: &Dict) -> Result<u32, Error> {
    let declared = match dict.get(b"Count") {
        Some(value) => doc.deref(value)?.as_i64(),
        None => None,
    };
    match declared.and_then(|n| u32::try_from(n).ok()) {
        Some(count) => Ok(count),
        None => leaves(doc, node, dict),
    }
}

/// Las hojas bajo `dict`. La cuenta de cada nodo del subárbol se guarda, y
/// bajar por un árbol hondo no lo recorre en cada nivel.
fn leaves(doc: &Document, node: ObjRef, dict: &Dict) -> Result<u32, Error> {
    if let Some(count) = doc.page_count_of(node) {
        return Ok(count);
    }
    let Some(kids) = dict.get(b"Kids") else {
        return Ok(1);
    };
    // Con `Some`, los hijos del nodo ya están contados desde esa cifra.
    let mut pending: Vec<(Obj, Option<(ObjRef, u32)>)> = vec![(kids.clone(), None)];
    let mut seen: HashSet<ObjRef> = HashSet::from([node]);
    let mut count = 0u32;
    while let Some((item, done)) = pending.pop() {
        if let Some((node, before)) = done {
            doc.remember_page_count(node, count - before);
            continue;
        }
        let reference = item.as_ref();
        if let Some(r) = reference {
            if !seen.insert(r) {
                continue;
            }
            if let Some(known) = doc.page_count_of(r) {
                count = count.saturating_add(known);
                continue;
            }
        }
        match doc.deref(&item)? {
            Obj::Array(kids) => pending.extend(kids.iter().map(|kid| (kid.clone(), None))),
            Obj::Dict(node) => match node.get(b"Kids") {
                Some(kids) => {
                    if let Some(r) = reference {
                        pending.push((Obj::Null, Some((r, count))));
                    }
                    pending.push((kids.clone(), None));
                }
                None => count = count.saturating_add(1),
            },
            _ => {}
        }
    }
    doc.remember_page_count(node, count);
    Ok(count)
}
