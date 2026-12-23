//! Vértices de retícula que suma una página entre todos sus sombreados.

use crate::document::Document;
use crate::error::Error;
use crate::shading::{MAX_PAGE_VERTICES, Shading, ShadingKind};
use crate::syntax::{Obj, ObjRef};
use std::collections::HashMap;

/// Lo gastado y el sitio que tuvo cada sombreado: leído otra vez, en otro
/// trozo, sale igual.
#[derive(Default)]
pub(crate) struct MeshBudget {
    used: usize,
    rooms: HashMap<ObjRef, usize>,
}

impl MeshBudget {
    /// El sombreado `raw`, leído con el sitio que queda. `prefetched` se
    /// aprovecha si cabe en él.
    pub(crate) fn take(
        &mut self,
        doc: &Document,
        raw: &Obj,
        prefetched: Option<Shading>,
    ) -> Result<Shading, Error> {
        let reference = raw.as_ref();
        let known = reference.and_then(|r| self.rooms.get(&r).copied());
        let room = known.unwrap_or(MAX_PAGE_VERTICES.saturating_sub(self.used));
        let shading = match prefetched.filter(|s| vertices(s) <= room) {
            Some(shading) => shading,
            None => Shading::parse_within(doc, raw, room)?,
        };
        if known.is_none() {
            self.used = self.used.saturating_add(vertices(&shading));
            if let Some(reference) = reference {
                self.rooms.insert(reference, room);
            }
        }
        Ok(shading)
    }
}

fn vertices(shading: &Shading) -> usize {
    match &shading.kind {
        ShadingKind::LatticeMesh { columns, rows, .. } => {
            (*columns as usize).saturating_mul(*rows as usize)
        }
        _ => 0,
    }
}

/// Si `value` es un sombreado de retícula.
pub(crate) fn is_lattice(doc: &Document, value: &Obj) -> bool {
    doc.deref(value).ok().is_some_and(|obj| {
        obj.as_dict()
            .and_then(|dict| dict.get(b"ShadingType"))
            .is_some_and(|v| doc.deref(v).ok().and_then(|v| v.as_i64()) == Some(5))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::content::deferred::tests::{file, stream, zlib};

    #[test]
    fn the_page_adds_up_its_lattices() {
        let data = vec![7u8; 300 * 400 * 3];
        let dict = "/ShadingType 5 /ColorSpace /DeviceGray /BitsPerCoordinate 8 \
                    /BitsPerComponent 8 /Decode [0 255 0 255 0 1] /VerticesPerRow 300 \
                    /Filter /FlateDecode";
        let body = stream(dict, &zlib(&data));
        let pdf = file("", b"", "<< >>", &[body.clone(), body]);
        let doc = Document::from_bytes(pdf).unwrap();
        let mesh = |num| Obj::Ref(ObjRef { num, r#gen: 0 });
        let mut budget = MeshBudget {
            used: MAX_PAGE_VERTICES - 130_000,
            ..MeshBudget::default()
        };
        let first = vertices(&budget.take(&doc, &mesh(5), None).unwrap());
        assert_eq!(first, 120_000);
        // Ya no queda sitio: la segunda se diezma, y la primera sale como antes.
        let second = vertices(&budget.take(&doc, &mesh(6), None).unwrap());
        assert!(second <= 1 << 16, "{second}");
        let again = vertices(&budget.take(&doc, &mesh(5), None).unwrap());
        assert_eq!(again, first);
    }
}
