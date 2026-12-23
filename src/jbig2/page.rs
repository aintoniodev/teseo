//! La página y el reparto de cada segmento (7.3 y 8.2).

use std::collections::HashMap;
use std::rc::Rc;

use super::bad;
use super::bitmap::{Bitmap, Budget, Op};
use super::generic;
use super::halftone;
use super::huffman::{Bits, Table};
use super::mq::Mq;
use super::reader::Reader;
use super::refine;
use super::segments::Segment;
use super::symbols::{self, Dictionary};
use super::text::{self, Ids, Integers, Source, Tables};
use crate::error::Error;

/// Bytes de mapas intermedios, símbolos y patrones guardados como mucho.
const MAX_HELD: usize = 1 << 29;
/// Lo que pesa cada objeto guardado además de sus datos.
const OVERHEAD: usize = 64;

/// Lo que un segmento deja para los que lo nombran.
enum Stored {
    Symbols(Rc<Dictionary>),
    Patterns(Rc<Vec<Bitmap>>),
    Table(Rc<Table>),
    Region(Rc<Bitmap>),
}

/// La información de región (7.4.1).
#[derive(Clone, Copy)]
struct Info {
    width: u64,
    height: u64,
    x: i64,
    y: i64,
    op: Op,
}

impl Info {
    fn read(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            width: u64::from(reader.u32()?),
            height: u64::from(reader.u32()?),
            x: i64::from(reader.u32()?),
            y: i64::from(reader.u32()?),
            op: Op::from_code(reader.u8()? & 7),
        })
    }
}

pub(super) struct Page {
    bitmap: Option<Bitmap>,
    /// Alto desconocido: crece con cada región.
    grows: bool,
    fill: u8,
    /// Filas que caben en el tope de salida.
    limit: usize,
    stored: HashMap<u32, Stored>,
    held: usize,
    budget: Budget,
}

impl Page {
    pub(super) fn new(limit: usize) -> Self {
        Self {
            bitmap: None,
            grows: false,
            fill: 0,
            limit,
            stored: HashMap::new(),
            held: 0,
            budget: Budget::new(),
        }
    }

    /// Aplica un segmento; `true` si la página se acabó.
    pub(super) fn apply(&mut self, segment: &Segment<'_>) -> Result<bool, Error> {
        // Un número repetido que falle no puede dejar en pie al anterior.
        if matches!(segment.kind, 0 | 4 | 16 | 20 | 36 | 40 | 53) {
            self.stored.remove(&segment.number);
        }
        self.check_referred(segment)?;
        match segment.kind {
            0 => self.symbols(segment)?,
            4 | 6 | 7 => self.text(segment)?,
            16 => {
                let patterns = halftone::patterns(segment.data, &mut self.budget)?;
                self.hold(patterns.iter().map(|p| p.data.len() + OVERHEAD).sum())?;
                self.stored
                    .insert(segment.number, Stored::Patterns(Rc::new(patterns)));
            }
            20 | 22 | 23 => self.halftone(segment)?,
            36 | 38 | 39 => self.generic(segment)?,
            40 | 42 | 43 => self.refinement(segment)?,
            48 => self.start(segment.data)?,
            49 => return Ok(true),
            50 => self.end_stripe(segment.data)?,
            53 => {
                let table = Table::parse(segment.data)?;
                self.hold(table.weight() + OVERHEAD)?;
                self.stored
                    .insert(segment.number, Stored::Table(Rc::new(table)));
            }
            // Fin de fichero, perfiles y extensiones no dibujan nada.
            _ => {}
        }
        Ok(false)
    }

    /// Lo que un segmento nombra tiene que estar: con un diccionario de menos,
    /// los símbolos de los demás cambiarían de número y saldría otro texto.
    fn check_referred(&self, segment: &Segment<'_>) -> Result<(), Error> {
        let needs = matches!(segment.kind, 0 | 4 | 6 | 7 | 20 | 22 | 23 | 40 | 42 | 43);
        if needs && !segment.referred.iter().all(|n| self.stored.contains_key(n)) {
            return Err(bad("falta un segmento referido"));
        }
        Ok(())
    }

