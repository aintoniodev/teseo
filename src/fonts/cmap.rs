//! CMap de una fuente compuesta (ISO 32000, 9.7.5): de códigos de uno a cuatro
//! bytes a CID.

use super::bytes::invalid;
use super::predefined::Predefined;
use crate::error::Error;
use std::collections::HashMap;

const MAX_RANGES: usize = 1 << 16;

#[derive(Debug, Clone, Copy)]
struct CodeSpace {
    len: usize,
    low: [u8; 4],
    high: [u8; 4],
}

#[derive(Debug, Clone, Copy)]
struct CidRange {
    /// Bytes del código: `<41>` y `<0041>` son códigos distintos.
    len: usize,
    low: u32,
    high: u32,
    cid: u32,
}

#[derive(Debug)]
pub struct CMap {
    spaces: Vec<CodeSpace>,
    /// Rangos de varios códigos, ordenados por longitud y principio.
    ranges: Vec<CidRange>,
    /// Códigos sueltos; mandan sobre un rango que los contenga.
    singles: HashMap<(usize, u32), u32>,
    /// Los códigos sin rango propio valen como CID (`Identity`).
    identity: bool,
    /// CMap predefinido del que parte, si lo hay.
    predefined: Option<Predefined>,
    pub vertical: bool,
}

/// Un operando del CMap.
enum Item {
    Code(Vec<u8>),
    Number(i64),
    Name(Vec<u8>),
}

impl CMap {
    pub fn identity(vertical: bool) -> Self {
        let space = CodeSpace {
            len: 2,
            low: [0; 4],
            high: [0xff; 4],
        };
        Self {
            spaces: vec![space],
            ranges: Vec::new(),
            singles: HashMap::new(),
            identity: true,
            predefined: None,
            vertical,
        }
    }

    pub fn parse(data: &[u8]) -> Result<Self, Error> {
        let mut map = Self {
            spaces: Vec::new(),
            ranges: Vec::new(),
            singles: HashMap::new(),
            identity: false,
            predefined: None,
            vertical: false,
        };
        let mut items: Vec<Item> = Vec::new();
        let mut pos = 0;
        while let Some((word, next)) = next_word(data, pos) {
            pos = next;
            match word {
                [b'<', hex @ ..] if !hex.starts_with(b"<") => {
                    items.push(Item::Code(hex_bytes(hex)));
                }
                [b'/', name @ ..] => items.push(Item::Name(name.to_vec())),
                b"endcodespacerange" => map.add_spaces(&mut items)?,
                b"endcidrange" => map.add_ranges(&mut items, 3)?,
                b"endcidchar" => map.add_ranges(&mut items, 2)?,
                b"usecmap" => map.use_cmap(&mut items)?,
                b"begincodespacerange" | b"begincidrange" | b"begincidchar" => items.clear(),
                b"def" => map.define(&mut items),
                _ => {
                    let number = std::str::from_utf8(word).ok();
                    if let Some(n) = number.and_then(|w| w.parse().ok()) {
                        items.push(Item::Number(n));
                    }
                }
            }
            if items.len() > 4 * MAX_RANGES {
                return Err(invalid("CMap demasiado grande"));
            }
        }
        if map.spaces.is_empty() && map.predefined.is_none() {
            map.spaces = Self::identity(false).spaces;
        }
        // Ordenados para buscar en tiempo logarítmico.
        map.ranges.sort_by_key(|r| (r.len, r.low));
        Ok(map)
    }

    fn define(&mut self, items: &mut Vec<Item>) {
        if let [.., Item::Name(name), Item::Number(value)] = &items[..]
            && name == b"WMode"
        {
            self.vertical = *value == 1;
        }
        items.clear();
    }

    fn use_cmap(&mut self, items: &mut Vec<Item>) -> Result<(), Error> {
        let Some(Item::Name(name)) = items.pop() else {
            return Err(invalid("usecmap sin nombre"));
        };
        let identity = matches!(name.as_slice(), b"Identity-H" | b"Identity-V");
        if identity {
            let base = Self::identity(name.ends_with(b"V"));
            (self.identity, self.vertical) = (true, base.vertical);
            self.spaces.extend(base.spaces);
        } else if let Some((base, vertical)) = Predefined::by_name(&name) {
            (self.predefined, self.vertical) = (Some(base), vertical);
        } else {
            return Err(Error::Unsupported(format!(
                "usecmap /{}",
                String::from_utf8_lossy(&name)
            )));
        }
        items.clear();
        Ok(())
    }

    /// Un CMap predefinido que no es `Identity`.
    pub fn predefined(name: &[u8]) -> Option<Self> {
        let (base, vertical) = Predefined::by_name(name)?;
        let mut map = Self::identity(vertical);
        map.spaces.clear();
        map.identity = false;
        map.predefined = Some(base);
        Some(map)
    }

    pub fn is_predefined(&self) -> bool {
        self.predefined.is_some()
    }

    pub fn has_japan1_cids(&self) -> bool {
        self.predefined.is_some_and(Predefined::is_japanese)
    }

    pub fn predefined_unicode(&self, code: &[u8]) -> Option<u32> {
        self.predefined?.unicode(code)
    }

