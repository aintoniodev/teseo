//! La región de texto (6.4): símbolos de un diccionario colocados en tiras.

use std::rc::Rc;

use super::bad;
use super::bitmap::{Bitmap, Budget, Op};
use super::huffman::{Bits, Table};
use super::mq::{self, Context, Integer, Mq};
use super::refine;
use crate::error::Error;

#[derive(Debug, Clone, Copy)]
pub(super) struct Params {
    pub width: u64,
    pub height: u64,
    pub instances: u64,
    /// Potencia de dos de las filas de una tira.
    pub log_strips: u32,
    pub default_pixel: u8,
    pub op: Op,
    pub transposed: bool,
    /// 0 abajo izquierda, 1 arriba izquierda, 2 abajo derecha, 3 arriba
    /// derecha.
    pub corner: u8,
    pub ds_offset: i64,
    pub refine: bool,
    pub refine_template: u8,
    pub refine_adaptive: [(i16, i16); 2],
}

/// Los contextos de enteros de una región de texto aritmética.
pub(super) struct Integers {
    dt: Integer,
    fs: Integer,
    ds: Integer,
    it: Integer,
    ri: Integer,
    rdw: Integer,
    rdh: Integer,
    pub(super) rdx: Integer,
    pub(super) rdy: Integer,
    id: Vec<Context>,
    id_length: u32,
}

impl Integers {
    pub(super) fn new(id_length: u32) -> Self {
        Self {
            dt: Integer::default(),
            fs: Integer::default(),
            ds: Integer::default(),
            it: Integer::default(),
            ri: Integer::default(),
            rdw: Integer::default(),
            rdh: Integer::default(),
            rdx: Integer::default(),
            rdy: Integer::default(),
            id: vec![0; 2 << id_length],
            id_length,
        }
    }

    /// Los contextos de IAID, que un refinamiento suelto también usa.
    pub(super) fn id_mut(&mut self) -> &mut [Context] {
        &mut self.id
    }
}

/// Las tablas de una región de texto Huffman.
pub(super) struct Tables {
    pub fs: Rc<Table>,
    pub ds: Rc<Table>,
    pub dt: Rc<Table>,
    pub rdw: Rc<Table>,
    pub rdh: Rc<Table>,
    pub rdx: Rc<Table>,
    pub rdy: Rc<Table>,
    pub size: Rc<Table>,
}

/// Cómo se escribe el número de símbolo.
pub(super) enum Ids {
    Fixed(u32),
    Coded(Table),
}

/// De dónde salen los valores de la región.
pub(super) enum Source<'a, 'd> {
    Arithmetic {
        mq: &'a mut Mq<'d>,
        ints: &'a mut Integers,
    },
    Huffman {
        bits: &'a mut Bits<'d>,
        tables: &'a Tables,
        ids: &'a Ids,
    },
}

/// Los cuatro incrementos de un refinamiento: ancho, alto y posición.
type Deltas = [i64; 4];

impl Source<'_, '_> {
    fn strip(&mut self) -> Result<i64, Error> {
        match self {
            Source::Arithmetic { mq, ints } => required(ints.dt.decode(mq)),
            Source::Huffman { bits, tables, .. } => tables.dt.value(bits),
        }
    }

    fn first(&mut self) -> Result<i64, Error> {
        match self {
            Source::Arithmetic { mq, ints } => required(ints.fs.decode(mq)),
            Source::Huffman { bits, tables, .. } => tables.fs.value(bits),
        }
    }

    /// `None` acaba la tira.
    fn next(&mut self) -> Result<Option<i64>, Error> {
        match self {
            Source::Arithmetic { mq, ints } => Ok(ints.ds.decode(mq)),
            Source::Huffman { bits, tables, .. } => tables.ds.decode(bits),
        }
    }

    fn row_in_strip(&mut self, log_strips: u32) -> Result<i64, Error> {
        if log_strips == 0 {
            return Ok(0);
        }
        match self {
            Source::Arithmetic { mq, ints } => required(ints.it.decode(mq)),
            Source::Huffman { bits, .. } => bits.read(log_strips).map(i64::from),
        }
    }

    fn symbol(&mut self) -> Result<usize, Error> {
        match self {
            Source::Arithmetic { mq, ints } => Ok(mq::symbol_id(mq, &mut ints.id, ints.id_length)),
            Source::Huffman { bits, ids, .. } => match ids {
                Ids::Fixed(length) => bits.read(*length).map(|v| v as usize),
                Ids::Coded(table) => table.value(bits).map(|v| v as usize),
            },
        }
    }

    fn refined(&mut self) -> Result<bool, Error> {
        match self {
            Source::Arithmetic { mq, ints } => required(ints.ri.decode(mq)).map(|v| v != 0),
            Source::Huffman { bits, .. } => bits.bit().map(|v| v != 0),
        }
    }

    fn deltas(&mut self) -> Result<Deltas, Error> {
        Ok(match self {
            Source::Arithmetic { mq, ints } => [
                required(ints.rdw.decode(mq))?,
                required(ints.rdh.decode(mq))?,
                required(ints.rdx.decode(mq))?,
                required(ints.rdy.decode(mq))?,
            ],
            Source::Huffman { bits, tables, .. } => [
                tables.rdw.value(bits)?,
                tables.rdh.value(bits)?,
                tables.rdx.value(bits)?,
                tables.rdy.value(bits)?,
            ],
        })
    }
}