    /// Si ya no cabe nada más, no merece la pena seguir decodificando.
    pub(super) fn full(&self) -> bool {
        self.held > MAX_HELD
    }

    fn start(&mut self, data: &[u8]) -> Result<(), Error> {
        if self.bitmap.is_some() {
            return Ok(());
        }
        let mut reader = Reader::new(data);
        let width = u64::from(reader.u32()?);
        let height = reader.u32()?;
        reader.bytes(8)?;
        let flags = reader.u8()?;
        self.fill = (flags >> 2) & 1;
        self.grows = height == u32::MAX;
        let height = if self.grows { 0 } else { u64::from(height) };
        let rows = self.rows_that_fit(width as usize) as u64;
        self.bitmap = Some(Bitmap::new(
            width,
            height.min(rows),
            self.fill,
            &mut self.budget,
        )?);
        Ok(())
    }

    fn rows_that_fit(&self, width: usize) -> usize {
        self.limit / width.div_ceil(8).max(1) + 1
    }

    /// Alarga una página de alto desconocido hasta `height` filas.
    fn grow(&mut self, height: i64) -> Result<(), Error> {
        let Some(width) = self.bitmap.as_ref().map(|b| b.width) else {
            return Ok(());
        };
        let rows = self.rows_that_fit(width);
        let fill = self.fill;
        let Some(page) = self.bitmap.as_mut().filter(|_| self.grows) else {
            return Ok(());
        };
        let height = usize::try_from(height).unwrap_or(0).min(rows);
        if height <= page.height {
            return Ok(());
        }
        let pixels = width.saturating_mul(height);
        if pixels > 1 << 28 {
            return Err(bad("página demasiado grande"));
        }
        self.budget
            .spend(((height - page.height) * width.max(1)) as u64)?;
        page.data.resize(pixels, fill);
        page.height = height;
        Ok(())
    }

    fn end_stripe(&mut self, data: &[u8]) -> Result<(), Error> {
        let last = Reader::new(data).u32()?;
        self.grow(i64::from(last) + 1)
    }

    fn hold(&mut self, bytes: usize) -> Result<(), Error> {
        self.held = self.held.saturating_add(bytes);
        if self.held > MAX_HELD {
            return Err(bad("demasiados mapas guardados"));
        }
        Ok(())
    }

    /// Compone una región inmediata o la guarda si es intermedia.
    fn place(&mut self, segment: &Segment<'_>, info: Info, region: Bitmap) -> Result<(), Error> {
        if matches!(segment.kind, 4 | 20 | 36 | 40) {
            self.hold(region.data.len() + OVERHEAD)?;
            self.stored
                .insert(segment.number, Stored::Region(Rc::new(region)));
            return Ok(());
        }
        self.grow(info.y + region.height as i64)?;
        let page = self
            .bitmap
            .as_mut()
            .ok_or_else(|| bad("región sin página"))?;
        self.budget.spend(region.data.len() as u64 / 8)?;
        page.combine(&region, info.x, info.y, info.op);
        Ok(())
    }

    fn referred<'a, T>(
        &'a self,
        segment: &Segment<'_>,
        pick: impl Fn(&'a Stored) -> Option<T>,
    ) -> impl Iterator<Item = T> {
        segment
            .referred
            .iter()
            .filter_map(move |n| self.stored.get(n).and_then(&pick))
    }

    fn input_symbols(&self, segment: &Segment<'_>) -> Result<Vec<Rc<Bitmap>>, Error> {
        let mut out = Vec::new();
        for dictionary in self.referred(segment, |s| match s {
            Stored::Symbols(d) => Some(d),
            _ => None,
        }) {
            if out.len() + dictionary.symbols.len() > 1 << 19 {
                return Err(bad("demasiados símbolos"));
            }
            out.extend(dictionary.symbols.iter().cloned());
        }
        Ok(out)
    }

