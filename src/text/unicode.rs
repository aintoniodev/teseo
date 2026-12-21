//! Nombres de glifo a Unicode (lista de Adobe, a mano), ligaduras y la
//! normalización que usa la búsqueda.

use crate::fonts::encoding::name_to_unicode;
use std::collections::HashMap;
use std::sync::OnceLock;

// Adobe Glyph List (extracto): los nombres de glifo y sus códigos Unicode de
// esta tabla proceden de la Adobe Glyph List, https://github.com/adobe-type-tools/agl-aglfn
//
// Copyright 2002-2019 Adobe (http://www.adobe.com/).
// All rights reserved.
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

/// Nombres de la Adobe Glyph List que no cubre `fonts::encoding`, con su
/// código en hexadecimal. Sigue el orden de Unicode.
const EXTRA_NAMES: &str = "\
Amacron 100 amacron 101 Abreve 102 abreve 103 Aogonek 104 aogonek 105 Cacute 106 cacute 107 \
Ccircumflex 108 ccircumflex 109 Cdotaccent 10A cdotaccent 10B Ccaron 10C ccaron 10D Dcaron 10E \
dcaron 10F Dcroat 110 dcroat 111 Emacron 112 emacron 113 Ebreve 114 ebreve 115 Edotaccent 116 \
edotaccent 117 Eogonek 118 eogonek 119 Ecaron 11A ecaron 11B Gcircumflex 11C gcircumflex 11D \
Gbreve 11E gbreve 11F Gdotaccent 120 gdotaccent 121 Gcommaaccent 122 gcommaaccent 123 \
Hcircumflex 124 hcircumflex 125 Hbar 126 hbar 127 Itilde 128 itilde 129 Imacron 12A imacron 12B \
Ibreve 12C ibreve 12D Iogonek 12E iogonek 12F Idotaccent 130 IJ 132 ij 133 Jcircumflex 134 \
jcircumflex 135 Kcommaaccent 136 kcommaaccent 137 kgreenlandic 138 Lacute 139 lacute 13A \
Lcommaaccent 13B lcommaaccent 13C Lcaron 13D lcaron 13E Ldot 13F ldot 140 Nacute 143 nacute 144 \
Ncommaaccent 145 ncommaaccent 146 Ncaron 147 ncaron 148 napostrophe 149 Eng 14A eng 14B \
Omacron 14C omacron 14D Obreve 14E obreve 14F Ohungarumlaut 150 ohungarumlaut 151 Racute 154 \
racute 155 Rcommaaccent 156 rcommaaccent 157 Rcaron 158 rcaron 159 Sacute 15A sacute 15B \
Scircumflex 15C scircumflex 15D Scedilla 15E scedilla 15F Tcommaaccent 162 tcommaaccent 163 \
Tcaron 164 tcaron 165 Tbar 166 tbar 167 Utilde 168 utilde 169 Umacron 16A umacron 16B Ubreve 16C \
ubreve 16D Uring 16E uring 16F Uhungarumlaut 170 uhungarumlaut 171 Uogonek 172 uogonek 173 \
Wcircumflex 174 wcircumflex 175 Ycircumflex 176 ycircumflex 177 Zacute 179 zacute 17A \
Zdotaccent 17B zdotaccent 17C longs 17F Ohorn 1A0 ohorn 1A1 Uhorn 1AF uhorn 1B0 Schwa 18F \
schwa 259 dotlessj 237 Scommaaccent 218 scommaaccent 219 \
Alpha 391 Beta 392 Gamma 393 Delta 394 Epsilon 395 Zeta 396 Eta 397 Theta 398 Iota 399 \
Kappa 39A Lambda 39B Mu 39C Nu 39D Xi 39E Omicron 39F Pi 3A0 Rho 3A1 Sigma 3A3 Tau 3A4 \
Upsilon 3A5 Phi 3A6 Chi 3A7 Psi 3A8 Omega 3A9 alpha 3B1 beta 3B2 gamma 3B3 delta 3B4 \
epsilon 3B5 zeta 3B6 eta 3B7 theta 3B8 iota 3B9 kappa 3BA lambda 3BB nu 3BD xi 3BE \
omicron 3BF pi 3C0 rho 3C1 sigma1 3C2 sigma 3C3 tau 3C4 upsilon 3C5 phi 3C6 chi 3C7 \
psi 3C8 omega 3C9 Deltagreek 394 Omegagreek 3A9 mugreek 3BC \
figuredash 2012 quotereversed 201B minute 2032 second 2033 overline 203E oneeighth 215B \
threeeighths 215C fiveeighths 215D seveneighths 215E onethird 2153 twothirds 2154 \
arrowleft 2190 arrowup 2191 arrowright 2192 arrowdown 2193 arrowboth 2194 arrowupdn 2195 \
universal 2200 partialdiff 2202 existential 2203 emptyset 2205 gradient 2207 element 2208 \
notelement 2209 suchthat 220B product 220F summation 2211 minus 2212 asteriskmath 2217 \
radical 221A proportional 221D infinity 221E angle 2220 logicaland 2227 logicalor 2228 \
intersection 2229 union 222A integral 222B therefore 2234 similar 223C congruent 2245 \
approxequal 2248 notequal 2260 equivalence 2261 lessequal 2264 greaterequal 2265 \
propersubset 2282 propersuperset 2283 notsubset 2284 reflexsubset 2286 reflexsuperset 2287 \
circleplus 2295 circlemultiply 2297 perpendicular 22A5 dotmath 22C5 lozenge 25CA \
sfthyphen AD softhyphen AD nonbreakingspace A0 overscore AF middot B7 \
ff FB00 ffi FB03 ffl FB04 longst FB05 st FB06 \
heart 2665 spade 2660 club 2663 diamond 2666 checkmark 2713 \
ordfeminine AA ordmasculine BA";

