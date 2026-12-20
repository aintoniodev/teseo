//! Búsqueda en el texto de una página.

use super::unicode::fold;
use super::{Match, PageText};
use crate::geom::Rect;

/// Texto de la página normalizado y, por cada carácter, de dónde viene.
fn haystack(text: &PageText) -> (Vec<char>, Vec<usize>) {
    let chars = &text.chars;
    let (mut out, mut from) = (Vec::new(), Vec::new());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i].ch;
        if c.is_whitespace() {
            if out.last().is_some_and(|&p| p != ' ') {
                out.push(' ');
                from.push(i);
            }
            i += 1;
            continue;
        }
        // Guion de fin de línea: la palabra partida se une.
        let is_hyphen = c == '-' || c == '\u{ad}';
        let breaks = chars
            .get(i + 1)
            .is_some_and(|n| n.synthetic && n.ch == '\n');
        let joins = chars.get(i + 2).is_some_and(|n| n.ch.is_alphabetic());
        if is_hyphen && breaks && joins && out.last().is_some_and(|p| p.is_alphabetic()) {
            i += 2;
            continue;
        }
        let before = out.len();
        fold(c, &mut out);
        from.extend(std::iter::repeat_n(i, out.len() - before));
        i += 1;
    }
    (out, from)
}

fn needle(query: &str) -> Vec<char> {
    let mut out = Vec::new();
    for c in query.chars() {
        if c.is_whitespace() {
            if out.last().is_some_and(|&p| p != ' ') {
                out.push(' ');
            }
        } else if c != '\u{ad}' {
            fold(c, &mut out);
        }
    }
    while out.last() == Some(&' ') {
        out.pop();
    }
    out
}

/// Una caja por línea con las cajas de `chars[start..end]`.
fn line_rects(text: &PageText, start: usize, end: usize) -> Vec<Rect> {
    let mut rects: Vec<Rect> = Vec::new();
    let mut open = false;
    for c in &text.chars[start..end] {
        if c.synthetic && c.ch == '\n' {
            open = false;
            continue;
        }
        match rects.last_mut() {
            Some(last) if open => *last = last.union(&c.rect),
            _ => rects.push(c.rect),
        }
        open = true;
    }
    rects
}

/// Busca `query` sin distinguir mayúsculas ni acentos (`unicode::fold`). Los
/// espacios y saltos de línea valen como un solo espacio, y un guion al final
/// de línea entre dos letras se salta, así que «inter-» y «nacional» en dos
/// líneas casan con «internacional». Las coincidencias no se solapan.
pub fn search(text: &PageText, query: &str) -> Vec<Match> {
    let needle = needle(query);
    if needle.is_empty() {
        return Vec::new();
    }
    let (hay, from) = haystack(text);
    let mut matches = Vec::new();
    let mut i = 0;
    while i + needle.len() <= hay.len() {
        if hay[i..i + needle.len()] != needle[..] {
            i += 1;
            continue;
        }
        let start = from[i];
        let end = from[i + needle.len() - 1] + 1;
        matches.push(Match {
            start,
            end,
            rects: line_rects(text, start, end),
        });
        i += needle.len();
    }
    matches
}
