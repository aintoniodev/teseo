//! Codificaciones simples (ISO 32000, anexo D), cadenas estándar de CFF
//! (Adobe TN 5176, apéndice A) y la parte de la Adobe Glyph List que cubre
//! esos nombres.

// Adobe Glyph List (extracto): los nombres de glifo y sus códigos Unicode de
// esta tabla proceden de la Adobe Glyph List, https://github.com/adobe-type-tools/agl-aglfn
//
// Copyright 2002-2019 Adobe (http://www.adobe.com/).
//
// Redistribution and use in source and binary forms, with or without
// modification, are permitted provided that the following conditions are met:
//
// Redistributions of source code must retain the above copyright notice, this
// list of conditions and the following disclaimer.
//
// Redistributions in binary form must reproduce the above copyright notice,
// this list of conditions and the following disclaimer in the documentation
// and/or other materials provided with the distribution.
//
// Neither the name of Adobe nor the names of its contributors may be used to
// endorse or promote products derived from this software without specific
// prior written permission.
//
// THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS"
// AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE
// IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE
// ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT HOLDER OR CONTRIBUTORS BE
// LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR
// CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF
// SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS
// INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN
// CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE)
// ARISING IN ANY WAY OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE
// POSSIBILITY OF SUCH DAMAGE.

/// Nombres de los SID estándar 1 a 228, en orden.
const STANDARD_STRINGS: &str = "space exclam quotedbl numbersign dollar percent ampersand \
quoteright parenleft parenright asterisk plus comma hyphen period slash zero one two three four \
five six seven eight nine colon semicolon less equal greater question at A B C D E F G H I J K L \
M N O P Q R S T U V W X Y Z bracketleft backslash bracketright asciicircum underscore quoteleft \
a b c d e f g h i j k l m n o p q r s t u v w x y z braceleft bar braceright asciitilde \
exclamdown cent sterling fraction yen florin section currency quotesingle quotedblleft \
guillemotleft guilsinglleft guilsinglright fi fl endash dagger daggerdbl periodcentered \
paragraph bullet quotesinglbase quotedblbase quotedblright guillemotright ellipsis perthousand \
questiondown grave acute circumflex tilde macron breve dotaccent dieresis ring cedilla \
hungarumlaut ogonek caron emdash AE ordfeminine Lslash Oslash OE ordmasculine ae dotlessi lslash \
oslash oe germandbls onesuperior logicalnot mu trademark Eth onehalf plusminus Thorn onequarter \
divide brokenbar degree thorn threequarters twosuperior registered minus eth multiply \
threesuperior copyright Aacute Acircumflex Adieresis Agrave Aring Atilde Ccedilla Eacute \
Ecircumflex Edieresis Egrave Iacute Icircumflex Idieresis Igrave Ntilde Oacute Ocircumflex \
Odieresis Ograve Otilde Scaron Uacute Ucircumflex Udieresis Ugrave Yacute Ydieresis Zcaron \
aacute acircumflex adieresis agrave aring atilde ccedilla eacute ecircumflex edieresis egrave \
iacute icircumflex idieresis igrave ntilde oacute ocircumflex odieresis ograve otilde scaron \
uacute ucircumflex udieresis ugrave yacute ydieresis zcaron";

/// Unicode de cada SID de `STANDARD_STRINGS`.
#[rustfmt::skip]
const STANDARD_UNICODE: [u16; 228] = [
    0x20, 0x21, 0x22, 0x23, 0x24, 0x25, 0x26, 0x2019, 0x28, 0x29, 0x2a, 0x2b, 0x2c, 0x2d, 0x2e, 0x2f,
    0x30, 0x31, 0x32, 0x33, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a, 0x3b, 0x3c, 0x3d, 0x3e, 0x3f,
    0x40, 0x41, 0x42, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4a, 0x4b, 0x4c, 0x4d, 0x4e, 0x4f,
    0x50, 0x51, 0x52, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x5b, 0x5c, 0x5d, 0x5e, 0x5f,
    0x2018, 0x61, 0x62, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6a, 0x6b, 0x6c, 0x6d, 0x6e, 0x6f,
    0x70, 0x71, 0x72, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x7b, 0x7c, 0x7d, 0x7e,
    0xa1, 0xa2, 0xa3, 0x2044, 0xa5, 0x192, 0xa7, 0xa4, 0x27, 0x201c, 0xab, 0x2039, 0x203a, 0xfb01,
    0xfb02, 0x2013, 0x2020, 0x2021, 0xb7, 0xb6, 0x2022, 0x201a, 0x201e, 0x201d, 0xbb, 0x2026, 0x2030,
    0xbf, 0x60, 0xb4, 0x2c6, 0x2dc, 0xaf, 0x2d8, 0x2d9, 0xa8, 0x2da, 0xb8, 0x2dd, 0x2db, 0x2c7,
    0x2014, 0xc6, 0xaa, 0x141, 0xd8, 0x152, 0xba, 0xe6, 0x131, 0x142, 0xf8, 0x153, 0xdf,
    0xb9, 0xac, 0xb5, 0x2122, 0xd0, 0xbd, 0xb1, 0xde, 0xbc, 0xf7, 0xa6, 0xb0, 0xfe, 0xbe, 0xb2,
    0xae, 0x2212, 0xf0, 0xd7, 0xb3, 0xa9, 0xc1, 0xc2, 0xc4, 0xc0, 0xc5, 0xc3, 0xc7, 0xc9, 0xca,
    0xcb, 0xc8, 0xcd, 0xce, 0xcf, 0xcc, 0xd1, 0xd3, 0xd4, 0xd6, 0xd2, 0xd5, 0x160, 0xda, 0xdb,
    0xdc, 0xd9, 0xdd, 0x178, 0x17d, 0xe1, 0xe2, 0xe4, 0xe0, 0xe5, 0xe3, 0xe7, 0xe9, 0xea, 0xeb,
    0xe8, 0xed, 0xee, 0xef, 0xec, 0xf1, 0xf3, 0xf4, 0xf6, 0xf2, 0xf5, 0x161, 0xfa, 0xfb, 0xfc,
    0xf9, 0xfd, 0xff, 0x17e,
];