fn extra() -> &'static HashMap<&'static str, u32> {
    static MAP: OnceLock<HashMap<&'static str, u32>> = OnceLock::new();
    MAP.get_or_init(|| {
        let mut words = EXTRA_NAMES.split_whitespace();
        let mut map = HashMap::new();
        while let (Some(name), Some(hex)) = (words.next(), words.next()) {
            if let Ok(code) = u32::from_str_radix(hex, 16) {
                map.entry(name).or_insert(code);
            }
        }
        map
    })
}

/// Cirílico de la lista de Adobe: `afii10017` a `afii10049` (mayúsculas) y
/// `afii10065` a `afii10097` (minúsculas).
fn cyrillic(name: &str) -> Option<u32> {
    let n: u32 = name.strip_prefix("afii")?.parse().ok()?;
    match n {
        10017..=10022 => Some(0x410 + (n - 10017)),
        10023 => Some(0x401),
        10024..=10049 => Some(0x416 + (n - 10024)),
        10065..=10070 => Some(0x430 + (n - 10065)),
        10071 => Some(0x451),
        10072..=10097 => Some(0x436 + (n - 10072)),
        _ => None,
    }
}

/// Unicode de un solo componente de nombre de glifo.
fn component(name: &str) -> Option<char> {
    let code = name_to_unicode(name)
        .or_else(|| extra().get(name).copied())
        .or_else(|| cyrillic(name))?;
    char::from_u32(code)
}

/// Texto de un nombre de glifo (AGL, 2.ª y 3.ª reglas): sin sufijo tras el
/// primer punto y con `_` uniendo los componentes de una ligadura.
pub fn glyph_name_text(name: &str) -> Option<String> {
    let base = name.split('.').next().filter(|b| !b.is_empty())?;
    let mut out = String::new();
    for part in base.split('_') {
        out.push(component(part)?);
    }
    Some(out)
}

