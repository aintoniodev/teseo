//! Reconstrucción del índice de un fichero dañado. ISO 32000 no dice qué hacer
//! cuando la xref no cuadra: se recorre el fichero una vez en busca de
//! `N G obj`, `trailer` y flujos de objetos, y gana la definición más
//! adelantada en el fichero, como en una actualización incremental.

use super::{Document, XrefEntry, XrefStorage, XrefTable, merge_missing};
use crate::crypt::Decryption;
use crate::error::Error;
use crate::source::Source;
use crate::syntax::{Dict, Lexer, Obj, ObjRef, Token};

/// Bytes que se leen como mucho para un diccionario suelto (`trailer`, xref).
const DICT_WINDOW: usize = 1 << 16;
/// Diccionarios de `trailer` o de xref en flujo que se leen como mucho.
const MAX_TRAILERS: usize = 64;
/// Definiciones de objeto que se guardan como mucho.
const MAX_FOUND: usize = 8_000_000;
/// Bytes de flujos de objetos que se descomprimen como mucho.
const MAX_PACKED_BYTES: usize = 1 << 30;

#[derive(Clone, Copy)]
struct Found {
    num: u32,
    generation: u16,
    offset: usize,
}

#[derive(Default)]
struct Scan {
    objects: Vec<Found>,
    /// Posición tras cada palabra `trailer`.
    trailers: Vec<usize>,
    /// Índices en `objects` de los que mencionan `/ObjStm`, `/XRef` o
    /// `/Catalog`.
    object_streams: Vec<usize>,
    xref_streams: Vec<usize>,
    catalogs: Vec<usize>,
}

/// Definición de un objeto y la posición que decide cuál manda.
type Definition = (u32, usize, XrefEntry);

fn is_white(b: u8) -> bool {
    matches!(b, 0x00 | 0x09 | 0x0a | 0x0c | 0x0d | 0x20)
}

fn is_break(b: u8) -> bool {
    is_white(b) || b"()<>[]{}/%".contains(&b)
}

/// Dónde empieza `needle` en `data` a partir de `from`.
pub(super) fn find(data: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    let (&first, rest) = needle.split_first()?;
    let mut at = from;
    while let Some(hit) = data.get(at..)?.iter().position(|&b| b == first) {
        at += hit;
        if data[at + 1..].starts_with(rest) {
            return Some(at);
        }
        at += 1;
    }
    None
}

/// El número que termina justo antes de `end`, y dónde empieza.
fn number_before(data: &[u8], end: usize) -> Option<(u64, usize)> {
    let mut start = end;
    while start > 0 && end - start <= 10 && data[start - 1].is_ascii_digit() {
        start -= 1;
    }
    if start == end || end - start > 10 {
        return None;
    }
    let value = data[start..end]
        .iter()
        .fold(0u64, |acc, &d| acc * 10 + u64::from(d - b'0'));
    Some((value, start))
}

fn space_before(data: &[u8], end: usize) -> usize {
    let mut at = end;
    while at > 0 && is_white(data[at - 1]) {
        at -= 1;
    }
    at
}

/// La cabecera `N G obj` cuyo `obj` está en `at`.
fn object_header(data: &[u8], at: usize) -> Option<Found> {
    if data.get(at + 3).is_some_and(|&b| !is_break(b)) {
        return None;
    }
    let end = space_before(data, at);
    if end == at {
        return None;
    }
    let (generation, start) = number_before(data, end)?;
    let end = space_before(data, start);
    if end == start {
        return None;
    }
    let (num, offset) = number_before(data, end)?;
    Some(Found {
        num: u32::try_from(num).ok()?,
        generation: u16::try_from(generation).unwrap_or(u16::MAX),
        offset,
    })
}

fn scan(data: &[u8]) -> Scan {
    let mut scan = Scan::default();
    let mut at = 0;
    // Tras una búsqueda fallida de `endstream` ya no se vuelve a buscar.
    let mut endstreams = true;
    while at < data.len() && scan.objects.len() < MAX_FOUND {
        let rest = &data[at..];
        match data[at] {
            b'o' if rest.starts_with(b"obj") => {
                if let Some(found) = object_header(data, at) {
                    scan.objects.push(found);
                }
            }
            // Los datos de un flujo no se miran: pueden llevar otro PDF.
            b's' if endstreams && rest.starts_with(b"stream") => {
                if data[..space_before(data, at)].ends_with(b">>") {
                    match find(data, at + 6, b"endstream") {
                        Some(end) => at = end + 8,
                        None => endstreams = false,
                    }
                }
            }
            b't' if rest.starts_with(b"trailer") => scan.trailers.push(at + 7),
            b'/' => scan.note_name(rest),
            _ => {}
        }
        at += 1;
    }
    scan
}

impl Scan {
    fn note_name(&mut self, rest: &[u8]) {
        let Some(last) = self.objects.len().checked_sub(1) else {
            return;
        };
        let named = |name: &[u8]| {
            rest.starts_with(name) && rest.get(name.len()).is_none_or(|&b| is_break(b))
        };
        let list = if named(b"/ObjStm") {
            &mut self.object_streams
        } else if named(b"/XRef") {
            &mut self.xref_streams
        } else if named(b"/Catalog") {
            &mut self.catalogs
        } else {
            return;
        };
        if list.last() != Some(&last) {
            list.push(last);
        }
    }

