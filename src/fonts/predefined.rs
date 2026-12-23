//! CMap predefinidos (ISO 32000, 9.7.5.2) de chino, japonés y coreano. No van
//! los ficheros de Adobe: la longitud de cada código sale de la forma de la
//! codificación, el carácter de las tablas de `assets/cmaps` y el CID solo donde
//! se calcula (letras de un byte y JIS X 0208 en Adobe-Japan1).
//!
//! Falta: las anchuras de `/W` fuera de ASCII en los CMap `Uni*`, GBK, Big5 y
//! UHC (su CID no se calcula y toman `DW`) y las formas verticales de los CMap
//! `-V`, que escriben en vertical con los glifos horizontales.

use std::sync::OnceLock;

/// Tablas comprimidas: un `u16` por byte guía (desde `0x81`) y byte de cola
/// (`0x40` a `0xFE`).
struct Table {
    packed: &'static [u8],
    cells: OnceLock<Vec<u8>>,
}

const TRAILS: usize = 0xff - 0x40;

macro_rules! table {
    ($file:literal) => {
        Table {
            packed: include_bytes!(concat!("../../assets/cmaps/", $file)),
            cells: OnceLock::new(),
        }
    };
}

static SJIS: Table = table!("sjis.bin");
static GBK: Table = table!("gbk.bin");
static BIG5: Table = table!("big5.bin");
static UHC: Table = table!("uhc.bin");

impl Table {
    fn get(&self, lead: u8, trail: u8) -> Option<u32> {
        let cells = self
            .cells
            .get_or_init(|| crate::flate::inflate(self.packed, Some(1 << 16)).unwrap_or_default());
        let row = usize::from(lead.checked_sub(0x81)?);
        let column = usize::from(trail.checked_sub(0x40)?);
        if column >= TRAILS {
            return None;
        }
        let at = 2 * (row * TRAILS + column);
        let pair = cells.get(at..at + 2)?;
        let code = u16::from_be_bytes([pair[0], pair[1]]);
        (code != 0).then_some(u32::from(code))
    }
}

/// Carácter de una casilla de JIS X 0208 (fila y columna de 1 a 94).
fn jis(ku: u8, ten: u8) -> Option<u32> {
    if !(1..=94).contains(&ku) || !(1..=94).contains(&ten) {
        return None;
    }
    let lead = (ku - 1) / 2 + 0x81;
    let lead = if lead > 0x9f { lead + 0x40 } else { lead };
    let trail = if ku % 2 == 1 {
        ten + 0x3f + u8::from(ten >= 0x40)
    } else {
        ten + 0x9e
    };
    SJIS.get(lead, trail)
}

/// Casilla JIS de un código Shift-JIS de dos bytes.
fn sjis_kuten(lead: u8, trail: u8) -> Option<(u8, u8)> {
    let row = match lead {
        0x81..=0x9f => lead - 0x81,
        0xe0..=0xef => lead - 0xc1,
        _ => return None,
    };
    match trail {
        0x9f..=0xfc => Some((2 * row + 2, trail - 0x9e)),
        0x40..=0x7e => Some((2 * row + 1, trail - 0x3f)),
        0x80..=0x9e => Some((2 * row + 1, trail - 0x40)),
        _ => None,
    }
}

/// Primer CID de los signos y de los kanji de JIS X 0208 en Adobe-Japan1.
const JAPAN1_SIGNS: u32 = 633;
const JAPAN1_KANJI: u32 = 1125;

/// CID de cada casilla de JIS X 0208: las definidas van seguidas, los signos
/// (filas 1 a 7) y los kanji (16 a 84) cada uno desde su principio.
fn japan1_cids() -> &'static [(u32, u8, u8)] {
    static CIDS: OnceLock<Vec<(u32, u8, u8)>> = OnceLock::new();
    CIDS.get_or_init(|| {
        let block = |rows: std::ops::RangeInclusive<u8>, first: u32| {
            let cells = rows.flat_map(|ku| (1..=94).map(move |ten| (ku, ten)));
            let defined = cells.filter(|&(ku, ten)| jis(ku, ten).is_some());
            (first..)
                .zip(defined)
                .map(|(cid, (ku, ten))| (cid, ku, ten))
        };
        // Las dos casillas que añadió 1990 van aparte, al final.
        let added = [(8284, 84, 5), (8285, 84, 6)];
        block(1..=7, JAPAN1_SIGNS)
            .chain(block(16..=84, JAPAN1_KANJI).filter(|&(_, ku, ten)| ku != 84 || ten < 5))
            .chain(added)
            .collect()
    })
}