/// Letras de una ligadura tipográfica, si `c` lo es.
pub fn ligature(c: char) -> Option<&'static str> {
    Some(match c {
        '\u{fb00}' => "ff",
        '\u{fb01}' => "fi",
        '\u{fb02}' => "fl",
        '\u{fb03}' => "ffi",
        '\u{fb04}' => "ffl",
        '\u{fb05}' | '\u{fb06}' => "st",
        _ => return None,
    })
}

/// Los caracteres de `text` con las ligaduras ya en sus letras.
pub fn expand(text: &str) -> Vec<char> {
    let mut out = Vec::with_capacity(text.len());
    for c in text.chars() {
        match ligature(c) {
            Some(letters) => out.extend(letters.chars()),
            None => out.push(c),
        }
    }
    out
}

/// Latin-1 de U+00C0 a U+00DF; `?` marca lo que no se reduce a una letra.
const LATIN1_UPPER: &[u8; 32] = b"aaaaaa?ceeeeiiiidnooooo?ouuuuy??";
/// Latin-1 de U+00E0 a U+00FF.
const LATIN1_LOWER: &[u8; 32] = b"aaaaaa?ceeeeiiiidnooooo?ouuuuy?y";
/// Latin Extendido-A, de U+0100 a U+017F.
const LATIN_EXT_A: &[u8; 128] = b"aaaaaaccccccccdd\
ddeeeeeeeeeegggg\
gggghhhhiiiiiiii\
iiiijjkkklllllll\
lllnnnnnnnnnoooo\
oooorrrrrrssssss\
ssttttttuuuuuuuu\
uuuuwwyyyzzzzzzs";

/// Normalización de la búsqueda: minúsculas, sin acentos (Latin-1 y Latin
/// Extendido-A; las marcas combinadas se descartan) y `ß`, `æ`, `œ` en dos
/// letras. El resto de la escritura pasa por `char::to_lowercase`.
pub fn fold(c: char, out: &mut Vec<char>) {
    let code = c as u32;
    let reduced = match code {
        0x300..=0x36f => return,
        0xdf => return out.extend(['s', 's']),
        0xc6 | 0xe6 => return out.extend(['a', 'e']),
        0x152 | 0x153 => return out.extend(['o', 'e']),
        0xc0..=0xdf => LATIN1_UPPER[(code - 0xc0) as usize],
        0xe0..=0xff => LATIN1_LOWER[(code - 0xe0) as usize],
        0x100..=0x17f => LATIN_EXT_A[(code - 0x100) as usize],
        _ => b'?',
    };
    if reduced != b'?' {
        out.push(char::from(reduced));
    } else {
        out.extend(c.to_lowercase());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_cover_standard_extra_and_composites() {
        assert_eq!(glyph_name_text("A").as_deref(), Some("A"));
        assert_eq!(glyph_name_text("eacute").as_deref(), Some("é"));
        assert_eq!(glyph_name_text("Scaron").as_deref(), Some("Š"));
        assert_eq!(glyph_name_text("alpha").as_deref(), Some("α"));
        assert_eq!(glyph_name_text("afii10017").as_deref(), Some("А"));
        assert_eq!(glyph_name_text("afii10024").as_deref(), Some("Ж"));
        assert_eq!(glyph_name_text("afii10097").as_deref(), Some("я"));
        assert_eq!(glyph_name_text("f_f_i").as_deref(), Some("ffi"));
        assert_eq!(glyph_name_text("a.sc").as_deref(), Some("a"));
        assert_eq!(glyph_name_text("uni20AC").as_deref(), Some("€"));
        assert_eq!(glyph_name_text(".notdef"), None);
        assert_eq!(glyph_name_text("g123"), None);
    }

    #[test]
    fn ligatures_expand_and_fold() {
        assert_eq!(expand("\u{fb01}n"), vec!['f', 'i', 'n']);
        let mut out = Vec::new();
        for c in "Ñandú ßÆ ŁŚ".chars() {
            fold(c, &mut out);
        }
        assert_eq!(out.iter().collect::<String>(), "nandu ssae ls");
    }
}
