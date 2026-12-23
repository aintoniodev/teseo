//! El diccionario de símbolos (6.5 y 7.4.2).

use std::rc::Rc;

use super::bad;
use super::bitmap::{Bitmap, Budget, Op};
use super::generic;
use super::huffman::{Bits, Table};
use super::mq::{Context, Integer, Mq, symbol_id};
use super::reader::Reader;
use super::refine;
use super::text::{self, Ids, Integers, Source, required};
use crate::error::Error;

/// Símbolos de un diccionario, propios y heredados, como mucho.
const MAX_SYMBOLS: usize = 1 << 19;
/// Lado de un símbolo como mucho.
const MAX_SIDE: i64 = 1 << 20;
/// Píxeles de todos los símbolos nuevos de un diccionario como mucho.
const MAX_SYMBOL_PIXELS: u64 = 1 << 27;

/// Los contextos de región genérica y de refinamiento, que un diccionario
/// puede dejar para el siguiente.
#[derive(Clone)]
pub(super) struct Statistics {
    pub generic: Vec<Context>,
    pub refine: Vec<Context>,
}

pub(super) struct Dictionary {
    pub symbols: Vec<Rc<Bitmap>>,
    pub statistics: Option<Statistics>,
}

struct Params {
    huffman: bool,
    refagg: bool,
    reuse: bool,
    retain: bool,
    template: u8,
    refine_template: u8,
    adaptive: generic::Adaptive,
    refine_adaptive: [(i8, i8); 2],
    exported: u32,
    new: u32,
}

impl Params {
    fn read(reader: &mut Reader<'_>) -> Result<(Self, u16), Error> {
        let flags = reader.u16()?;
        let huffman = flags & 1 != 0;
        let refagg = flags & 2 != 0;
        let template = ((flags >> 10) & 3) as u8;
        let refine_template = ((flags >> 12) & 1) as u8;
        let mut adaptive = generic::nominal(template);
        if !huffman {
            let pairs = if template == 0 { 4 } else { 1 };
            for slot in adaptive.iter_mut().take(pairs) {
                *slot = reader.point()?;
            }
        }
        let mut refine_adaptive = [(-1, -1); 2];
        if refagg && refine_template == 0 {
            refine_adaptive = [reader.point()?, reader.point()?];
        }
        let params = Self {
            huffman,
            refagg,
            reuse: flags & 0x100 != 0,
            retain: flags & 0x200 != 0,
            template,
            refine_template,
            adaptive,
            refine_adaptive,
            exported: reader.u32()?,
            new: reader.u32()?,
        };
        Ok((params, flags))
    }
}

/// Las tablas propias del diccionario en Huffman.
struct Tables {
    height: Rc<Table>,
    width: Rc<Table>,
    size: Rc<Table>,
    instances: Rc<Table>,
    export: Table,
    /// Las del texto de una agregación y las de un solo refinamiento.
    text: text::Tables,
}

impl Tables {
    fn select(flags: u16, custom: &[Rc<Table>]) -> Result<Self, Error> {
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
        let standard = |n| Table::standard(n).map(Rc::new);
        Ok(Self {
            height: pick((flags >> 2) & 3, &[4, 5, 0, 0])?,
            width: pick((flags >> 4) & 3, &[2, 3, 0, 0])?,
            size: pick((flags >> 6) & 1, &[1, 0])?,
            instances: pick((flags >> 7) & 1, &[1, 0])?,
            export: Table::standard(1)?,
            text: text::Tables {
                fs: standard(6)?,
                ds: standard(8)?,
                dt: standard(11)?,
                rdw: standard(15)?,
                rdh: standard(15)?,
                rdx: standard(15)?,
                rdy: standard(15)?,
                size: standard(1)?,
            },
        })
    }
}

/// El estado mientras se decodifican los símbolos nuevos.
struct Decoder<'d> {
    params: Params,
    /// Bits del número de símbolo en una agregación.
    id_length: u32,
    statistics: Statistics,
    mq: Mq<'d>,
    bits: Bits<'d>,
    tables: Option<Tables>,
    height: Integer,
    width: Integer,
    instances: Integer,
    export: Integer,
    rdx: Integer,
    rdy: Integer,
    text: Integers,
    /// Los heredados seguidos de los nuevos.
    symbols: Vec<Rc<Bitmap>>,
    inherited: usize,
    pixels: u64,
}