fn japan1_cid(ku: u8, ten: u8) -> Option<u32> {
    let cids = japan1_cids();
    let at = cids.binary_search_by_key(&(ku, ten), |c| (c.1, c.2)).ok()?;
    Some(cids[at].0)
}

/// Carácter de un CID de Adobe-Japan1: ASCII, kana estrecho y JIS X 0208.
pub fn japan1_unicode(cid: u32) -> Option<u32> {
    match cid {
        // El juego latino es el de JIS: `¥` donde ASCII tiene `\`.
        61 | 291 => Some(0xa5),
        97 => Some(0x5c),
        1..=95 => Some(0x1f + cid),
        231..=324 => Some(0x20 + cid - 231),
        327..=389 => Some(0xff61 + cid - 327),
        631 => Some(0x7e),
        _ => {
            let cids = japan1_cids();
            let at = cids.binary_search_by_key(&cid, |c| c.0).ok()?;
            jis(cids[at].1, cids[at].2)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Charset {
    Utf8,
    Utf16,
    Utf32,
    /// JIS X 0208 en dos bytes de 7 bits (`H` y `V`).
    Jis,
    EucJp,
    ShiftJis,
    Gbk,
    /// GBK con los códigos de cuatro bytes de GB 18030.
    Gbk2k,
    Big5,
    Uhc,
}

#[derive(Debug, Clone, Copy)]
pub struct Predefined {
    charset: Charset,
    /// CID del espacio de un byte.
    ascii: u32,
    /// `UniJIS`: sus `\` y `¥` no siguen el orden de ASCII.
    jis_latin: bool,
}

impl Predefined {
    /// El CMap de ese nombre y si escribe en vertical.
    pub fn by_name(name: &[u8]) -> Option<(Self, bool)> {
        let name = std::str::from_utf8(name).ok()?;
        let (stem, vertical) = match name {
            "H" => ("", false),
            "V" => ("", true),
            _ => match name.rsplit_once('-')? {
                (stem, "H") => (stem, false),
                (stem, "V") => (stem, true),
                _ => return None,
            },
        };
        let charset = Self::charset(stem)?;
        let ascii = match stem {
            "90ms-RKSJ" | "EUC" | "Ext-RKSJ" | "Add-RKSJ" => 231,
            "GBK-EUC" | "GB-EUC" => 814,
            _ => 1,
        };
        let jis_latin = stem.starts_with("UniJIS");
        let map = Self {
            charset,
            ascii,
            jis_latin,
        };
        Some((map, vertical))
    }

    fn charset(stem: &str) -> Option<Charset> {
        if let Some(uni) = stem.strip_prefix("Uni") {
            let known = ["JIS", "GB", "CNS", "KS"];
            if !known.iter().any(|k| uni.starts_with(k)) {
                return None;
            }
            return Some(match () {
                () if uni.contains("UTF8") => Charset::Utf8,
                () if uni.contains("UTF32") => Charset::Utf32,
                () => Charset::Utf16,
            });
        }
        Some(match stem {
            "" | "Ext" | "Add" | "NWP" => Charset::Jis,
            "EUC" => Charset::EucJp,
            "90ms-RKSJ" | "90msp-RKSJ" | "90pv-RKSJ" | "83pv-RKSJ" | "Add-RKSJ" | "Ext-RKSJ" => {
                Charset::ShiftJis
            }
            "GB-EUC" | "GBpc-EUC" | "GBK-EUC" | "GBKp-EUC" => Charset::Gbk,
            "GBK2K" => Charset::Gbk2k,
            "B5pc" | "ETen-B5" | "ETenms-B5" | "HKscs-B5" => Charset::Big5,
            "KSC-EUC" | "KSCms-UHC" | "KSCms-UHC-HW" | "KSCpc-EUC" => Charset::Uhc,
            _ => return None,
        })
    }

    /// Si sus códigos tienen CID de Adobe-Japan1 calculable.
    pub fn is_japanese(self) -> bool {
        matches!(
            self.charset,
            Charset::Jis | Charset::EucJp | Charset::ShiftJis
        )
    }

    /// Bytes del código con que empieza `bytes`.
    pub fn len(&self, bytes: &[u8]) -> usize {
        let first = bytes.first().copied().unwrap_or(0);
        let digit = bytes.get(1).is_some_and(u8::is_ascii_digit);
        match (self.charset, first) {
            (Charset::Gbk2k, 0x81..=0xfe) if digit => 4,
            (Charset::Utf16, 0xd8..=0xdb) | (Charset::Utf32, _) => 4,
            (Charset::Utf16 | Charset::Jis, _) => 2,
            (Charset::Utf8, 0xf0..) => 4,
            (Charset::Utf8, 0xe0..) | (Charset::EucJp, 0x8f) => 3,
            (Charset::Utf8, 0xc0..) => 2,
            (Charset::EucJp, 0x8e | 0xa1..=0xfe) => 2,
            (Charset::ShiftJis, 0x81..=0x9f | 0xe0..=0xfc) => 2,
            (Charset::Gbk | Charset::Gbk2k | Charset::Big5 | Charset::Uhc, 0x81..=0xfe) => 2,
            _ => 1,
        }
    }

    pub fn unicode(&self, code: &[u8]) -> Option<u32> {
        match (self.charset, code) {
            (Charset::Utf8, _) => {
                let text = std::str::from_utf8(code).ok()?;
                text.chars().next().map(u32::from)
            }
            (Charset::Utf16, &[a, b]) => Some(u32::from(u16::from_be_bytes([a, b]))),
            (Charset::Utf16, &[a, b, c, d]) => {
                let units = [u16::from_be_bytes([a, b]), u16::from_be_bytes([c, d])];
                char::decode_utf16(units).next()?.ok().map(u32::from)
            }
            (Charset::Utf32, &[a, b, c, d]) => Some(u32::from_be_bytes([a, b, c, d])),
            (Charset::Jis, &[a, b]) => jis(a.checked_sub(0x20)?, b.checked_sub(0x20)?),
            (Charset::EucJp, &[0x8e, b @ 0xa1..=0xdf]) => Some(0xff61 + u32::from(b - 0xa1)),
            (Charset::EucJp, &[a, b]) => jis(a.checked_sub(0xa0)?, b.checked_sub(0xa0)?),
            (Charset::ShiftJis, &[b @ 0xa1..=0xdf]) => Some(0xff61 + u32::from(b - 0xa1)),
            (Charset::ShiftJis, &[a, b]) => SJIS.get(a, b),
            (Charset::Gbk | Charset::Gbk2k, &[a, b]) => GBK.get(a, b),
            (Charset::Big5, &[a, b]) => BIG5.get(a, b),
            (Charset::Uhc, &[a, b]) => UHC.get(a, b),
            (_, &[b @ 0x20..=0x7e]) => Some(u32::from(b)),
            _ => None,
        }
    }

    /// CID del código, donde se puede calcular.
    pub fn cid(&self, code: &[u8]) -> Option<u32> {
        let wide = matches!(self.charset, Charset::Utf16 | Charset::Utf32);
        match (self.charset, code) {
            (Charset::ShiftJis, &[b @ 0xa1..=0xdf])
            | (Charset::EucJp, &[0x8e, b @ 0xa1..=0xdf]) => Some(327 + u32::from(b - 0xa1)),
            (Charset::ShiftJis, &[0x7e]) if self.ascii == 231 => Some(631),
            (Charset::Jis, &[a, b]) => japan1_cid(a.checked_sub(0x20)?, b.checked_sub(0x20)?),
            (Charset::EucJp, &[a, b]) => japan1_cid(a.checked_sub(0xa0)?, b.checked_sub(0xa0)?),
            (Charset::ShiftJis, &[a, b]) => {
                let (ku, ten) = sjis_kuten(a, b)?;
                japan1_cid(ku, ten)
            }
            (_, &[b @ 0x20..=0x7e]) => Some(self.ascii + u32::from(b - 0x20)),
            (_, &[0, 0x5c] | &[0, 0, 0, 0x5c]) if wide && self.jis_latin => Some(97),
            (_, &[0, 0xa5] | &[0, 0, 0, 0xa5]) if wide && self.jis_latin => Some(61),
            (_, &[0, b @ 0x20..=0x7e] | &[0, 0, 0, b @ 0x20..=0x7e]) if wide => {
                Some(1 + u32::from(b - 0x20))
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn char_of(name: &[u8], code: &[u8]) -> Option<char> {
        let (map, _) = Predefined::by_name(name)?;
        assert_eq!(map.len(code), code.len(), "{name:?}");
        map.unicode(code).and_then(char::from_u32)
    }

    #[test]
    fn each_encoding_reads_its_own_codes() {
        // `あ` en cada codificación japonesa.
        assert_eq!(char_of(b"90ms-RKSJ-H", &[0x82, 0xa0]), Some('あ'));
        assert_eq!(char_of(b"EUC-H", &[0xa4, 0xa2]), Some('あ'));
        assert_eq!(char_of(b"H", &[0x24, 0x22]), Some('あ'));
        assert_eq!(char_of(b"UniJIS-UCS2-H", &[0x30, 0x42]), Some('あ'));
        assert_eq!(
            char_of(b"UniJIS-UTF16-V", &[0xd8, 0x40, 0xdc, 0x0b]),
            Some('𠀋')
        );
        assert_eq!(char_of(b"GBK-EUC-H", &[0xce, 0xd2]), Some('我'));
        assert_eq!(char_of(b"ETen-B5-H", &[0xa7, 0xda]), Some('我'));
        assert_eq!(char_of(b"KSCms-UHC-H", &[0xc7, 0xd1]), Some('한'));
        assert!(Predefined::by_name(b"Identity-H").is_none());
        assert!(Predefined::by_name(b"V").is_some_and(|(_, vertical)| vertical));
    }

    #[test]
    fn japan1_cids_follow_the_jis_order() {
        let (map, _) = Predefined::by_name(b"90ms-RKSJ-H").unwrap();
        assert_eq!(map.cid(&[0x81, 0x40]), Some(633));
        assert_eq!(map.cid(&[0x82, 0xa0]), Some(843));
        assert_eq!(map.cid(&[0x88, 0x9f]), Some(1125));
        assert_eq!(map.cid(b"A"), Some(264));
        for cid in [34, 264, 843, 1125, 4000, 7000] {
            let c = japan1_unicode(cid).unwrap();
            assert!(c > 0x20, "{cid}");
        }
        assert_eq!(japan1_unicode(843), Some(0x3042));
        assert_eq!(japan1_unicode(61), Some(0xa5));
        assert_eq!(japan1_unicode(97), Some(0x5c));
        // `凜` y `熙`, filas 84-05 y 84-06.
        assert_eq!(map.cid(&[0xea, 0xa3]), Some(8284));
        assert_eq!(map.cid(&[0xea, 0xa4]), Some(8285));
        assert_eq!(map.cid(&[0xea, 0xa2]), Some(7477));
        let (unicode, _) = Predefined::by_name(b"UniJIS-UCS2-H").unwrap();
        assert_eq!(unicode.cid(&[0, 0x5c]), Some(97));
        assert_eq!(unicode.cid(&[0, 0xa5]), Some(61));
        assert_eq!(unicode.cid(&[0, 0x5d]), Some(62));
        let (gbk, _) = Predefined::by_name(b"GBK2K-H").unwrap();
        assert_eq!(gbk.len(&[0x81, 0x30, 0x81, 0x30]), 4);
        assert_eq!(gbk.len(&[0x81, 0x40]), 2);
    }
}
