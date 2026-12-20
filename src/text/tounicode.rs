//! CMap `ToUnicode` (ISO 32000, 9.10.3): de códigos de la fuente a texto,
//! con `bfchar` y `bfrange` en sus dos formas.

use std::collections::HashMap;

/// Entradas como mucho; un CMap mayor es hostil.
const MAX_ENTRIES: usize = 1 << 18;

enum Dest {
    /// Texto del primer código; los siguientes suman uno a la última unidad.
    Base(Box<[u16]>),
    /// Un texto por código.
    List(Vec<Box<[u16]>>),
}

struct Range {
    low: u32,
    high: u32,
    dest: Dest,
}

#[derive(Default)]
pub struct ToUnicode {
    singles: HashMap<u32, Box<[u16]>>,
    ranges: Vec<Range>,
}

enum Tok<'a> {
    Hex(Vec<u8>),
    Open,
    Close,
    Word(&'a [u8]),
}

fn is_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\r' | b'\n' | 0 | 12)
}

fn is_delimiter(b: u8) -> bool {
    is_space(b) || b"()<>[]{}/%".contains(&b)
}

/// Siguiente pieza; `None` al acabar los datos.
fn next_tok<'a>(data: &'a [u8], pos: &mut usize) -> Option<Tok<'a>> {
    loop {
        while data.get(*pos).is_some_and(|&b| is_space(b) || b == b'>') {
            *pos += 1;
        }
        if data.get(*pos) != Some(&b'%') {
            break;
        }
        while data.get(*pos).is_some_and(|&b| b != b'\n' && b != b'\r') {
            *pos += 1;
        }
    }
    let start = *pos;
    let first = *data.get(start)?;
    *pos += 1;
    match first {
        b'<' if data.get(*pos) == Some(&b'<') => {
            *pos += 1;
            Some(Tok::Word(b"<<"))
        }
        b'<' => {
            let mut digits = Vec::new();
            while let Some(&b) = data.get(*pos).filter(|&&b| b != b'>') {
                *pos += 1;
                if let Some(d) = char::from(b).to_digit(16) {
                    digits.push(d as u8);
                }
            }
            let bytes = digits
                .chunks(2)
                .map(|d| d[0] << 4 | d.get(1).copied().unwrap_or(0));
            Some(Tok::Hex(bytes.collect()))
        }
        b'[' => Some(Tok::Open),
        b']' => Some(Tok::Close),
        b'(' => {
            while data.get(*pos).is_some_and(|&b| b != b')') {
                *pos += 1;
            }
            *pos += 1;
            Some(Tok::Word(b"()"))
        }
        b'/' => {
            while data.get(*pos).is_some_and(|&b| !is_delimiter(b)) {
                *pos += 1;
            }
            Some(Tok::Word(b"/"))
        }
        b')' | b'{' | b'}' => Some(Tok::Word(b"?")),
        _ => {
            while data.get(*pos).is_some_and(|&b| !is_delimiter(b)) {
                *pos += 1;
            }
            Some(Tok::Word(&data[start..(*pos).min(data.len())]))
        }
    }
}

fn code_value(bytes: &[u8]) -> u32 {
    bytes
        .iter()
        .take(4)
        .fold(0, |acc, &b| acc << 8 | u32::from(b))
}

/// UTF-16BE; un solo byte vale como una unidad.
fn units(bytes: &[u8]) -> Box<[u16]> {
    if let [only] = bytes {
        return Box::new([u16::from(*only)]);
    }
    bytes
        .chunks(2)
        .map(|p| u16::from_be_bytes([p[0], p.get(1).copied().unwrap_or(0)]))
        .collect()
}

impl ToUnicode {
    pub fn parse(data: &[u8]) -> Self {
        let mut map = Self::default();
        let mut pos = 0;
        let mut section: Option<bool> = None; // `true` para `bfrange`.
        let mut items: Vec<Tok<'_>> = Vec::new();
        while let Some(tok) = next_tok(data, &mut pos) {
            match tok {
                Tok::Word(b"beginbfchar") => (section, items) = (Some(false), Vec::new()),
                Tok::Word(b"beginbfrange") => (section, items) = (Some(true), Vec::new()),
                Tok::Word(b"endbfchar" | b"endbfrange") => {
                    map.add(section.take() == Some(true), std::mem::take(&mut items));
                }
                other if section.is_some() => items.push(other),
                _ => {}
            }
            if map.singles.len() + map.ranges.len() >= MAX_ENTRIES {
                break;
            }
        }
        map.ranges.sort_by_key(|r| r.low);
        map
    }

    fn add(&mut self, ranges: bool, items: Vec<Tok<'_>>) {
        let mut it = items.into_iter();
        while let Some(Tok::Hex(first)) = it.next() {
            if !ranges {
                if let Some(Tok::Hex(dest)) = it.next() {
                    self.singles.insert(code_value(&first), units(&dest));
                }
                continue;
            }
            let (Some(Tok::Hex(last)), Some(third)) = (it.next(), it.next()) else {
                return;
            };
            let dest = match third {
                Tok::Hex(base) => Dest::Base(units(&base)),
                Tok::Open => {
                    let mut list = Vec::new();
                    for tok in it.by_ref() {
                        match tok {
                            Tok::Hex(text) => list.push(units(&text)),
                            Tok::Close => break,
                            _ => {}
                        }
                    }
                    Dest::List(list)
                }
                _ => continue,
            };
            let (low, high) = (code_value(&first), code_value(&last));
            if low <= high {
                self.ranges.push(Range { low, high, dest });
            }
        }
    }

    /// Texto del código, si el CMap lo traduce.
    pub fn get(&self, code: u32) -> Option<String> {
        let found = self.singles.get(&code).map(|u| u.to_vec());
        let found = found.or_else(|| self.in_ranges(code));
        let text = String::from_utf16_lossy(&found?);
        Some(text)
    }

    fn in_ranges(&self, code: u32) -> Option<Vec<u16>> {
        let after = self.ranges.partition_point(|r| r.low <= code);
        // Los rangos mal hechos pueden solaparse: se miran unos pocos.
        let range = self.ranges[..after]
            .iter()
            .rev()
            .take(8)
            .find(|r| code <= r.high)?;
        let offset = code - range.low;
        match &range.dest {
            Dest::Base(base) => {
                let mut text = base.to_vec();
                let last = text.last_mut()?;
                *last = last.wrapping_add(offset as u16);
                Some(text)
            }
            Dest::List(list) => list.get(offset as usize).map(|t| t.to_vec()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::ToUnicode;

    #[test]
    fn parses_bfchar_and_both_bfrange_forms() {
        let cmap = b"/CIDInit /ProcSet findresource begin 12 dict begin begincmap
1 begincodespacerange <0000> <FFFF> endcodespacerange
2 beginbfchar <0003> <0020> <0010> <D835DC00> endbfchar
2 beginbfrange
<0020> <0022> <0061>
<0030> <0031> [<0078> <00660069>]
endbfrange endcmap";
        let map = ToUnicode::parse(cmap);
        assert_eq!(map.get(3).as_deref(), Some(" "));
        assert_eq!(map.get(0x10).as_deref(), Some("\u{1d400}"));
        assert_eq!(map.get(0x20).as_deref(), Some("a"));
        assert_eq!(map.get(0x22).as_deref(), Some("c"));
        assert_eq!(map.get(0x23), None);
        assert_eq!(map.get(0x30).as_deref(), Some("x"));
        assert_eq!(map.get(0x31).as_deref(), Some("fi"));
        assert_eq!(map.get(0x32), None);
    }
}
