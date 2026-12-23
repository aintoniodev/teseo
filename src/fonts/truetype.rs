//! Lector de TrueType embebido: `glyf`, `cmap` (formatos 0, 4, 6 y 12),
//! `hmtx`, `post` y la tabla `CFF ` de OpenType.

use super::bytes::{MAX_GLYPH_POINTS, i16_at, invalid, slice, u8_at, u16_at, u32_at};
use crate::error::Error;
use crate::font;
use crate::scene::PathData;
use std::collections::HashMap;

const MAX_CMAP_ENTRIES: usize = 1 << 18;
const MAX_CMAP_SUBTABLES: u16 = 32;

/// Las tablas de un fichero sfnt.
pub struct Sfnt<'a> {
    data: &'a [u8],
    tables: HashMap<[u8; 4], (usize, usize)>,
}

impl<'a> Sfnt<'a> {
    pub fn parse(data: &'a [u8]) -> Result<Self, Error> {
        // En una colección (`ttcf`) se toma la primera fuente.
        let base = if data.starts_with(b"ttcf") {
            u32_at(data, 12)?
        } else {
            0
        };
        let count = usize::from(u16_at(data, base.saturating_add(4))?);
        let mut tables = HashMap::new();
        for i in 0..count {
            let record = slice(data, base + 12 + 16 * i, 16)?;
            let tag = [record[0], record[1], record[2], record[3]];
            let offset = u32_at(record, 8)?.min(data.len());
            // Un largo que se sale se recorta: es un defecto corriente.
            let length = u32_at(record, 12)?.min(data.len() - offset);
            tables.insert(tag, (offset, length));
        }
        Ok(Self { data, tables })
    }

    pub fn table(&self, tag: &[u8; 4]) -> Option<&'a [u8]> {
        let &(offset, length) = self.tables.get(tag)?;
        self.data.get(offset..offset + length)
    }
}

/// Correspondencia de una subtabla `cmap`.
type Cmap = HashMap<u32, u16>;

#[derive(Default)]
pub struct Cmaps {
    pub unicode: Option<Cmap>,
    pub symbol: Option<Cmap>,
    pub mac: Option<Cmap>,
}

impl Cmaps {
    pub fn parse(table: &[u8]) -> Self {
        let mut maps = Self::default();
        let count = u16_at(table, 2).unwrap_or(0);
        let mut best_unicode = 0;
        for i in 0..usize::from(count.min(MAX_CMAP_SUBTABLES)) {
            let record = 4 + 8 * i;
            let (Ok(platform), Ok(encoding), Ok(offset)) = (
                u16_at(table, record),
                u16_at(table, record + 2),
                u32_at(table, record + 4),
            ) else {
                break;
            };
            let rank = match (platform, encoding) {
                (3, 10) => 3,
                (3, 1) => 2,
                (0, _) => 1,
                _ => 0,
            };
            if rank == 0 && !matches!((platform, encoding), (3, 0) | (1, 0)) {
                continue;
            }
            let Some(map) = table.get(offset..).and_then(|sub| parse_subtable(sub).ok()) else {
                continue;
            };
            match (platform, encoding) {
                (3, 0) => maps.symbol = Some(map),
                (1, 0) => maps.mac = Some(map),
                _ if rank > best_unicode => {
                    best_unicode = rank;
                    maps.unicode = Some(map);
                }
                _ => {}
            }
        }
        maps
    }
}

fn insert(map: &mut Cmap, code: u32, gid: u16) -> Result<(), Error> {
    if map.len() >= MAX_CMAP_ENTRIES {
        return Err(invalid("cmap demasiado grande"));
    }
    if gid != 0 {
        map.insert(code, gid);
    }
    Ok(())
}

fn parse_subtable(sub: &[u8]) -> Result<Cmap, Error> {
    let mut map = Cmap::new();
    match u16_at(sub, 0)? {
        0 => {
            for code in 0..256 {
                insert(&mut map, code, u16::from(u8_at(sub, 6 + code as usize)?))?;
            }
        }
        4 => parse_format4(sub, &mut map)?,
        6 => {
            let first = u32::from(u16_at(sub, 6)?);
            for i in 0..u16_at(sub, 8)? {
                let gid = u16_at(sub, 10 + 2 * usize::from(i))?;
                insert(&mut map, first + u32::from(i), gid)?;
            }
        }
        12 => {
            let mut work = 0usize;
            for i in 0..u32_at(sub, 12)? {
                let group = slice(sub, 16 + 12 * i, 12)?;
                let (start, end) = (u32_at(group, 0)?, u32_at(group, 4)?);
                let first = u32_at(group, 8)?;
                work = work.saturating_add(end.saturating_sub(start) + 1);
                if work > MAX_CMAP_ENTRIES {
                    return Err(invalid("cmap demasiado grande"));
                }
                for code in start..=end {
                    let gid = first.saturating_add(code - start);
                    insert(&mut map, code as u32, u16::try_from(gid).unwrap_or(0))?;
                }
            }
        }
        _ => return Err(invalid("formato de cmap no admitido")),
    }
    Ok(map)
}

fn parse_format4(sub: &[u8], map: &mut Cmap) -> Result<(), Error> {
    let segments = usize::from(u16_at(sub, 6)?) / 2;
    let mut work = 0usize;
    for i in 0..segments {
        let end = u16_at(sub, 14 + 2 * i)?;
        let start = u16_at(sub, 16 + 2 * segments + 2 * i)?;
        let delta = u16_at(sub, 16 + 4 * segments + 2 * i)?;
        let range_at = 16 + 6 * segments + 2 * i;
        let range = usize::from(u16_at(sub, range_at)?);
        work += usize::from(end.saturating_sub(start)) + 1;
        if work > MAX_CMAP_ENTRIES {
            return Err(invalid("cmap demasiado grande"));
        }
        for code in start..=end {
            let gid = if range == 0 {
                code.wrapping_add(delta)
            } else {
                let at = range_at + range + 2 * usize::from(code - start);
                match u16_at(sub, at).unwrap_or(0) {
                    0 => 0,
                    g => g.wrapping_add(delta),
                }
            };
            insert(map, u32::from(code), gid)?;
        }
    }
    Ok(())
}