/// Códigos altos de StandardEncoding, en el orden de los SID 96 a 149.
#[rustfmt::skip]
const STANDARD_HIGH: [u8; 54] = [
    0xa1, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xab, 0xac, 0xad, 0xae, 0xaf, 0xb1,
    0xb2, 0xb3, 0xb4, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xbb, 0xbc, 0xbd, 0xbf, 0xc1, 0xc2, 0xc3, 0xc4,
    0xc5, 0xc6, 0xc7, 0xc8, 0xca, 0xcb, 0xcd, 0xce, 0xcf, 0xd0, 0xe1, 0xe3, 0xe8, 0xe9, 0xea, 0xeb,
    0xf1, 0xf5, 0xf8, 0xf9, 0xfa, 0xfb,
];

/// MacRomanEncoding de 0x80 a 0xFF, en Unicode.
#[rustfmt::skip]
const MAC_ROMAN_HIGH: [u16; 128] = [
    0xc4, 0xc5, 0xc7, 0xc9, 0xd1, 0xd6, 0xdc, 0xe1, 0xe0, 0xe2, 0xe4, 0xe3, 0xe5, 0xe7, 0xe9, 0xe8,
    0xea, 0xeb, 0xed, 0xec, 0xee, 0xef, 0xf1, 0xf3, 0xf2, 0xf4, 0xf6, 0xf5, 0xfa, 0xf9, 0xfb, 0xfc,
    0x2020, 0xb0, 0xa2, 0xa3, 0xa7, 0x2022, 0xb6, 0xdf, 0xae, 0xa9, 0x2122, 0xb4, 0xa8, 0x2260, 0xc6, 0xd8,
    0x221e, 0xb1, 0x2264, 0x2265, 0xa5, 0xb5, 0x2202, 0x2211, 0x220f, 0x3c0, 0x222b, 0xaa, 0xba, 0x3a9, 0xe6, 0xf8,
    0xbf, 0xa1, 0xac, 0x221a, 0x192, 0x2248, 0x2206, 0xab, 0xbb, 0x2026, 0x20, 0xc0, 0xc3, 0xd5, 0x152, 0x153,
    0x2013, 0x2014, 0x201c, 0x201d, 0x2018, 0x2019, 0xf7, 0x25ca, 0xff, 0x178, 0x2044, 0xa4, 0x2039, 0x203a, 0xfb01, 0xfb02,
    0x2021, 0xb7, 0x201a, 0x201e, 0x2030, 0xc2, 0xca, 0xc1, 0xcb, 0xc8, 0xcd, 0xce, 0xcf, 0xcc, 0xd3, 0xd4,
    0xf8ff, 0xd2, 0xda, 0xdb, 0xd9, 0x131, 0x2c6, 0x2dc, 0xaf, 0x2d8, 0x2d9, 0x2da, 0xb8, 0x2dd, 0x2db, 0x2c7,
];

fn standard_strings() -> &'static [&'static str] {
    static NAMES: std::sync::OnceLock<Vec<&'static str>> = std::sync::OnceLock::new();
    NAMES.get_or_init(|| STANDARD_STRINGS.split(' ').collect())
}

/// Nombre de un SID estándar. Los SID del repertorio experto no tienen.
pub fn standard_string(sid: usize) -> Option<&'static str> {
    match sid {
        0 => Some(".notdef"),
        _ => standard_strings().get(sid - 1).copied(),
    }
}

