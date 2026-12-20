//! Contenido opcional (ISO 32000 §8.11): qué capas oculta la configuración
//! por defecto del documento.

use std::collections::HashSet;

use crate::document::Document;
use crate::syntax::{Dict, Obj, ObjRef};

const MAX_EXPRESSION_DEPTH: usize = 32;
const MAX_EXPRESSION_NODES: usize = 4096;

/// Grupos apagados por `/OCProperties /D`. Lo mal formado se ignora: ante la
/// duda el contenido se ve.
#[derive(Debug, Default)]
pub struct OptionalContent {
    /// El documento tiene `/OCProperties`: sin él no se oculta nada.
    declared: bool,
    hidden: HashSet<ObjRef>,
}

impl OptionalContent {
    pub fn load(doc: &Document) -> Self {
        let mut content = Self::default();
        let Some(properties) = properties(doc) else {
            return content;
        };
        content.declared = true;
        let Some(config) = entry_dict(doc, &properties, b"D") else {
            return content;
        };
        let off = entry(doc, &config, b"BaseState");
        if off.as_ref().and_then(Obj::as_name) == Some(b"OFF") {
            content.hidden.extend(references(doc, &properties, b"OCGs"));
            for group in references(doc, &config, b"ON") {
                content.hidden.remove(&group);
            }
        }
        content.hidden.extend(references(doc, &config, b"OFF"));
        content
    }

    /// `object` es el valor de `/OC` o de la lista de propiedades: un grupo o
    /// una pertenencia (OCMD).
    pub fn is_hidden(&self, doc: &Document, object: &Obj) -> bool {
        if !self.declared {
            return false;
        }
        let Ok(resolved) = doc.deref(object) else {
            return false;
        };
        let Some(dict) = as_dict(&resolved) else {
            return false;
        };
        let kind = entry(doc, dict, b"Type");
        if kind.as_ref().and_then(Obj::as_name) == Some(b"OCMD") {
            return !self.membership_visible(doc, dict);
        }
        matches!(object, Obj::Ref(group) if self.hidden.contains(group))
    }

    fn membership_visible(&self, doc: &Document, dict: &Dict) -> bool {
        if let Some(expression) = entry(doc, dict, b"VE") {
            let mut budget = MAX_EXPRESSION_NODES;
            if let Some(visible) = self.evaluate(doc, &expression, 0, &mut budget) {
                return visible;
            }
        }
        let groups: Vec<bool> = match dict.get(b"OCGs") {
            None => Vec::new(),
            Some(raw) => match doc.deref(raw) {
                Ok(Obj::Array(items)) => items.iter().filter_map(|i| self.group_on(i)).collect(),
                _ => self.group_on(raw).into_iter().collect(),
            },
        };
        if groups.is_empty() {
            return true;
        }
        let policy = entry(doc, dict, b"P");
        match policy.as_ref().and_then(Obj::as_name) {
            Some(b"AllOn") => groups.iter().all(|&on| on),
            Some(b"AnyOff") => groups.iter().any(|&on| !on),
            Some(b"AllOff") => groups.iter().all(|&on| !on),
            _ => groups.iter().any(|&on| on),
        }
    }

    fn group_on(&self, object: &Obj) -> Option<bool> {
        match object {
            Obj::Ref(group) => Some(!self.hidden.contains(group)),
            _ => None,
        }
    }

    /// Expresión de visibilidad `/VE`; `None` si está mal formada.
    fn evaluate(
        &self,
        doc: &Document,
        expression: &Obj,
        depth: usize,
        budget: &mut usize,
    ) -> Option<bool> {
        *budget = budget.checked_sub(1)?;
        if depth > MAX_EXPRESSION_DEPTH {
            return None;
        }
        let resolved = doc.deref(expression).ok()?;
        let Obj::Array(items) = &resolved else {
            return self.group_on(expression);
        };
        let (operator, operands) = items.split_first()?;
        let mut values = Vec::new();
        for operand in operands {
            values.push(self.evaluate(doc, operand, depth + 1, budget)?);
        }
        match (doc.deref(operator).ok()?.as_name()?, values.as_slice()) {
            (b"Not", [value]) => Some(!value),
            (b"And", [_, ..]) => Some(values.iter().all(|&v| v)),
            (b"Or", [_, ..]) => Some(values.iter().any(|&v| v)),
            _ => None,
        }
    }
}

/// Indica si el documento declara contenido opcional.
pub fn is_declared(doc: &Document) -> bool {
    properties(doc).is_some()
}

fn properties(doc: &Document) -> Option<Dict> {
    let root = doc.trailer().ok()?.get(b"Root")?;
    let catalog = doc.deref(root).ok()?;
    let catalog = as_dict(&catalog)?;
    entry_dict(doc, catalog, b"OCProperties")
}

fn as_dict(object: &Obj) -> Option<&Dict> {
    match object {
        Obj::Dict(dict) => Some(dict),
        Obj::Stream(stream) => Some(&stream.dict),
        _ => None,
    }
}