    fn custom_tables(&self, segment: &Segment<'_>) -> Vec<Rc<Table>> {
        self.referred(segment, |s| match s {
            Stored::Table(t) => Some(Rc::clone(t)),
            _ => None,
        })
        .collect()
    }

    fn symbols(&mut self, segment: &Segment<'_>) -> Result<(), Error> {
        let inherited = self.input_symbols(segment)?;
        self.budget.spend(inherited.len() as u64)?;
        let custom = self.custom_tables(segment);
        let previous = self
            .referred(segment, |s| match s {
                Stored::Symbols(d) => Some(Rc::clone(d)),
                _ => None,
            })
            .last();
        let statistics = previous.as_ref().and_then(|d| d.statistics.as_ref());
        let dictionary = symbols::decode(
            segment.data,
            inherited,
            &custom,
            statistics,
            &mut self.budget,
        )?;
        let pixels: usize = dictionary
            .symbols
            .iter()
            .map(|s| s.data.len() + OVERHEAD)
            .sum();
        let kept = dictionary.statistics.as_ref();
        let statistics = kept.map_or(0, |s| s.generic.len() + s.refine.len());
        self.hold(pixels + statistics)?;
        self.stored
            .insert(segment.number, Stored::Symbols(Rc::new(dictionary)));
        Ok(())
    }

    fn generic(&mut self, segment: &Segment<'_>) -> Result<(), Error> {
        let mut reader = Reader::new(segment.data);
        let mut info = Info::read(&mut reader)?;
        let flags = reader.u8()?;
        if flags & 0x10 != 0 {
            return Err(Error::Unsupported(
                "JBIG2Decode: plantilla de 12 píxeles adaptativos".into(),
            ));
        }
        if let Some(rows) = segment.rows {
            info.height = info.height.min(u64::from(rows));
        }
        // Lo que cae bajo el tope de salida no hace falta decodificarlo.
        if let Some(page) = self.bitmap.as_ref() {
            let room = self.rows_that_fit(page.width) as i64 - info.y;
            info.height = info.height.min(room.max(0) as u64);
        }
        let region = if flags & 1 != 0 {
            generic::mmr(reader.rest(), info.width, info.height, &mut self.budget)?.0
        } else {
            let template = (flags >> 1) & 3;
            let mut adaptive = generic::nominal(template);
            let pairs = if template == 0 { 4 } else { 1 };
            for slot in adaptive.iter_mut().take(pairs) {
                *slot = reader.point()?;
            }
            let params = generic::Params {
                width: info.width,
                height: info.height,
                template,
                typical: flags & 8 != 0,
                adaptive,
                skip: None,
            };
            let mut contexts = vec![0; generic::CONTEXTS];
            let mut mq = Mq::new(reader.rest());
            generic::decode(&mut mq, &mut contexts, &params, &mut self.budget)?
        };
        self.place(segment, info, region)
    }

    fn refinement(&mut self, segment: &Segment<'_>) -> Result<(), Error> {
        let mut reader = Reader::new(segment.data);
        let info = Info::read(&mut reader)?;
        let flags = reader.u8()?;
        let template = flags & 1;
        let mut adaptive = [(-1, -1); 2];
        if template == 0 {
            adaptive = [reader.point()?, reader.point()?];
        }
        let params = refine::Params {
            width: info.width,
            height: info.height,
            template,
            typical: flags & 2 != 0,
            adaptive,
            dx: 0,
            dy: 0,
        };
        let earlier = self
            .referred(segment, |s| match s {
                Stored::Region(r) => Some(Rc::clone(r)),
                _ => None,
            })
            .next();
        // Sin región referida se refina lo que ya hay en la página.
        let reference = match earlier {
            Some(region) => region,
            None => {
                self.grow(info.y + info.height as i64)?;
                let mut under = Bitmap::new(info.width, info.height, 0, &mut self.budget)?;
                let page = self
                    .bitmap
                    .as_ref()
                    .ok_or_else(|| bad("región sin página"))?;
                under.combine(page, -info.x, -info.y, Op::Replace);
                Rc::new(under)
            }
        };
        let mut contexts = vec![0; refine::CONTEXTS];
        let mut mq = Mq::new(reader.rest());
        let region = refine::decode(
            &mut mq,
            &mut contexts,
            &reference,
            &params,
            &mut self.budget,
        )?;
        self.place(segment, info, region)
    }