/// Nombres de glifo propios de la tabla `post` versión 2, más los ASCII.
fn parse_post(table: &[u8], count: usize) -> HashMap<Vec<u8>, u16> {
    let mut names = HashMap::new();
    if u32_at(table, 0).ok() != Some(0x0002_0000) {
        return names;
    }
    let listed = usize::from(u16_at(table, 32).unwrap_or(0));
    let mut custom = Vec::new();
    let mut pos = 34 + 2 * listed;
    while let Ok(len) = u8_at(table, pos) {
        let Ok(name) = slice(table, pos + 1, usize::from(len)) else {
            break;
        };
        custom.push(name);
        pos += 1 + usize::from(len);
    }
    for gid in 0..listed.min(count) {
        let Ok(index) = u16_at(table, 34 + 2 * gid) else {
            break;
        };
        let name = match index {
            // Los índices 3 a 97 del orden Macintosh son el ASCII visible.
            3..=97 => mac_ascii_name(index as u8 + 29),
            258.. => custom.get(usize::from(index) - 258).copied(),
            _ => None,
        };
        if let Some(name) = name {
            names.entry(name.to_vec()).or_insert(gid as u16);
        }
    }
    names
}

fn mac_ascii_name(code: u8) -> Option<&'static [u8]> {
    super::encoding::BaseEncoding::WinAnsi
        .glyph_name(code)
        .map(str::as_bytes)
}

pub struct TrueTypeFont {
    data: Vec<u8>,
    glyf: (usize, usize),
    loca: (usize, usize),
    long_loca: bool,
    units_per_em: f64,
    pub num_glyphs: usize,
    pub cmaps: Cmaps,
    pub post_names: HashMap<Vec<u8>, u16>,
    advances: Vec<u16>,
}

impl TrueTypeFont {
    pub fn parse(data: Vec<u8>) -> Result<Self, Error> {
        let sfnt = Sfnt::parse(&data)?;
        let need = |tag: &[u8; 4]| {
            let missing = || invalid("falta una tabla TrueType");
            sfnt.tables.get(tag).copied().ok_or_else(missing)
        };
        let head = sfnt.table(b"head").ok_or_else(|| invalid("falta head"))?;
        let units_per_em = u16_at(head, 18)?;
        if units_per_em == 0 {
            return Err(invalid("unitsPerEm es cero"));
        }
        let long_loca = i16_at(head, 50)? != 0;
        let maxp = sfnt.table(b"maxp").ok_or_else(|| invalid("falta maxp"))?;
        let num_glyphs = usize::from(u16_at(maxp, 4)?);
        let (glyf, loca) = (need(b"glyf")?, need(b"loca")?);
        let cmaps = sfnt.table(b"cmap").map(Cmaps::parse).unwrap_or_default();
        let post = sfnt.table(b"post");
        let post_names = post.map(|t| parse_post(t, num_glyphs)).unwrap_or_default();
        let advances = read_advances(&sfnt, num_glyphs);
        Ok(Self {
            glyf,
            loca,
            long_loca,
            units_per_em: f64::from(units_per_em),
            num_glyphs,
            cmaps,
            post_names,
            advances,
            data,
        })
    }

    /// Avance en em, para fuentes sin `/Widths`.
    pub fn advance(&self, gid: usize) -> f64 {
        let width = self.advances.get(gid).or(self.advances.last());
        width.map_or(0.0, |&w| f64::from(w) / self.units_per_em)
    }

    fn glyph_data(&self, gid: usize) -> Result<&[u8], Error> {
        if gid >= self.num_glyphs {
            return Err(invalid("glifo fuera de rango"));
        }
        let loca = slice(&self.data, self.loca.0, self.loca.1)?;
        let offset = |i: usize| -> Result<usize, Error> {
            if self.long_loca {
                u32_at(loca, 4 * i)
            } else {
                Ok(usize::from(u16_at(loca, 2 * i)?) * 2)
            }
        };
        let (start, end) = (offset(gid)?, offset(gid + 1)?);
        let glyf = slice(&self.data, self.glyf.0, self.glyf.1)?;
        // Un `loca` desordenado no dice dónde acaba: el glifo trae su forma.
        let end = if end < start {
            glyf.len()
        } else {
            end.min(glyf.len())
        };
        let data = glyf.get(start..end);
        data.ok_or_else(|| invalid("rango de glifo no válido"))
    }

    pub fn outline(&self, gid: usize) -> Result<PathData, Error> {
        let glyphs = |g| self.glyph_data(g);
        let scale = 1.0 / self.units_per_em;
        font::outline_from_glyf(&glyphs, gid, scale, MAX_GLYPH_POINTS)
    }
}

pub(crate) fn read_advances(sfnt: &Sfnt<'_>, num_glyphs: usize) -> Vec<u16> {
    let (Some(hhea), Some(hmtx)) = (sfnt.table(b"hhea"), sfnt.table(b"hmtx")) else {
        return Vec::new();
    };
    let count = usize::from(u16_at(hhea, 34).unwrap_or(0)).min(num_glyphs);
    (0..count).map_while(|i| u16_at(hmtx, 4 * i).ok()).collect()
}