/// Decodifica un diccionario a partir de los datos de su segmento.
pub(super) fn decode(
    data: &[u8],
    inherited: Vec<Rc<Bitmap>>,
    custom: &[Rc<Table>],
    previous: Option<&Statistics>,
    budget: &mut Budget,
) -> Result<Dictionary, Error> {
    let mut reader = Reader::new(data);
    let (params, flags) = Params::read(&mut reader)?;
    let total = inherited.len().saturating_add(params.new as usize);
    if total > MAX_SYMBOLS {
        return Err(bad("demasiados símbolos"));
    }
    let mut id_length = usize::BITS - total.saturating_sub(1).leading_zeros();
    if params.huffman {
        id_length = id_length.max(1);
    }
    // Contextos y heredados que se copian en cada diccionario.
    budget.spend(4 * total as u64 + (1 << 17))?;
    let statistics = match previous.filter(|_| params.reuse) {
        Some(previous) => previous.clone(),
        None => Statistics {
            generic: vec![0; generic::CONTEXTS],
            refine: vec![0; refine::CONTEXTS],
        },
    };
    let body = reader.rest();
    let tables = params
        .huffman
        .then(|| Tables::select(flags, custom))
        .transpose()?;
    let mut decoder = Decoder {
        inherited: inherited.len(),
        symbols: inherited,
        id_length,
        statistics,
        mq: Mq::new(body),
        bits: Bits::new(body),
        tables,
        height: Integer::default(),
        width: Integer::default(),
        instances: Integer::default(),
        export: Integer::default(),
        rdx: Integer::default(),
        rdy: Integer::default(),
        text: Integers::new(id_length),
        pixels: 0,
        params,
    };
    decoder.run(total, budget)?;
    decoder.exported(budget)
}

