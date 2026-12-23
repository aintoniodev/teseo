//! Las fuentes incluidas que sustituyen a las que el PDF no trae: Liberation
//! Sans, los recortes de TeX Gyre (`assets/tex-gyre`, Times y las estrechas) y
//! lo que a estos les falta, de Liberation Serif o Sans. Cada una se lee la
//! primera vez que se pide.

use super::cff::CffFont;
use super::truetype::{Cmaps, Sfnt, TrueTypeFont, read_advances};
use super::type2;
use crate::error::Error;
use crate::flate;
use crate::scene::PathData;
use std::sync::OnceLock;

const SANS: &[u8] = include_bytes!("../../assets/liberation-sans/LiberationSans-Regular.ttf");
const SPARE_SERIF: &[u8] = include_bytes!("../../assets/liberation-serif/TeseoSerif.ttf");

macro_rules! packed {
    ($name:literal) => {{
        static FACE: OnceLock<Option<CffFace>> = OnceLock::new();
        let packed = include_bytes!(concat!("../../assets/tex-gyre/", $name, ".otf.z"));
        FACE.get_or_init(|| CffFace::parse(packed).ok())
            .as_ref()
            .ok_or_else(unreadable)
    }};
}

fn unreadable() -> Error {
    Error::Invalid("la fuente incluida no se puede leer".into())
}

pub fn sans() -> Result<&'static TrueTypeFont, Error> {
    static FONT: OnceLock<Option<TrueTypeFont>> = OnceLock::new();
    FONT.get_or_init(|| TrueTypeFont::parse(SANS.to_vec()).ok())
        .as_ref()
        .ok_or_else(unreadable)
}

fn spare_serif() -> Result<&'static TrueTypeFont, Error> {
    static FONT: OnceLock<Option<TrueTypeFont>> = OnceLock::new();
    FONT.get_or_init(|| TrueTypeFont::parse(SPARE_SERIF.to_vec()).ok())
        .as_ref()
        .ok_or_else(unreadable)
}

/// Un recorte de TeX Gyre: CFF dentro de un OpenType comprimido.
pub struct CffFace {
    cff: CffFont,
    cmaps: Cmaps,
    advances: Vec<u16>,
}

impl CffFace {
    fn parse(packed: &[u8]) -> Result<Self, Error> {
        let data = flate::inflate(packed, None)?;
        let sfnt = Sfnt::parse(&data)?;
        let table = |tag| sfnt.table(tag).ok_or_else(unreadable);
        let cff = CffFont::parse(table(b"CFF ")?.to_vec())?;
        Ok(Self {
            cmaps: Cmaps::parse(table(b"cmap")?),
            advances: read_advances(&sfnt, cff.glyph_count()),
            cff,
        })
    }
}

/// La fuente que se ha elegido para sustituir a otra.
#[derive(Clone, Copy)]
enum Main {
    Glyf(&'static TrueTypeFont),
    Cff(&'static CffFace),
}

/// Glifo de la fuente elegida o de la de repuesto.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Gid {
    Main(u16),
    Spare(u16),
}

#[derive(Clone, Copy)]
pub struct Faces {
    main: Main,
    spare: Option<&'static TrueTypeFont>,
    /// Lo que la elegida ya trae dibujado y no hay que imitar.
    bold: bool,
    italic: bool,
}

impl Faces {
    /// Liberation Sans, sin repuesto y sin negrita ni cursiva propias.
    pub fn plain() -> Result<Self, Error> {
        Ok(Self {
            main: Main::Glyf(sans()?),
            spare: None,
            bold: false,
            italic: false,
        })
    }

    /// TeX Gyre Termes, el diseño de Times.
    pub fn serif(bold: bool, italic: bool) -> Result<Self, Error> {
        let main = match (bold, italic) {
            (false, false) => packed!("TeseoTermes-Regular")?,
            (true, false) => packed!("TeseoTermes-Bold")?,
            (false, true) => packed!("TeseoTermes-Italic")?,
            (true, true) => packed!("TeseoTermes-BoldItalic")?,
        };
        Ok(Self {
            main: Main::Cff(main),
            spare: Some(spare_serif()?),
            bold,
            italic,
        })
    }

    /// TeX Gyre Heros Bold, la negrita de Helvetica y Arial.
    pub fn sans_bold() -> Result<Self, Error> {
        Ok(Self {
            main: Main::Cff(packed!("TeseoSans-Bold")?),
            spare: Some(sans()?),
            bold: true,
            italic: false,
        })
    }

    /// TeX Gyre Heros Condensed, para las estrechas. Su cursiva es sintética.
    pub fn condensed(bold: bool) -> Result<Self, Error> {
        let main = if bold {
            packed!("TeseoCondensed-Bold")?
        } else {
            packed!("TeseoCondensed-Regular")?
        };
        Ok(Self {
            main: Main::Cff(main),
            spare: Some(sans()?),
            bold,
            italic: false,
        })
    }

    pub fn by_unicode(&self, unicode: u32) -> Option<Gid> {
        let cmaps = match self.main {
            Main::Glyf(font) => &font.cmaps,
            Main::Cff(face) => &face.cmaps,
        };
        let in_cmaps = |c: &Cmaps| c.unicode.as_ref()?.get(&unicode).copied();
        let spare = || in_cmaps(&self.spare?.cmaps).map(Gid::Spare);
        in_cmaps(cmaps).map(Gid::Main).or_else(spare)
    }

    /// Por un nombre que la fuente elegida tenga como propio.
    pub fn by_name(&self, name: &[u8]) -> Option<Gid> {
        let gid = match self.main {
            Main::Glyf(font) => font.post_names.get(name).copied(),
            Main::Cff(face) => face
                .cff
                .gid_for_name(name)
                .and_then(|g| u16::try_from(g).ok()),
        };
        gid.map(Gid::Main)
    }

    /// Avance en em según la fuente del glifo.
    pub fn advance(&self, gid: Gid) -> f64 {
        match (gid, self.main) {
            (Gid::Main(g), Main::Glyf(font)) => font.advance(usize::from(g)),
            (Gid::Main(g), Main::Cff(face)) => {
                let width = face.advances.get(usize::from(g)).or(face.advances.last());
                width.map_or(0.0, |&w| f64::from(w) * face.cff.font_matrix(0).a)
            }
            (Gid::Spare(g), _) => self.spare.map_or(0.0, |f| f.advance(usize::from(g))),
        }
    }

    /// Contorno y si falta imitar la negrita y la cursiva que se pidan.
    pub fn outline(&self, gid: Gid) -> Result<(PathData, bool, bool), Error> {
        Ok(match (gid, self.main) {
            (Gid::Main(g), Main::Glyf(font)) => (font.outline(usize::from(g))?, true, true),
            (Gid::Main(g), Main::Cff(face)) => {
                let gid = usize::from(g);
                let glyph = type2::run(&face.cff, gid, face.cff.font_matrix(gid))?;
                (glyph.path, !self.bold, !self.italic)
            }
            (Gid::Spare(g), _) => {
                let font = self.spare.ok_or_else(unreadable)?;
                (font.outline(usize::from(g))?, true, true)
            }
        })
    }
}

#[cfg(test)]
#[path = "included_tests.rs"]
mod tests;
