//! Letra del sistema como último recurso, para lo que ni el PDF ni la fuente
//! incluida traen. Cada fichero se busca y se lee la primera vez que una página
//! pide un carácter suyo; si no está, se deja el hueco.

use super::load::parse_program;
use super::{Program, truetype};
use crate::scene::PathData;
use std::collections::BTreeSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

/// Bytes máximos de un fichero de fuente del sistema.
const MAX_FILE: u64 = 128 << 20;
/// Carpetas donde se buscan, con sus subcarpetas.
const ROOTS: &[&str] = if cfg!(test) {
    // Las pruebas no pueden depender de las fuentes instaladas.
    &[]
} else {
    &[
        "/System/Library/Fonts",
        "/usr/share/fonts",
        "/usr/local/share/fonts",
    ]
};
/// Caracteres sin glifo que se recuerdan.
const MAX_UNKNOWN: usize = 1 << 16;
/// Cuánto se baja por las subcarpetas.
const DEPTH: usize = 3;
/// Ficheros que se miran como mucho al buscar.
const MAX_ENTRIES: usize = 1 << 13;

/// Fuentes con repertorio amplio, de más a menos completa.
const GENERAL: [&str; 9] = [
    "Arial Unicode.ttf",
    "DejaVuSans.ttf",
    "NotoSansCJK-Regular.ttc",
    "DroidSansFallbackFull.ttf",
    "wqy-zenhei.ttc",
    "Hiragino Sans GB.ttc",
    "AppleSDGothicNeo.ttc",
    "Apple Symbols.ttf",
    "NotoSansSymbols2-Regular.ttf",
];

/// Fuentes de dibujos que se piden por su nombre.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pictures {
    Wingdings,
    Wingdings2,
    Wingdings3,
    Webdings,
}

/// Una fuente del sistema ya leída.
struct Face(Program);

impl Face {
    fn read(name: &str) -> Option<Self> {
        let path = locate(name)?;
        let file = std::fs::File::open(path).ok()?;
        let mut data = Vec::new();
        file.take(MAX_FILE + 1).read_to_end(&mut data).ok()?;
        if data.len() as u64 > MAX_FILE {
            return None;
        }
        parse_program(data).ok().map(Self)
    }

    fn cmaps(&self) -> Option<&truetype::Cmaps> {
        match &self.0 {
            Program::TrueType(f) => Some(&f.cmaps),
            Program::Cff(_, cmaps) => Some(cmaps),
            _ => None,
        }
    }

    fn glyph(&self, unicode: u32) -> Option<usize> {
        let gid = self.cmaps()?.unicode.as_ref()?.get(&unicode)?;
        Some(usize::from(*gid))
    }

    /// Fuentes de símbolos: el código va en la página `F000` de su `cmap`.
    fn symbol_glyph(&self, code: u8) -> Option<usize> {
        let map = self.cmaps()?.symbol.as_ref()?;
        let gid = map.get(&(0xf000 + u32::from(code)));
        gid.or_else(|| map.get(&u32::from(code)))
            .map(|&g| usize::from(g))
    }

    fn drawn(&self, gid: usize) -> Option<(PathData, f64)> {
        Some((self.0.outline(gid).ok()?, self.0.advance(gid).ok()?))
    }
}

fn locate(name: &str) -> Option<PathBuf> {
    let mut left = MAX_ENTRIES;
    ROOTS
        .iter()
        .find_map(|root| search(Path::new(root), name, DEPTH, &mut left))
}

fn search(dir: &Path, name: &str, depth: usize, left: &mut usize) -> Option<PathBuf> {
    let direct = dir.join(name);
    if direct.is_file() {
        return Some(direct);
    }
    let mut folders = Vec::new();
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        *left = left.checked_sub(1)?;
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            folders.push(entry.path());
        }
    }
    // El orden del directorio no está fijado.
    folders.sort();
    let depth = depth.checked_sub(1)?;
    folders.iter().find_map(|f| search(f, name, depth, left))
}

fn general(index: usize) -> Option<&'static Face> {
    static FACES: [OnceLock<Option<Face>>; GENERAL.len()] =
        [const { OnceLock::new() }; GENERAL.len()];
    FACES[index]
        .get_or_init(|| Face::read(GENERAL[index]))
        .as_ref()
}

/// Contorno (en em) y avance de un carácter en alguna fuente del sistema.
pub fn glyph(unicode: u32) -> Option<(PathData, f64)> {
    // Un carácter que no está en ninguna no se vuelve a buscar.
    static UNKNOWN: Mutex<BTreeSet<u32>> = Mutex::new(BTreeSet::new());
    if unicode == 0 || UNKNOWN.lock().is_ok_and(|u| u.contains(&unicode)) {
        return None;
    }
    let found = (0..GENERAL.len()).find_map(|i| {
        let face = general(i)?;
        face.drawn(face.glyph(unicode)?)
    });
    if found.is_none()
        && let Ok(mut unknown) = UNKNOWN.lock()
        && unknown.len() < MAX_UNKNOWN
    {
        unknown.insert(unicode);
    }
    found
}

/// Lo mismo para un código de una fuente de dibujos.
pub fn picture(font: Pictures, code: u8) -> Option<(PathData, f64)> {
    static FACES: [OnceLock<Option<Face>>; 4] = [const { OnceLock::new() }; 4];
    let (at, name) = match font {
        Pictures::Wingdings => (0, "Wingdings.ttf"),
        Pictures::Wingdings2 => (1, "Wingdings 2.ttf"),
        Pictures::Wingdings3 => (2, "Wingdings 3.ttf"),
        Pictures::Webdings => (3, "Webdings.ttf"),
    };
    let face = FACES[at].get_or_init(|| Face::read(name)).as_ref()?;
    face.drawn(face.symbol_glyph(code)?)
}