/// Unicode de un nombre de glifo: nombres estándar, `Euro`, `uniXXXX` y `uXXXXX`.
pub fn name_to_unicode(name: &str) -> Option<u32> {
    if let Some(i) = standard_strings().iter().position(|n| *n == name) {
        return Some(u32::from(STANDARD_UNICODE[i]));
    }
    match name {
        "Euro" => return Some(0x20ac),
        "nbspace" => return Some(0xa0),
        _ => {}
    }
    let hex = name.strip_prefix("uni").filter(|h| h.len() == 4);
    let hex = hex.or_else(|| {
        name.strip_prefix('u')
            .filter(|h| (4..=6).contains(&h.len()))
    })?;
    u32::from_str_radix(hex, 16).ok()
}

fn unicode_to_name(code: u32) -> Option<&'static str> {
    if code == 0x20ac {
        return Some("Euro");
    }
    let i = STANDARD_UNICODE
        .iter()
        .position(|&u| u32::from(u) == code)?;
    standard_strings().get(i).copied()
}

/// Nombre del glifo de un código en StandardEncoding.
pub fn standard_encoding(code: u8) -> Option<&'static str> {
    match code {
        32..=126 => standard_string(usize::from(code) - 31),
        _ => {
            let i = STANDARD_HIGH.iter().position(|&c| c == code)?;
            standard_string(96 + i)
        }
    }
}

/// Unicode de un código en WinAnsiEncoding.
fn win_ansi_unicode(code: u8) -> Option<u32> {
    const HIGH: [u16; 32] = [
        0x20ac, 0, 0x201a, 0x192, 0x201e, 0x2026, 0x2020, 0x2021, 0x2c6, 0x2030, 0x160, 0x2039,
        0x152, 0, 0x17d, 0, 0, 0x2018, 0x2019, 0x201c, 0x201d, 0x2022, 0x2013, 0x2014, 0x2dc,
        0x2122, 0x161, 0x203a, 0x153, 0, 0x17e, 0x178,
    ];
    Some(match code {
        0..=31 => return None,
        0x7f => 0x2022,
        0x80..=0x9f => match HIGH[usize::from(code - 0x80)] {
            0 => 0x2022,
            u => u32::from(u),
        },
        0xa0 => 0x20,
        0xad => 0x2d,
        _ => u32::from(code),
    })
}

/// Unicode de un código en MacRomanEncoding.
fn mac_roman_unicode(code: u8) -> Option<u32> {
    match code {
        0..=31 | 127 => None,
        32..=126 => Some(u32::from(code)),
        _ => Some(u32::from(MAC_ROMAN_HIGH[usize::from(code - 0x80)])),
    }
}

/// Las codificaciones base que un diccionario de fuente puede nombrar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BaseEncoding {
    Standard,
    WinAnsi,
    MacRoman,
}

impl BaseEncoding {
    pub fn from_name(name: &[u8]) -> Option<Self> {
        match name {
            b"StandardEncoding" => Some(Self::Standard),
            b"WinAnsiEncoding" => Some(Self::WinAnsi),
            b"MacRomanEncoding" => Some(Self::MacRoman),
            _ => None,
        }
    }

    pub fn glyph_name(self, code: u8) -> Option<&'static str> {
        // En ASCII, Win y Mac usan las comillas rectas; Standard, las curvas.
        let ascii_quote = |u: u32| match u {
            0x27 => Some("quotesingle"),
            0x60 => Some("grave"),
            _ => unicode_to_name(u),
        };
        match self {
            Self::Standard => standard_encoding(code),
            Self::WinAnsi => win_ansi_unicode(code).and_then(ascii_quote),
            Self::MacRoman => mac_roman_unicode(code).and_then(ascii_quote),
        }
    }
}

/// Código MacRoman de un nombre de glifo.
pub fn mac_roman_code(name: &str) -> Option<u8> {
    (32..=255u8).find(|&c| BaseEncoding::MacRoman.glyph_name(c) == Some(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_are_consistent() {
        assert_eq!(standard_strings().len(), 228);
        assert_eq!(standard_string(34), Some("A"));
        assert_eq!(standard_string(96), Some("exclamdown"));
        assert_eq!(standard_string(149), Some("germandbls"));
        assert_eq!(standard_string(228), Some("zcaron"));
        assert_eq!(standard_encoding(0xfb), Some("germandbls"));
        assert_eq!(standard_encoding(0x27), Some("quoteright"));
        assert_eq!(BaseEncoding::WinAnsi.glyph_name(0x27), Some("quotesingle"));
        assert_eq!(BaseEncoding::WinAnsi.glyph_name(0x80), Some("Euro"));
        assert_eq!(BaseEncoding::WinAnsi.glyph_name(0xe9), Some("eacute"));
        assert_eq!(BaseEncoding::MacRoman.glyph_name(0x8e), Some("eacute"));
        assert_eq!(mac_roman_code("eacute"), Some(0x8e));
        // Anexo D: en PDF, 0xDB es el signo de moneda y no el euro.
        assert_eq!(BaseEncoding::MacRoman.glyph_name(0xdb), Some("currency"));
        assert_eq!(name_to_unicode("uni0041"), Some(0x41));
        assert_eq!(name_to_unicode("u1F600"), Some(0x1f600));
        assert_eq!(name_to_unicode("box"), None);
    }
}
