//! Intérprete de charstrings Type 1, con `seac`, `sbw` y los OtherSubrs de flex
//! y de sustitución de hints.

use super::bytes::{be, invalid, u8_at};
use super::encoding::standard_encoding;
use super::pen::Pen;
use super::type1::Type1Font;
use crate::error::Error;
use crate::geom::{Matrix, Point};
use crate::scene::PathData;

const MAX_STACK: usize = 64;
const MAX_SUBR_DEPTH: usize = 10;
const MAX_STEPS: usize = 1 << 19;
const MAX_FLEX_POINTS: usize = 7;

struct Machine<'a> {
    font: &'a Type1Font,
    stack: Vec<f64>,
    /// Pila de PostScript que comparten `callothersubr` y `pop`.
    results: Vec<f64>,
    pen: Pen,
    flex: Option<Vec<Point>>,
    side_bearing: Point,
    origin: Point,
    width: f64,
    steps: usize,
}

/// Contorno en espacio de texto y anchura en unidades de glifo.
pub struct Glyph {
    pub path: PathData,
    pub width: f64,
}

enum Flow {
    Return,
    End,
    /// `seac`: asb, adx, ady, código base y código del acento.
    Seac([f64; 5]),
}

pub fn run(font: &Type1Font, gid: usize, matrix: Matrix) -> Result<Glyph, Error> {
    let mut machine = Machine::new(font, matrix, Point::new(0.0, 0.0));
    let flow = machine.interpret(font.charstring(gid)?, 0)?;
    if let Flow::Seac(args) = flow {
        machine.compose(args, matrix)?;
    }
    Ok(Glyph {
        path: machine.pen.finish(),
        width: machine.width,
    })
}

impl<'a> Machine<'a> {
    fn new(font: &'a Type1Font, matrix: Matrix, origin: Point) -> Self {
        Self {
            font,
            stack: Vec::new(),
            results: Vec::new(),
            pen: Pen::new(matrix),
            flex: None,
            side_bearing: Point::new(0.0, 0.0),
            origin,
            width: 0.0,
            steps: 0,
        }
    }

    fn compose(&mut self, seac: [f64; 5], matrix: Matrix) -> Result<(), Error> {
        let [asb, adx, ady, base, accent] = seac;
        let accent_origin = Point::new(self.side_bearing.x - asb + adx, ady);
        for (code, origin) in [(base, Point::new(0.0, 0.0)), (accent, accent_origin)] {
            let name = (0.0..256.0)
                .contains(&code)
                .then(|| standard_encoding(code as u8))
                .flatten();
            let gid = name.and_then(|n| self.font.gid_for_name(n.as_bytes()));
            let gid = gid.ok_or_else(|| invalid("seac sin su glifo"))?;
            let mut part = Machine::new(self.font, matrix, origin);
            if let Flow::Seac(_) = part.interpret(self.font.charstring(gid)?, 0)? {
                return Err(invalid("seac anidado"));
            }
            self.pen.append(&part.pen.finish());
        }
        Ok(())
    }

    fn interpret(&mut self, code: &'a [u8], depth: usize) -> Result<Flow, Error> {
        let mut pos = 0usize;
        while pos < code.len() {
            self.steps += 1;
            if self.steps > MAX_STEPS {
                return Err(invalid("charstring Type 1 demasiado largo"));
            }
            let op = code[pos];
            pos += 1;
            match op {
                32..=255 => pos = self.push_number(code, pos - 1)?,
                10 => match self.call(depth)? {
                    Flow::Return => {}
                    other => return Ok(other),
                },
                11 => return Ok(Flow::Return),
                14 => return Ok(Flow::End),
                12 => {
                    let second = u8_at(code, pos)?;
                    pos += 1;
                    if second == 6 {
                        return Ok(Flow::Seac(self.args()?));
                    }
                    self.escaped(second)?;
                }
                _ => self.draw(op)?,
            }
        }
        Ok(Flow::Return)
    }

    fn push(&mut self, value: f64) -> Result<(), Error> {
        if self.stack.len() >= MAX_STACK {
            return Err(invalid("pila Type 1 desbordada"));
        }
        self.stack.push(value);
        Ok(())
    }

    fn push_number(&mut self, code: &[u8], pos: usize) -> Result<usize, Error> {
        let b0 = i32::from(u8_at(code, pos)?);
        let (value, next) = match b0 {
            32..=246 => (b0 - 139, pos + 1),
            247..=250 => (
                (b0 - 247) * 256 + i32::from(u8_at(code, pos + 1)?) + 108,
                pos + 2,
            ),
            251..=254 => (
                -(b0 - 251) * 256 - i32::from(u8_at(code, pos + 1)?) - 108,
                pos + 2,
            ),
            _ => (be(code, pos + 1, 4)? as u32 as i32, pos + 5),
        };
        self.push(f64::from(value))?;
        Ok(next)
    }

    fn pop(&mut self) -> Result<f64, Error> {
        self.stack.pop().ok_or_else(|| invalid("pila Type 1 vacía"))
    }

    /// Los últimos `N` operandos; la pila queda vacía.
    fn args<const N: usize>(&mut self) -> Result<[f64; N], Error> {
        let args = self.stack.last_chunk().copied();
        self.stack.clear();
        args.ok_or_else(|| invalid("faltan operandos Type 1"))
    }