fn entry(doc: &Document, dict: &Dict, key: &[u8]) -> Option<Obj> {
    doc.deref(dict.get(key)?).ok()
}

fn entry_dict(doc: &Document, dict: &Dict, key: &[u8]) -> Option<Dict> {
    as_dict(&entry(doc, dict, key)?).cloned()
}

fn references(doc: &Document, dict: &Dict, key: &[u8]) -> Vec<ObjRef> {
    match entry(doc, dict, key) {
        Some(Obj::Array(items)) => items
            .iter()
            .filter_map(|item| match item {
                Obj::Ref(reference) => Some(*reference),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// Anidamiento de `BMC`/`BDC`…`EMC` de un flujo.
#[derive(Debug, Default, Clone, Copy)]
pub struct MarkedContent {
    depth: u32,
    /// Nivel de la secuencia oculta más exterior.
    hidden_at: Option<u32>,
}

impl MarkedContent {
    pub fn begin(&mut self, hidden: bool) {
        self.depth = self.depth.saturating_add(1);
        if hidden && self.hidden_at.is_none() {
            self.hidden_at = Some(self.depth);
        }
    }

    pub fn end(&mut self) {
        if self.hidden_at == Some(self.depth) {
            self.hidden_at = None;
        }
        self.depth = self.depth.saturating_sub(1);
    }

    pub fn hidden(&self) -> bool {
        self.hidden_at.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Grupos 3 (encendido) y 4 (apagado); el resto, los objetos dados.
    fn document(config: &str, objects: &[&str]) -> Document {
        let catalog = format!(
            "<< /Type /Catalog /Pages 2 0 R /OCProperties << /OCGs [3 0 R 4 0 R] /D << {config} >> >> >>"
        );
        let base = [
            catalog.as_str(),
            "<< /Type /Pages /Kids [] /Count 0 >>",
            "<< /Type /OCG /Name (a) >>",
            "<< /Type /OCG /Name (b) >>",
        ];
        let mut pdf = b"%PDF-1.7\n".to_vec();
        let mut offsets = Vec::new();
        for (i, body) in base.iter().chain(objects).enumerate() {
            offsets.push(pdf.len());
            pdf.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", i + 1).as_bytes());
        }
        let xref = pdf.len();
        let count = offsets.len() + 1;
        pdf.extend_from_slice(format!("xref\n0 {count}\n0000000000 65535 f \n").as_bytes());
        for offset in offsets {
            pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        let trailer =
            format!("trailer\n<< /Size {count} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n");
        pdf.extend_from_slice(trailer.as_bytes());
        Document::from_bytes(pdf).unwrap()
    }

    fn hidden(doc: &Document, num: u32) -> bool {
        OptionalContent::load(doc).is_hidden(doc, &Obj::Ref(ObjRef { num, r#gen: 0 }))
    }

    #[test]
    fn default_configuration() {
        let doc = document("/OFF [4 0 R]", &[]);
        assert!(!hidden(&doc, 3) && hidden(&doc, 4));
        let doc = document("/BaseState /OFF /ON [4 0 R]", &[]);
        assert!(hidden(&doc, 3) && !hidden(&doc, 4));
        let doc = document("/BaseState /OFF /ON [3 0 R] /OFF [3 0 R]", &[]);
        assert!(hidden(&doc, 3));
    }

    #[test]
    fn membership_policies_and_expressions() {
        let cases = [
            ("/OCGs [3 0 R 4 0 R]", false),
            ("/OCGs [3 0 R 4 0 R] /P /AllOn", true),
            ("/OCGs [3 0 R 4 0 R] /P /AnyOff", false),
            ("/OCGs [3 0 R 4 0 R] /P /AllOff", true),
            ("/OCGs 4 0 R", true),
            ("/OCGs []", false),
            ("/P /AllOff", false),
            ("/VE [/Not 3 0 R] /OCGs 3 0 R", true),
            ("/VE [/And 3 0 R [/Not 4 0 R]]", false),
            ("/VE [/Or 4 0 R [/And 4 0 R 3 0 R]]", true),
            ("/VE [/Xor 3 0 R] /OCGs 4 0 R", true),
        ];
        for (body, expected) in cases {
            let ocmd = format!("<< /Type /OCMD {body} >>");
            let doc = document("/OFF [4 0 R]", &[&ocmd]);
            assert_eq!(hidden(&doc, 5), expected, "{body}");
        }
    }

    #[test]
    fn cyclic_expressions_end() {
        let doc = document("", &["<< /Type /OCMD /VE 6 0 R >>", "[/Not 6 0 R]"]);
        assert!(!hidden(&doc, 5));
    }

    #[test]
    fn nesting_tracks_the_outermost_hidden_level() {
        let mut marks = MarkedContent::default();
        marks.end();
        marks.begin(false);
        marks.begin(true);
        marks.begin(true);
        marks.end();
        assert!(marks.hidden());
        marks.end();
        assert!(!marks.hidden());
    }
}