    fn halftone(&mut self, segment: &Segment<'_>) -> Result<(), Error> {
        let mut reader = Reader::new(segment.data);
        let info = Info::read(&mut reader)?;
        let dictionaries: Vec<Rc<Vec<Bitmap>>> = self
            .referred(segment, |s| match s {
                Stored::Patterns(p) => Some(Rc::clone(p)),
                _ => None,
            })
            .collect();
        // Cada diccionario se puede nombrar muchas veces: se suma antes de
        // reunirlos.
        let count: usize = dictionaries.iter().map(|d| d.len()).sum();
        if count > halftone::MAX_PATTERNS {
            return Err(bad("demasiados patrones"));
        }
        let patterns: Vec<&Bitmap> = dictionaries.iter().flat_map(|d| d.iter()).collect();
        let region = halftone::region(
            reader.rest(),
            info.width,
            info.height,
            &patterns,
            &mut self.budget,
        )?;
        self.place(segment, info, region)
    }

    fn text(&mut self, segment: &Segment<'_>) -> Result<(), Error> {
        let mut reader = Reader::new(segment.data);
        let info = Info::read(&mut reader)?;
        let symbols = self.input_symbols(segment)?;
        // Contextos y códigos de símbolo que se montan para cada región.
        self.budget.spend(4 * symbols.len() as u64 + (1 << 16))?;
        let custom = self.custom_tables(segment);
        let region = text_region(&mut reader, info, &symbols, &custom, &mut self.budget)?;
        self.place(segment, info, region)
    }

    /// La salida empaquetada, o el primer fallo si no hay página.
    pub(super) fn finish(self, failure: Option<Error>) -> Result<Vec<u8>, Error> {
        let Some(page) = self.bitmap else {
            return Err(failure.unwrap_or_else(|| bad("sin información de página")));
        };
        let blank = page.data.iter().all(|&p| p == self.fill);
        if let Some(error) = failure.filter(|_| blank) {
            return Err(error);
        }
        let stride = page.width.div_ceil(8);
        let mut out = vec![0xff; stride * page.height];
        if page.width > 0 {
            for (bytes, row) in out.chunks_mut(stride).zip(page.data.chunks(page.width)) {
                for (byte, pixels) in bytes.iter_mut().zip(row.chunks(8)) {
                    let black = pixels
                        .iter()
                        .enumerate()
                        .fold(0, |b, (i, &p)| b | p << (7 - i));
                    *byte = !black;
                }
            }
        }
        Ok(out)
    }
}