    fn call(&mut self, depth: usize) -> Result<Flow, Error> {
        if depth >= MAX_SUBR_DEPTH {
            return Err(invalid("subrutinas Type 1 demasiado anidadas"));
        }
        let index = self.pop()?;
        let font = self.font;
        let subr = (index >= 0.0)
            .then(|| font.subrs.get(index as usize))
            .flatten();
        let subr = subr.ok_or_else(|| invalid("subrutina Type 1 inexistente"))?;
        self.interpret(subr, depth + 1)
    }

    fn start(&mut self, sbx: f64, sby: f64, width: f64) {
        self.side_bearing = Point::new(sbx, sby);
        self.width = width;
        self.pen.move_to(self.origin.x + sbx, self.origin.y + sby);
    }

    /// Durante un flex, los `moveto` solo desplazan el punto actual.
    fn move_by(&mut self, dx: f64, dy: f64) {
        if self.flex.is_some() {
            (self.pen.x, self.pen.y) = (self.pen.x + dx, self.pen.y + dy);
        } else {
            self.pen.move_by(dx, dy);
        }
    }

    fn draw(&mut self, op: u8) -> Result<(), Error> {
        match op {
            13 => {
                let [sbx, width] = self.args()?;
                self.start(sbx, 0.0, width);
            }
            21 => {
                let [dx, dy] = self.args()?;
                self.move_by(dx, dy);
            }
            22 => {
                let [dx] = self.args()?;
                self.move_by(dx, 0.0);
            }
            4 => {
                let [dy] = self.args()?;
                self.move_by(0.0, dy);
            }
            5 => {
                let [dx, dy] = self.args()?;
                self.pen.line_by(dx, dy)?;
            }
            6 => {
                let [dx] = self.args()?;
                self.pen.line_by(dx, 0.0)?;
            }
            7 => {
                let [dy] = self.args()?;
                self.pen.line_by(0.0, dy)?;
            }
            8 => {
                let d = self.args()?;
                self.pen.curve_by(d)?;
            }
            30 => {
                let [dy1, dx2, dy2, dx3] = self.args()?;
                self.pen.curve_by([0.0, dy1, dx2, dy2, dx3, 0.0])?;
            }
            31 => {
                let [dx1, dx2, dy2, dy3] = self.args()?;
                self.pen.curve_by([dx1, 0.0, dx2, dy2, 0.0, dy3])?;
            }
            9 => {
                self.pen.close();
                self.stack.clear();
            }
            _ => self.stack.clear(),
        }
        Ok(())
    }

    fn escaped(&mut self, op: u8) -> Result<(), Error> {
        match op {
            7 => {
                let [sbx, sby, wx, _wy] = self.args()?;
                self.start(sbx, sby, wx);
            }
            12 => {
                let b = self.pop()?;
                let a = self.pop()?;
                self.push(a / b)?;
            }
            16 => self.other_subr()?,
            17 => {
                let value = self.results.pop().unwrap_or(0.0);
                self.push(value)?;
            }
            33 => {
                let [x, y] = self.args()?;
                (self.pen.x, self.pen.y) = (x, y);
            }
            _ => self.stack.clear(),
        }
        Ok(())
    }

    fn other_subr(&mut self) -> Result<(), Error> {
        let number = self.pop()? as i64;
        let count = self.pop()?.max(0.0) as usize;
        let start = self.stack.len().checked_sub(count);
        let start = start.ok_or_else(|| invalid("callothersubr sin argumentos"))?;
        let args = self.stack.split_off(start);
        match number {
            0 => self.end_flex(&args)?,
            1 => {
                // El contorno empieza antes de que el punto actual se mueva.
                self.pen.begin()?;
                self.flex = Some(Vec::new());
            }
            2 => {
                if let Some(points) = &mut self.flex {
                    if points.len() >= MAX_FLEX_POINTS {
                        return Err(invalid("flex con demasiados puntos"));
                    }
                    points.push(Point::new(self.pen.x, self.pen.y));
                }
            }
            // Sustitución de hints (3) y desconocidos: los argumentos pasan a
            // la pila de PostScript, de donde los saca `pop`.
            _ => self.results = args,
        }
        Ok(())
    }

    /// Los siete puntos son el de referencia y dos cúbicas.
    fn end_flex(&mut self, args: &[f64]) -> Result<(), Error> {
        let points = self.flex.take().unwrap_or_default();
        let [_, c1, c2, mid, c3, c4, end] = points[..] else {
            return Err(invalid("flex incompleto"));
        };
        let end_point = args.last_chunk::<2>().copied().unwrap_or([end.x, end.y]);
        // El contorno sigue desde donde estaba antes de los puntos del flex.
        self.pen.curve_to([c1.x, c1.y, c2.x, c2.y, mid.x, mid.y])?;
        self.pen.curve_to([c3.x, c3.y, c4.x, c4.y, end.x, end.y])?;
        // `pop pop setcurrentpoint` recupera x e y en este orden.
        self.results = vec![end_point[1], end_point[0]];
        Ok(())
    }
}
