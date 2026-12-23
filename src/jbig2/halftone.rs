//! Diccionarios de patrones y regiones de semitonos (6.6, 6.7 y anexo C).

use super::bad;
use super::bitmap::{Bitmap, Budget, Op};
use super::generic;
use super::mq::Mq;
use super::reader::Reader;
use crate::error::Error;

/// Patrones de un diccionario como mucho.
pub(super) const MAX_PATTERNS: usize = 1 << 16;
/// Celdas de una rejilla como mucho.
const MAX_CELLS: u64 = 1 << 26;

/// Un diccionario de patrones (7.4.4).
pub(super) fn patterns(data: &[u8], budget: &mut Budget) -> Result<Vec<Bitmap>, Error> {
    let mut reader = Reader::new(data);
    let flags = reader.u8()?;
    let (width, height) = (u64::from(reader.u8()?), u64::from(reader.u8()?));
    let count = u64::from(reader.u32()?) + 1;
    if width == 0 || height == 0 || count > MAX_PATTERNS as u64 {
        return Err(bad("diccionario de patrones no válido"));
    }
    // Cada patrón es un objeto, por pequeño que sea.
    budget.spend(64 * count)?;
    let strip_width = count * width;
    let strip = if flags & 1 != 0 {
        generic::mmr(reader.rest(), strip_width, height, budget)?.0
    } else {
        let template = (flags >> 1) & 3;
        let mut adaptive = generic::nominal(template);
        // El ancho viene en un byte: cabe de sobra.
        adaptive[0] = (-(width as i16), 0);
        let params = generic::Params {
            width: strip_width,
            height,
            template,
            typical: false,
            adaptive,
            skip: None,
        };
        let mut contexts = vec![0; generic::CONTEXTS];
        generic::decode(&mut Mq::new(reader.rest()), &mut contexts, &params, budget)?
    };
    (0..count)
        .map(|i| strip.columns((i * width) as usize, width as usize, budget))
        .collect()
}

/// La rejilla de una región de semitonos.
struct Grid {
    columns: u64,
    rows: u64,
    x: i64,
    y: i64,
    step_x: i64,
    step_y: i64,
}

impl Grid {
    /// La esquina del patrón de la celda `(column, row)`.
    fn at(&self, column: u64, row: u64) -> (i64, i64) {
        let (n, m) = (column as i64, row as i64);
        let x = (self.x + m * self.step_y + n * self.step_x) >> 8;
        let y = (self.y + m * self.step_x - n * self.step_y) >> 8;
        (x, y)
    }
}

struct Header {
    width: u64,
    height: u64,
    flags: u8,
    grid: Grid,
}

impl Header {
    fn read(reader: &mut Reader<'_>, width: u64, height: u64) -> Result<Self, Error> {
        let flags = reader.u8()?;
        let columns = u64::from(reader.u32()?);
        let rows = u64::from(reader.u32()?);
        let x = i64::from(reader.u32()? as i32);
        let y = i64::from(reader.u32()? as i32);
        let step_x = i64::from(reader.u16()?);
        let step_y = i64::from(reader.u16()?);
        if columns.saturating_mul(rows) > MAX_CELLS || columns > MAX_CELLS || rows > MAX_CELLS {
            return Err(bad("rejilla de semitonos demasiado grande"));
        }
        let grid = Grid {
            columns,
            rows,
            x,
            y,
            step_x,
            step_y,
        };
        Ok(Self {
            width,
            height,
            flags,
            grid,
        })
    }
}

/// Una región de semitonos de `width` por `height`, con los datos que siguen a
/// la información de región.
pub(super) fn region(
    data: &[u8],
    width: u64,
    height: u64,
    patterns: &[&Bitmap],
    budget: &mut Budget,
) -> Result<Bitmap, Error> {
    let first = *patterns
        .first()
        .ok_or_else(|| bad("semitonos sin patrones"))?;
    let mut reader = Reader::new(data);
    let header = Header::read(&mut reader, width, height)?;
    let op = Op::from_code((header.flags >> 4) & 7);
    let fill = header.flags >> 7;
    let mut out = Bitmap::new(header.width, header.height, fill, budget)?;
    let grid = &header.grid;
    budget.spend(grid.rows * grid.columns)?;
    let skip = (header.flags & 8 != 0)
        .then(|| skipped(grid, &header, first, budget))
        .transpose()?;
    let values = gray(
        &header,
        reader.rest(),
        patterns.len(),
        skip.as_ref(),
        budget,
    )?;
    for row in 0..grid.rows {
        for column in 0..grid.columns {
            let value = values[(row * grid.columns + column) as usize] as usize;
            let pattern = patterns[value.min(patterns.len() - 1)];
            let (x, y) = grid.at(column, row);
            // Se cobra el que se pinta: pueden no medir todos lo mismo.
            budget.spend((pattern.width * pattern.height) as u64 + 8)?;
            out.combine(pattern, x, y, op);
        }
    }
    Ok(out)
}

/// Las celdas cuyo patrón cae entero fuera (6.6.5.1).
fn skipped(
    grid: &Grid,
    header: &Header,
    pattern: &Bitmap,
    budget: &mut Budget,
) -> Result<Bitmap, Error> {
    let mut skip = Bitmap::new(grid.columns, grid.rows, 0, budget)?;
    for row in 0..grid.rows {
        for column in 0..grid.columns {
            let (x, y) = grid.at(column, row);
            let out = x + pattern.width as i64 <= 0
                || x >= header.width as i64
                || y + pattern.height as i64 <= 0
                || y >= header.height as i64;
            skip.data[(row * grid.columns + column) as usize] = u8::from(out);
        }
    }
    Ok(skip)
}

/// La imagen de grises de la rejilla, plano a plano en código Gray (C.5).
fn gray(
    header: &Header,
    data: &[u8],
    count: usize,
    skip: Option<&Bitmap>,
    budget: &mut Budget,
) -> Result<Vec<u32>, Error> {
    let grid = &header.grid;
    let planes = (usize::BITS - (count - 1).leading_zeros()).max(1);
    let template = (header.flags >> 1) & 3;
    let mut adaptive = generic::nominal(template);
    adaptive[0] = (if template <= 1 { 3 } else { 2 }, -1);
    let params = generic::Params {
        width: grid.columns,
        height: grid.rows,
        template,
        typical: false,
        adaptive,
        skip,
    };
    let mut values = vec![0u32; (grid.columns * grid.rows) as usize];
    let mut previous = vec![0u8; values.len()];
    let mut mq = Mq::new(data);
    let mut contexts = vec![0; generic::CONTEXTS];
    let mut rest = data;
    for plane in (0..planes).rev() {
        let mut bitmap = if header.flags & 1 != 0 {
            let (bitmap, used) = generic::mmr(rest, grid.columns, grid.rows, budget)?;
            rest = &rest[used..];
            bitmap
        } else {
            generic::decode(&mut mq, &mut contexts, &params, budget)?
        };
        for ((bit, above), value) in bitmap.data.iter_mut().zip(&mut previous).zip(&mut values) {
            *bit ^= *above;
            *above = *bit;
            *value |= u32::from(*bit) << plane;
        }
    }
    Ok(values)
}