pub(super) fn required(value: Option<i64>) -> Result<i64, Error> {
    value.ok_or_else(|| bad("fuera de banda inesperado"))
}

/// Lo que comparten las instancias de una región.
pub(super) struct Region<'a> {
    pub params: Params,
    pub symbols: &'a [Rc<Bitmap>],
    pub refine_contexts: &'a mut Vec<Context>,
}

impl Region<'_> {
    /// Decodifica la región. Un flujo que se estropea a medias deja lo pintado.
    pub(super) fn decode(
        &mut self,
        source: &mut Source<'_, '_>,
        budget: &mut Budget,
    ) -> Result<Bitmap, Error> {
        let p = self.params;
        let mut out = Bitmap::new(p.width, p.height, p.default_pixel, budget)?;
        let mut done = 0;
        match self.strips(source, budget, &mut out, &mut done) {
            Err(error) if done == 0 => Err(error),
            _ => Ok(out),
        }
    }

    fn strips(
        &mut self,
        source: &mut Source<'_, '_>,
        budget: &mut Budget,
        out: &mut Bitmap,
        done: &mut u64,
    ) -> Result<(), Error> {
        let p = self.params;
        let strips = 1i64 << p.log_strips;
        let mut strip_t = source.strip()?.saturating_mul(-strips);
        let mut first_s = 0i64;
        while *done < p.instances {
            // Una tira sin instancias también cuesta.
            budget.spend(16)?;
            strip_t = strip_t.saturating_add(source.strip()?.saturating_mul(strips));
            first_s = first_s.saturating_add(source.first()?);
            let mut s = first_s;
            while *done < p.instances {
                let t = strip_t.saturating_add(source.row_in_strip(p.log_strips)?);
                let id = source.symbol()?;
                s = self.place(source, budget, out, id, s, t)?;
                *done += 1;
                match source.next()? {
                    Some(ds) => s = s.saturating_add(ds).saturating_add(p.ds_offset),
                    None => break,
                }
            }
        }
        Ok(())
    }

    /// Pinta una instancia y devuelve la `S` que queda.
    fn place(
        &mut self,
        source: &mut Source<'_, '_>,
        budget: &mut Budget,
        out: &mut Bitmap,
        id: usize,
        mut s: i64,
        t: i64,
    ) -> Result<i64, Error> {
        let p = self.params;
        let symbol = Rc::clone(
            self.symbols
                .get(id)
                .ok_or_else(|| bad("símbolo inexistente"))?,
        );
        let bitmap = if p.refine && source.refined()? {
            Rc::new(self.refined_instance(source, budget, &symbol)?)
        } else {
            symbol
        };
        let (w, h) = (bitmap.width as i64, bitmap.height as i64);
        let (right, bottom) = (p.corner >= 2, p.corner == 0 || p.corner == 2);
        if !p.transposed && right {
            s = s.saturating_add(w - 1);
        }
        if p.transposed && bottom {
            s = s.saturating_add(h - 1);
        }
        let (x, y) = if p.transposed { (t, s) } else { (s, t) };
        let x = if right { x.saturating_sub(w - 1) } else { x };
        let y = if bottom { y.saturating_sub(h - 1) } else { y };
        budget.spend((w * h).unsigned_abs() + 16)?;
        out.combine(&bitmap, clamp(x), clamp(y), p.op);
        if !p.transposed && !right {
            s = s.saturating_add(w - 1);
        }
        if p.transposed && !bottom {
            s = s.saturating_add(h - 1);
        }
        Ok(s)
    }

    /// La instancia que parte de un símbolo y lo refina (6.4.11).
    fn refined_instance(
        &mut self,
        source: &mut Source<'_, '_>,
        budget: &mut Budget,
        symbol: &Bitmap,
    ) -> Result<Bitmap, Error> {
        let p = self.params;
        let [dw, dh, dx, dy] = source.deltas()?.map(clamp);
        let side = |base: usize, delta: i64| {
            u64::try_from(base as i64 + delta).map_err(|_| bad("refinamiento de tamaño negativo"))
        };
        let params = refine::Params {
            width: side(symbol.width, dw)?,
            height: side(symbol.height, dh)?,
            template: p.refine_template,
            typical: false,
            adaptive: p.refine_adaptive,
            dx: (dw >> 1) + dx,
            dy: (dh >> 1) + dy,
        };
        let contexts = &mut *self.refine_contexts;
        match source {
            Source::Arithmetic { mq, .. } => refine::decode(mq, contexts, symbol, &params, budget),
            Source::Huffman { bits, tables, .. } => {
                let size = tables.size.value(bits)?;
                let size = usize::try_from(size).map_err(|_| bad("tamaño negativo"))?;
                let mut mq = Mq::new(bits.take(size));
                refine::decode(&mut mq, contexts, symbol, &params, budget)
            }
        }
    }
}

/// Coordenadas acotadas para que las sumas no desborden.
fn clamp(v: i64) -> i64 {
    v.clamp(-(1 << 40), 1 << 40)
}