impl Decoder<'_> {
    /// Las clases de altura (6.5.5). Un flujo que se estropea a medias deja
    /// los símbolos ya leídos.
    fn run(&mut self, total: usize, budget: &mut Budget) -> Result<(), Error> {
        let mut height = 0i64;
        while self.symbols.len() < total {
            let before = self.symbols.len();
            match self.height_class(&mut height, total, budget) {
                Ok(()) => budget.spend(16)?,
                Err(error) if before == self.inherited => return Err(error),
                Err(_) => break,
            }
        }
        Ok(())
    }

    fn height_class(
        &mut self,
        height: &mut i64,
        total: usize,
        budget: &mut Budget,
    ) -> Result<(), Error> {
        let delta = match &self.tables {
            Some(tables) => tables.height.value(&mut self.bits)?,
            None => required(self.height.decode(&mut self.mq))?,
        };
        *height = height.saturating_add(delta);
        if !(0..=MAX_SIDE).contains(height) {
            return Err(bad("altura de símbolo no válida"));
        }
        // En Huffman sin agregación los mapas de la clase van juntos al final.
        let collective = self.params.huffman && !self.params.refagg;
        let mut widths = Vec::new();
        let (mut width, mut total_width) = (0i64, 0i64);
        loop {
            let delta = match &self.tables {
                Some(tables) => tables.width.decode(&mut self.bits)?,
                None => self.width.decode(&mut self.mq),
            };
            let Some(delta) = delta else { break };
            width = width.saturating_add(delta);
            if !(0..=MAX_SIDE).contains(&width) || self.symbols.len() + widths.len() >= total {
                return Err(bad("anchura de símbolo no válida"));
            }
            total_width += width;
            self.pixels += (width * *height) as u64 + 1;
            if self.pixels > MAX_SYMBOL_PIXELS {
                return Err(bad("símbolos demasiado grandes"));
            }
            if collective {
                widths.push(width as usize);
                budget.spend(16)?;
            } else {
                let symbol = self.symbol(width as u64, *height as u64, budget)?;
                self.symbols.push(Rc::new(symbol));
            }
        }
        if collective {
            self.collective(&widths, total_width as u64, *height as u64, budget)?;
        }
        Ok(())
    }

    fn symbol(&mut self, width: u64, height: u64, budget: &mut Budget) -> Result<Bitmap, Error> {
        if self.params.refagg {
            return self.aggregate(width, height, budget);
        }
        let params = generic::Params {
            width,
            height,
            template: self.params.template,
            typical: false,
            adaptive: self.params.adaptive,
            skip: None,
        };
        generic::decode(&mut self.mq, &mut self.statistics.generic, &params, budget)
    }

    /// Un símbolo hecho de otros (6.5.8.2).
    fn aggregate(&mut self, width: u64, height: u64, budget: &mut Budget) -> Result<Bitmap, Error> {
        let count = match &self.tables {
            Some(tables) => tables.instances.value(&mut self.bits)?,
            None => required(self.instances.decode(&mut self.mq))?,
        };
        if count == 1 {
            return self.single(width, height, budget);
        }
        let mut region = text::Region {
            params: text::Params {
                width,
                height,
                instances: u64::try_from(count).map_err(|_| bad("agregación negativa"))?,
                log_strips: 0,
                default_pixel: 0,
                op: Op::Or,
                transposed: false,
                corner: 1,
                ds_offset: 0,
                refine: true,
                refine_template: self.params.refine_template,
                refine_adaptive: self.params.refine_adaptive,
            },
            symbols: &self.symbols,
            refine_contexts: &mut self.statistics.refine,
        };
        let ids = Ids::Fixed(self.id_length);
        let mut source = match &self.tables {
            Some(tables) => Source::Huffman {
                bits: &mut self.bits,
                tables: &tables.text,
                ids: &ids,
            },
            None => Source::Arithmetic {
                mq: &mut self.mq,
                ints: &mut self.text,
            },
        };
        region.decode(&mut source, budget)
    }

    /// El refinamiento de un solo símbolo (6.5.8.2.2).
    fn single(&mut self, width: u64, height: u64, budget: &mut Budget) -> Result<Bitmap, Error> {
        let (id, dx, dy) = match &self.tables {
            Some(tables) => (
                self.bits.read(self.id_length)? as usize,
                tables.text.rdx.value(&mut self.bits)?,
                tables.text.rdy.value(&mut self.bits)?,
            ),
            None => (
                symbol_id(&mut self.mq, self.text.id_mut(), self.id_length),
                required(self.rdx.decode(&mut self.mq))?,
                required(self.rdy.decode(&mut self.mq))?,
            ),
        };
        let reference = Rc::clone(
            self.symbols
                .get(id)
                .ok_or_else(|| bad("símbolo inexistente"))?,
        );
        let params = refine::Params {
            width,
            height,
            template: self.params.refine_template,
            typical: false,
            adaptive: self.params.refine_adaptive,
            dx: dx.clamp(-MAX_SIDE, MAX_SIDE),
            dy: dy.clamp(-MAX_SIDE, MAX_SIDE),
        };
        let contexts = &mut self.statistics.refine;
        let Some(tables) = &self.tables else {
            return refine::decode(&mut self.mq, contexts, &reference, &params, budget);
        };
        let size = tables.size.value(&mut self.bits)?;
        let size = usize::try_from(size).map_err(|_| bad("tamaño negativo"))?;
        let mut mq = Mq::new(self.bits.take(size));
        refine::decode(&mut mq, contexts, &reference, &params, budget)
    }

    /// El mapa común de una clase de altura y su reparto (6.5.9).
    fn collective(
        &mut self,
        widths: &[usize],
        total: u64,
        height: u64,
        budget: &mut Budget,
    ) -> Result<(), Error> {
        let Some(tables) = &self.tables else {
            return Ok(());
        };
        let size = tables.size.value(&mut self.bits)?;
        let size = usize::try_from(size).map_err(|_| bad("tamaño negativo"))?;
        let strip = if size == 0 {
            let stride = (total as usize).div_ceil(8);
            let bytes = self.bits.take(stride.saturating_mul(height as usize));
            let mut strip = Bitmap::new(total, height, 0, budget)?;
            strip.unpack(bytes);
            strip
        } else {
            generic::mmr(self.bits.take(size), total, height, budget)?.0
        };
        let mut x = 0;
        for &width in widths {
            self.symbols.push(Rc::new(strip.columns(x, width, budget)?));
            x += width;
        }
        Ok(())
    }

    /// Los símbolos que el diccionario entrega (6.5.10).
    fn exported(mut self, budget: &mut Budget) -> Result<Dictionary, Error> {
        let total = self.symbols.len();
        let mut out = Vec::new();
        let (mut index, mut on, mut runs) = (0usize, false, 0usize);
        while index < total {
            let run = match &self.tables {
                Some(tables) => tables.export.value(&mut self.bits),
                None => required(self.export.decode(&mut self.mq)),
            };
            runs += 1;
            let run = run.ok().and_then(|r| usize::try_from(r).ok());
            let Some(run) = run.filter(|&r| r <= total - index && runs <= 2 * total + 2) else {
                // Sin marcas legibles se entregan los nuevos.
                out = self.symbols.split_off(self.inherited);
                break;
            };
            if on {
                out.extend_from_slice(&self.symbols[index..index + run]);
            }
            index += run;
            on = !on;
            budget.spend(run as u64 + 1)?;
        }
        out.truncate(self.params.exported as usize);
        Ok(Dictionary {
            symbols: out,
            statistics: self.params.retain.then_some(self.statistics),
        })
    }
}
