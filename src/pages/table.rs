//! Tabla de páginas: qué objeto es cada página y qué atributos hereda.
//!
//! Recorre el árbol real una vez, con las mismas decisiones que el recorrido
//! por página (mandan los `/Count`), y solo apunta lo que ese recorrido daría.
//! Lo que no se apunta (árbol roto) lo resuelve el recorrido, que da su error.

use super::index::{Indexed, NodeAttrs, PageIndex};
use super::{indexed_lookup, kid_count_normal, kids_of};
use crate::document::Document;
use crate::syntax::{Obj, ObjRef};

/// Casilla sin página.
const UNFILLED: u32 = u32::MAX;

#[derive(Clone, Copy)]
struct Slot {
    page: ObjRef,
    attrs: u32,
}

pub(super) struct PageTable {
    slots: Vec<Slot>,
    attrs: Vec<NodeAttrs>,
}

/// Nodo interno a medio recorrer: sus hijos cubren las páginas desde `next`
/// hasta `end`, contando desde cero.
struct Frame {
    kids: std::vec::IntoIter<Option<ObjRef>>,
    next: u64,
    end: u64,
    attrs: u32,
}

/// Secuencias de objetos distintas que se han tocado.
struct Tracker {
    seen: Vec<u32>,
    limit: usize,
}

impl Tracker {
    /// `false` cuando resolver `reference` pasaría del límite.
    fn admits(&mut self, doc: &Document, reference: ObjRef) -> bool {
        match doc.compressed_stream_of(reference) {
            Some(stream) if !self.seen.contains(&stream) => {
                self.seen.push(stream);
                self.seen.len() <= self.limit
            }
            _ => true,
        }
    }
}

/// Lo que el recorrido sabe de un hijo antes de decidir si entra en él.
enum Kid<'a> {
    Indexed(Indexed<'a>),
    Resolved(Obj, u32),
}

impl Kid<'_> {
    fn count(&self) -> u32 {
        match self {
            Kid::Indexed(Indexed::Leaf) => 1,
            Kid::Indexed(Indexed::Node(node)) => node.count,
            Kid::Resolved(_, count) => *count,
        }
    }
}

struct Walk<'a> {
    doc: &'a Document,
    index: Option<&'a PageIndex>,
    tracker: Option<Tracker>,
    table: PageTable,
    stack: Vec<Frame>,
}

impl<'a> Walk<'a> {
    /// `None` si el nodo no se deja leer. `Err` si hay que tener el índice.
    fn kid(&mut self, reference: ObjRef) -> Result<Option<Kid<'a>>, NeedIndex> {
        if let Some(found) = self.index.and_then(|i| indexed_lookup(i, reference)) {
            return Ok(Some(Kid::Indexed(found)));
        }
        if let Some(tracker) = &mut self.tracker
            && !tracker.admits(self.doc, reference)
        {
            return Err(NeedIndex);
        }
        let Ok(obj) = self.doc.resolve(reference) else {
            return Ok(None);
        };
        Ok(kid_count_normal(self.doc, reference, &obj)
            .ok()
            .map(|count| Kid::Resolved(obj, count)))
    }

    /// Entra en un nodo que cubre las páginas `start..end`.
    fn enter(&mut self, reference: ObjRef, kid: Kid<'a>, start: u64, end: u64, attrs: u32) {
        let mut own = self.table.attrs[attrs as usize].clone();
        let (changed, kids) = match kid {
            Kid::Indexed(Indexed::Leaf) => return self.table.put(start, reference, attrs),
            Kid::Indexed(Indexed::Node(node)) => {
                let changed = node.attrs.map(|found| own.overlay(found)).is_some();
                (changed, node.kids.iter().copied().map(Some).collect())
            }
            Kid::Resolved(obj, _) => {
                let Some(dict) = obj.as_dict() else { return };
                let Ok(kids) = kids_of(self.doc, dict) else {
                    return;
                };
                let Some(kids) = kids else {
                    return self.table.put(start, reference, attrs);
                };
                let Ok(changed) = own.apply(self.doc, dict) else {
                    return;
                };
                (changed, kids.iter().map(Obj::as_ref).collect::<Vec<_>>())
            }
        };
        let attrs = if changed {
            self.table.attrs.push(own);
            (self.table.attrs.len() - 1) as u32
        } else {
            attrs
        };
        self.stack.push(Frame {
            kids: kids.into_iter(),
            next: start,
            end,
            attrs,
        });
    }

    /// Recorre lo apilado. La profundidad y el número de hijos mirados están
    /// acotados para que un ciclo no lo alargue.
    fn run(&mut self, mut budget: u64) -> Result<(), NeedIndex> {
        let max_depth = self.doc.object_count().max(1);
        while let Some(frame) = self.stack.last_mut() {
            let (next, end, attrs) = (frame.next, frame.end, frame.attrs);
            let reference = match frame.kids.next() {
                Some(Some(reference)) if next < end && budget > 0 => reference,
                _ => {
                    self.stack.pop();
                    continue;
                }
            };
            budget -= 1;
            let Some(kid) = self.kid(reference)? else {
                // El recorrido por página falla aquí y no llega a sus hermanos.
                self.stack.pop();
                continue;
            };
            let after = next + u64::from(kid.count());
            if let Some(frame) = self.stack.last_mut() {
                frame.next = after;
            }
            if after > next && self.stack.len() < max_depth {
                self.enter(reference, kid, next, after.min(end), attrs);
            }
        }
        Ok(())
    }
}

/// El recorrido ha tocado demasiadas secuencias de objetos sin índice.
pub(super) struct NeedIndex;

impl PageTable {
    /// Recorre el árbol desde `root`. Sin `index`, `max_streams` limita las
    /// secuencias de objetos que se resuelven una a una.
    pub(super) fn build(
        doc: &Document,
        root: ObjRef,
        count: u32,
        index: Option<&PageIndex>,
        max_streams: Option<usize>,
    ) -> Result<Self, NeedIndex> {
        // Cada página es un objeto: un `/Count` mayor no merece sus casillas.
        let len = (count as usize).min(doc.object_count());
        let empty = Slot {
            page: ObjRef { num: 0, r#gen: 0 },
            attrs: UNFILLED,
        };
        let mut walk = Walk {
            doc,
            index,
            tracker: max_streams.map(|limit| Tracker {
                seen: Vec::new(),
                limit,
            }),
            table: PageTable {
                slots: vec![empty; len],
                attrs: vec![NodeAttrs::default()],
            },
            stack: Vec::new(),
        };
        // La raíz cubre todas las páginas, diga lo que diga como hijo.
        if len > 0
            && let Ok(obj) = doc.resolve(root)
        {
            walk.enter(root, Kid::Resolved(obj, count), 0, len as u64, 0);
        }
        let budget = (doc.object_count() as u64)
            .saturating_mul(2)
            .saturating_add(u64::from(count));
        walk.run(budget)?;
        Ok(walk.table)
    }

    fn put(&mut self, position: u64, page: ObjRef, attrs: u32) {
        if let Some(slot) = self.slots.get_mut(position as usize) {
            *slot = Slot { page, attrs };
        }
    }

    /// Página `number` (desde 1) y lo que hereda, si quedó apuntada.
    pub(super) fn get(&self, number: u32) -> Option<(ObjRef, &NodeAttrs)> {
        let slot = self.slots.get(number.checked_sub(1)? as usize)?;
        let attrs = self.attrs.get(slot.attrs as usize)?;
        Some((slot.page, attrs))
    }
}