    fn add_spaces(&mut self, items: &mut Vec<Item>) -> Result<(), Error> {
        for pair in items.as_chunks::<2>().0 {
            let [Item::Code(low), Item::Code(high)] = pair else {
                return Err(invalid("codespacerange mal formado"));
            };
            if low.len() != high.len() || !(1..=4).contains(&low.len()) {
                return Err(invalid("codespacerange mal formado"));
            }
            let mut space = CodeSpace {
                len: low.len(),
                low: [0; 4],
                high: [0; 4],
            };
            space.low[..low.len()].copy_from_slice(low);
            space.high[..high.len()].copy_from_slice(high);
            if self.spaces.len() >= 256 {
                return Err(invalid("demasiados codespacerange"));
            }
            self.spaces.push(space);
        }
        items.clear();
        Ok(())
    }

    /// Grupos de `code code cid` (rango) o `code cid` (suelto).
    fn add_ranges(&mut self, items: &mut Vec<Item>, width: usize) -> Result<(), Error> {
        for group in items.chunks_exact(width) {
            let (low, high, cid) = match group {
                [Item::Code(l), Item::Code(h), Item::Number(c)] => (l, h, *c),
                [Item::Code(l), Item::Number(c)] => (l, l, *c),
                _ => return Err(invalid("rango de CMap mal formado")),
            };
            if self.ranges.len() + self.singles.len() >= MAX_RANGES {
                return Err(invalid("CMap demasiado grande"));
            }
            let cid = u32::try_from(cid).map_err(|_| invalid("CID negativo"))?;
            let (len, low, high) = (low.len(), code_value(low), code_value(high));
            if low == high {
                self.singles.insert((len, low), cid);
            } else {
                self.ranges.push(CidRange {
                    len,
                    low,
                    high,
                    cid,
                });
            }
        }
        items.clear();
        Ok(())
    }

    /// Lee el siguiente código de la cadena: su valor, su longitud y su CID.
    pub fn next(&self, bytes: &[u8]) -> (u32, usize, u32) {
        let fits = |s: &&CodeSpace| {
            bytes
                .get(..s.len)
                .is_some_and(|code| (0..s.len).all(|i| (s.low[i]..=s.high[i]).contains(&code[i])))
        };
        let own = self.spaces.iter().find(fits).map(|s| s.len);
        // Un código fuera de todo espacio consume lo que el más corto, o lo que
        // diga el CMap predefinido.
        let shortest = self.spaces.iter().map(|s| s.len).min().unwrap_or(1);
        let len = own.unwrap_or_else(|| self.predefined.map_or(shortest, |p| p.len(bytes)));
        let len = len.min(bytes.len());
        let code = code_value(&bytes[..len]);
        let listed = self.singles.get(&(len, code)).copied();
        let cid = listed.or_else(|| self.in_range(len, code));
        let cid = cid.unwrap_or_else(|| match self.predefined {
            // `u32::MAX`: CID sin calcular, que toma la anchura por defecto.
            Some(map) => map.cid(&bytes[..len]).unwrap_or(u32::MAX),
            None if self.identity => code,
            None => 0,
        });
        (code, len, cid)
    }

    fn in_range(&self, len: usize, code: u32) -> Option<u32> {
        let after = self
            .ranges
            .partition_point(|r| (r.len, r.low) <= (len, code));
        let range = self.ranges[..after].last()?;
        (range.len == len && code <= range.high).then(|| range.cid.saturating_add(code - range.low))
    }
}

fn code_value(bytes: &[u8]) -> u32 {
    bytes
        .iter()
        .take(4)
        .fold(0, |acc, &b| acc << 8 | u32::from(b))
}

fn hex_bytes(hex: &[u8]) -> Vec<u8> {
    let digits: Vec<u32> = hex
        .iter()
        .filter_map(|&b| char::from(b).to_digit(16))
        .take(8)
        .collect();
    digits
        .chunks(2)
        .map(|d| (d[0] * 16 + d.get(1).copied().unwrap_or(0)) as u8)
        .collect()
}

/// Siguiente palabra PostScript desde `pos`. Las cadenas hexadecimales salen con
/// su `<` y sin `>`.
fn next_word(data: &[u8], mut pos: usize) -> Option<(&[u8], usize)> {
    let space = |b: u8| matches!(b, b' ' | b'\t' | b'\r' | b'\n' | 0 | 12);
    loop {
        while data.get(pos).is_some_and(|&b| space(b) || b == b'>') {
            pos += 1;
        }
        if data.get(pos) != Some(&b'%') {
            break;
        }
        while data.get(pos).is_some_and(|&b| b != b'\n' && b != b'\r') {
            pos += 1;
        }
    }
    let start = pos;
    let first = *data.get(start)?;
    pos += 1;
    let delimiter = |b: u8| space(b) || b"()<>[]{}/%".contains(&b);
    match first {
        b'<' if data.get(pos) == Some(&b'<') => pos += 1,
        b'<' => {
            while data.get(pos).is_some_and(|&b| b != b'>') {
                pos += 1;
            }
        }
        b'(' => {
            while data.get(pos).is_some_and(|&b| b != b')') {
                pos += 1;
            }
            pos += 1;
        }
        b'[' | b']' | b'{' | b'}' | b')' => {}
        _ => {
            while data.get(pos).is_some_and(|&b| !delimiter(b)) {
                pos += 1;
            }
        }
    }
    Some((data.get(start..pos.min(data.len()))?, pos))
}