    /// Claves de todos los `trailer` y xref en flujo; manda el último.
    fn trailer(&self, data: &[u8]) -> Dict {
        let mut places: Vec<(usize, bool)> = self.trailers.iter().map(|&p| (p, false)).collect();
        places.extend(
            self.xref_streams
                .iter()
                .map(|&i| (self.objects[i].offset, true)),
        );
        places.sort_unstable();
        let mut trailer = Dict::new();
        for &(start, is_object) in places.iter().rev().take(MAX_TRAILERS) {
            let end = data.len().min(start.saturating_add(DICT_WINDOW));
            let mut lex = Lexer::new(&data[..end], start);
            if is_object && !(0..3).all(|_| lex.next().is_ok()) {
                continue;
            }
            if let Ok(Obj::Dict(dict)) = lex.parse_object() {
                merge_missing(&mut trailer, &dict);
            }
        }
        trailer
    }
}

fn table(mut definitions: Vec<Definition>) -> XrefTable {
    definitions.sort_unstable_by_key(|&(num, at, _)| (num, at));
    let mut entries: Vec<(u32, XrefEntry)> = Vec::with_capacity(definitions.len());
    for (num, _, entry) in definitions {
        match entries.last_mut() {
            Some(last) if last.0 == num => last.1 = entry,
            _ => entries.push((num, entry)),
        }
    }
    XrefTable {
        count: entries.len(),
        max_num: entries.last().map_or(0, |&(num, _)| num),
        storage: XrefStorage::Sparse(entries),
    }
}

/// Añade los objetos que van dentro de flujos de objetos.
fn compressed(doc: &Document, scan: &Scan, definitions: &mut Vec<Definition>) {
    let mut inflated = 0usize;
    for &index in &scan.object_streams {
        let found = scan.objects[index];
        // Sustituido por otra definición posterior.
        if doc.xref.get(found.num).offset() != found.offset as u64 {
            continue;
        }
        let Ok(stream) = doc.object_stream_for_index(found.num) else {
            continue;
        };
        inflated = inflated.saturating_add(stream.data.len());
        if inflated > MAX_PACKED_BYTES {
            return;
        }
        for (i, &(num, _)) in stream.pairs.iter().enumerate() {
            if definitions.len() >= MAX_FOUND {
                return;
            }
            let entry = XrefEntry::compressed(found.num, i as u32);
            definitions.push((num, found.offset, entry));
        }
    }
}

fn is_catalog(obj: &Obj) -> bool {
    let Obj::Dict(dict) = obj else {
        return false;
    };
    matches!(dict.get(b"Type"), Some(Obj::Name(n)) if n.as_ref() == b"Catalog")
}

/// Un catálogo entre los objetos sueltos (el último) o los comprimidos.
fn find_catalog(doc: &Document, scan: &Scan, definitions: &[Definition]) -> Option<ObjRef> {
    let direct = scan.catalogs.iter().rev().map(|&i| {
        let found = scan.objects[i];
        ObjRef {
            num: found.num,
            r#gen: found.generation,
        }
    });
    let packed = definitions
        .iter()
        .rev()
        .filter(|(_, _, entry)| entry.tag() == 2)
        .map(|&(num, _, _)| ObjRef { num, r#gen: 0 });
    direct
        .chain(packed)
        .find(|&r| doc.resolve(r).is_ok_and(|obj| is_catalog(&obj)))
}

/// Abre el documento ignorando su xref.
pub(super) fn recover(source: &Source) -> Result<Document, Error> {
    let data: &[u8] = source;
    let scan = scan(data);
    if scan.objects.is_empty() {
        return Err(Error::Missing("objetos"));
    }
    let mut definitions: Vec<Definition> = scan
        .objects
        .iter()
        .map(|f| {
            let entry = XrefEntry::in_use(f.offset as u64, f.generation);
            (f.num, f.offset, entry)
        })
        .collect();
    let trailer = scan.trailer(data);
    let mut doc = Document::new(source.clone(), table(definitions.clone()), trailer);
    doc.rebuilt();
    doc.crypt = Decryption::open(&doc.trailer, data.len(), &mut |obj| doc.deref(obj))?;
    compressed(&doc, &scan, &mut definitions);
    doc.xref = table(definitions.clone());
    if !doc.root_is_readable() {
        let root = find_catalog(&doc, &scan, &definitions).ok_or(Error::Missing("Root"))?;
        doc.trailer
            .insert(std::sync::Arc::<[u8]>::from(&b"Root"[..]), Obj::Ref(root));
    }
    Ok(doc)
}

/// Fin de los datos de un flujo cuya `/Length` no vale: antes de `endstream`,
/// de `endobj` o del fin del fichero.
pub(super) fn search_stream_end(data: &[u8], start: usize, limit: usize) -> Option<usize> {
    let window = &data[..data.len().min(start.saturating_add(limit))];
    // Una sola pasada: el presupuesto de quien llama cuenta lo recorrido.
    let mark = |at: &usize| {
        let rest = &window[*at..];
        rest.starts_with(b"endstream") || rest.starts_with(b"endobj")
    };
    let cut = (start..window.len())
        .find(mark)
        .or((window.len() == data.len()).then_some(data.len()))?;
    let body = &data[start..cut];
    let body = body
        .strip_suffix(b"\r\n")
        .or_else(|| body.strip_suffix(b"\n"))
        .or_else(|| body.strip_suffix(b"\r"))
        .unwrap_or(body);
    Some(start + body.len())
}

/// Si tras `end` viene `endstream`.
pub(super) fn ends_stream(data: &[u8], end: usize) -> bool {
    let mut lex = Lexer::new(data, end);
    matches!(lex.next(), Ok(Token::Keyword(word)) if word.as_ref() == b"endstream")
}

#[cfg(test)]
mod tests;