/// Una región de texto (7.4.3), ya leída su información de región.
fn text_region(
    reader: &mut Reader<'_>,
    info: Info,
    symbols: &[Rc<Bitmap>],
    custom: &[Rc<Table>],
    budget: &mut Budget,
) -> Result<Bitmap, Error> {
    let flags = reader.u16()?;
    let huffman = flags & 1 != 0;
    let huffman_flags = if huffman { reader.u16()? } else { 0 };
    let refine = flags & 2 != 0;
    let refine_template = (flags >> 15) as u8;
    let mut refine_adaptive = [(-1, -1); 2];
    if refine && refine_template == 0 {
        refine_adaptive = [reader.point()?, reader.point()?];
    }
    // Cinco bits con signo.
    let ds_offset = i64::from(((flags >> 10) & 31) as i8) - 32 * i64::from((flags >> 14) & 1);
    let params = text::Params {
        width: info.width,
        height: info.height,
        instances: u64::from(reader.u32()?),
        log_strips: u32::from((flags >> 2) & 3),
        default_pixel: ((flags >> 9) & 1) as u8,
        op: Op::from_code(((flags >> 7) & 3) as u8),
        transposed: flags & 0x40 != 0,
        corner: ((flags >> 4) & 3) as u8,
        ds_offset,
        refine,
        refine_template,
        refine_adaptive,
    };
    let mut refine_contexts = vec![0; refine::CONTEXTS];
    let mut region = text::Region {
        params,
        symbols,
        refine_contexts: &mut refine_contexts,
    };
    let body = reader.rest();
    if !huffman {
        let length = usize::BITS - symbols.len().saturating_sub(1).leading_zeros();
        let mut mq = Mq::new(body);
        let mut ints = Integers::new(length);
        let mut source = Source::Arithmetic {
            mq: &mut mq,
            ints: &mut ints,
        };
        return region.decode(&mut source, budget);
    }
    let tables = text_tables(huffman_flags, custom)?;
    let mut bits = Bits::new(body);
    let ids = Ids::Coded(symbol_codes(&mut bits, symbols.len())?);
    let mut source = Source::Huffman {
        bits: &mut bits,
        tables: &tables,
        ids: &ids,
    };
    region.decode(&mut source, budget)
}

fn text_tables(flags: u16, custom: &[Rc<Table>]) -> Result<Tables, Error> {
    let mut custom = custom.iter();
    let mut pick = |selector: u16, choices: &[u8]| -> Result<Rc<Table>, Error> {
        match choices.get(usize::from(selector)) {
            Some(&n) if n > 0 => Table::standard(n).map(Rc::new),
            _ => custom
                .next()
                .cloned()
                .ok_or_else(|| bad("falta una tabla Huffman propia")),
        }
    };
    let fs = pick(flags & 3, &[6, 7, 0, 0])?;
    let ds = pick((flags >> 2) & 3, &[8, 9, 10, 0])?;
    let dt = pick((flags >> 4) & 3, &[11, 12, 13, 0])?;
    let rdw = pick((flags >> 6) & 3, &[14, 15, 0, 0])?;
    let rdh = pick((flags >> 8) & 3, &[14, 15, 0, 0])?;
    let rdx = pick((flags >> 10) & 3, &[14, 15, 0, 0])?;
    let rdy = pick((flags >> 12) & 3, &[14, 15, 0, 0])?;
    let size = pick((flags >> 14) & 1, &[1, 0])?;
    Ok(Tables {
        fs,
        ds,
        dt,
        rdw,
        rdh,
        rdx,
        rdy,
        size,
    })
}

/// Los códigos de símbolo, que van comprimidos a su vez (7.4.3.1.7).
fn symbol_codes(bits: &mut Bits<'_>, count: usize) -> Result<Table, Error> {
    let mut lengths = [0u8; 35];
    for length in &mut lengths {
        *length = bits.read(4)? as u8;
    }
    let runs = Table::from_lengths(&lengths)?;
    let mut out = Vec::with_capacity(count);
    while out.len() < count {
        let code = runs.value(bits)?;
        let (value, repeat) = match code {
            0..32 => (code as u8, 1),
            32 => {
                let last = *out.last().ok_or_else(|| bad("repetición sin anterior"))?;
                (last, bits.read(2)? + 3)
            }
            33 => (0, bits.read(3)? + 3),
            _ => (0, bits.read(7)? + 11),
        };
        for _ in 0..repeat {
            out.push(value);
        }
    }
    out.truncate(count);
    bits.align();
    Table::from_lengths(&out)
}
