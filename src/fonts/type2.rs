//! Intérprete de charstrings Type 2 (Adobe TN 5177). Los hints se cuentan para
//! saltar las máscaras y se ignoran.

use super::bytes::{be, invalid, u8_at};
use super::cff::{CffFont, Index};
use super::pen::Pen;
use crate::error::Error;
use crate::geom::{Matrix, Point};
use crate::scene::PathData;

const MAX_STACK: usize = 513;
const MAX_SUBR_DEPTH: usize = 10;
/// Operadores y operandos máximos por glifo: corta las bombas de subrutinas.
const MAX_STEPS: usize = 1 << 19;

struct Machine<'a> {
    font: &'a CffFont,
    locals: Option<&'a Index>,
    stack: Vec<f64>,
    pen: Pen,
    stems: usize,
    width: Option<f64>,
    seen_width: bool,
    steps: usize,
    transient: [f64; 32],
    random: u32,
}

/// Resultado de un glifo: contorno en espacio de texto y anchura explícita en
/// unidades de glifo, relativa a `nominalWidthX`.
pub struct Glyph {
    pub path: PathData,
    pub width: Option<f64>,
}

pub fn run(font: &CffFont, gid: usize, matrix: Matrix) -> Result<Glyph, Error> {
    run_at(font, gid, matrix, Point::new(0.0, 0.0), 0)
}

fn run_at(
    font: &CffFont,
    gid: usize,
    matrix: Matrix,
    origin: Point,
    nesting: usize,
) -> Result<Glyph, Error> {
    let code = font.charstring(gid)?;
    let mut machine = Machine {
        font,
        locals: font.local_subrs(gid),
        stack: Vec::new(),
        pen: Pen::new(matrix),
        stems: 0,
        width: None,
        seen_width: false,
        steps: 0,
        transient: [0.0; 32],
        random: 1,
    };
    machine.pen.move_to(origin.x, origin.y);
    if let Some(accent) = machine.execute(code, 0)? {
        if nesting > 0 {
            return Err(invalid("seac anidado"));
        }
        machine.compose(accent, matrix, origin)?;
    }
    Ok(Glyph {
        path: machine.pen.finish(),
        width: machine.width,
    })
}

/// Fin de un charstring: seguir en la llamante o terminar el glifo, quizá con
/// los cuatro argumentos de `seac`.
enum Flow {
    Return,
    End(Option<[f64; 4]>),
}

impl<'a> Machine<'a> {
    fn execute(&mut self, code: &'a [u8], depth: usize) -> Result<Option<[f64; 4]>, Error> {
        match self.interpret(code, depth)? {
            Flow::Return => Ok(None),
            Flow::End(accent) => Ok(accent),
        }
    }

    fn interpret(&mut self, code: &'a [u8], depth: usize) -> Result<Flow, Error> {
        let mut pos = 0usize;
        while pos < code.len() {
            self.steps += 1;
            if self.steps > MAX_STEPS {
                return Err(invalid("charstring Type 2 demasiado largo"));
            }
            let op = code[pos];
            pos += 1;
            match op {
                28 | 32..=255 => pos = self.push_number(code, pos - 1)?,
                10 | 29 => {
                    if let Flow::End(accent) = self.call(op == 29, depth)? {
                        return Ok(Flow::End(accent));
                    }
                }
                11 => return Ok(Flow::Return),
                14 => return Ok(Flow::End(self.end_char())),
                1 | 3 | 18 | 23 => self.stem_hints(),
                19 | 20 => {
                    self.stem_hints();
                    pos += self.stems.div_ceil(8);
                }
                12 => {
                    let second = u8_at(code, pos)?;
                    pos += 1;
                    self.escaped(second)?;
                }
                _ => self.draw(op)?,
            }
        }
        Ok(Flow::Return)
    }

    fn push(&mut self, value: f64) -> Result<(), Error> {
        if self.stack.len() >= MAX_STACK {
            return Err(invalid("pila Type 2 desbordada"));
        }
        self.stack.push(value);
        Ok(())
    }

    fn push_number(&mut self, code: &[u8], pos: usize) -> Result<usize, Error> {
        let b0 = u8_at(code, pos)?;
        let (value, next) = match b0 {
            28 => (f64::from(be(code, pos + 1, 2)? as u16 as i16), pos + 3),
            32..=246 => (f64::from(b0) - 139.0, pos + 1),
            247..=250 => {
                let b1 = u8_at(code, pos + 1)?;
                let v = (i32::from(b0) - 247) * 256 + i32::from(b1) + 108;
                (f64::from(v), pos + 2)
            }
            251..=254 => {
                let b1 = u8_at(code, pos + 1)?;
                let v = -(i32::from(b0) - 251) * 256 - i32::from(b1) - 108;
                (f64::from(v), pos + 2)
            }
            _ => {
                let fixed = be(code, pos + 1, 4)? as u32 as i32;
                (f64::from(fixed) / 65536.0, pos + 5)
            }
        };
        self.push(value)?;
        Ok(next)
    }

    fn call(&mut self, global: bool, depth: usize) -> Result<Flow, Error> {
        if depth >= MAX_SUBR_DEPTH {
            return Err(invalid("subrutinas Type 2 demasiado anidadas"));
        }
        let subrs = if global {
            Some(&self.font.global_subrs)
        } else {
            self.locals
        };
        let subrs = subrs.ok_or_else(|| invalid("no hay subrutinas locales"))?;
        let bias: i64 = match subrs.len() {
            0..1240 => 107,
            1240..33900 => 1131,
            _ => 32768,
        };
        let number = self
            .stack
            .pop()
            .ok_or_else(|| invalid("pila Type 2 vacía"))?;
        let index = usize::try_from((number as i64).saturating_add(bias))
            .map_err(|_| invalid("subrutina Type 2 inexistente"))?;
        let code = self.font.subr(subrs, index)?;
        self.interpret(code, depth + 1)
    }

    /// El primer operador que vacía la pila puede llevar la anchura delante.
    fn take_width(&mut self, has_width: bool) {
        if !self.seen_width && has_width && !self.stack.is_empty() {
            self.width = Some(self.stack.remove(0));
        }
        self.seen_width = true;
    }

    fn stem_hints(&mut self) {
        self.take_width(self.stack.len() % 2 == 1);
        self.stems += self.stack.len() / 2;
        self.stack.clear();
    }

    fn end_char(&mut self) -> Option<[f64; 4]> {
        self.take_width(self.stack.len() == 1 || self.stack.len() == 5);
        match self.stack[..] {
            [.., adx, ady, base, accent] => Some([adx, ady, base, accent]),
            _ => None,
        }
    }

    /// `endchar` con cuatro argumentos: letra base más acento (como `seac`).
    fn compose(&mut self, seac: [f64; 4], matrix: Matrix, origin: Point) -> Result<(), Error> {
        let [adx, ady, base, accent] = seac;
        for (code, dx, dy) in [(base, 0.0, 0.0), (accent, adx, ady)] {
            let gid = self
                .font
                .gid_for_standard_code(code)
                .ok_or_else(|| invalid("seac sin su glifo"))?;
            let at = Point::new(origin.x + dx, origin.y + dy);
            let part = run_at(self.font, gid, matrix, at, 1)?;
            self.pen.append(&part.path);
        }
        Ok(())
    }

    fn draw(&mut self, op: u8) -> Result<(), Error> {
        let n = self.stack.len();
        match op {
            21 => self.take_width(n > 2),
            4 | 22 => self.take_width(n > 1),
            _ => {}
        }
        let args = std::mem::take(&mut self.stack);
        match op {
            21 => {
                let [dx, dy] = last(&args)?;
                self.pen.move_by(dx, dy);
            }
            22 => {
                let [dx] = last(&args)?;
                self.pen.move_by(dx, 0.0);
            }
            4 => {
                let [dy] = last(&args)?;
                self.pen.move_by(0.0, dy);
            }
            5 => self.lines(&args)?,
            6 | 7 => self.alternating_lines(&args, op == 6)?,
            8 => self.curves(&args)?,
            24 => {
                let split = args.len().saturating_sub(2);
                self.curves(&args[..split])?;
                self.lines(&args[split..])?;
            }
            25 => {
                let split = args.len().saturating_sub(6);
                self.lines(&args[..split])?;
                self.curves(&args[split..])?;
            }
            26 | 27 => self.straight_curves(&args, op == 27)?,
            30 | 31 => self.bent_curves(&args, op == 31)?,
            _ => {}
        }
        Ok(())
    }

    fn lines(&mut self, args: &[f64]) -> Result<(), Error> {
        for &[dx, dy] in args.as_chunks::<2>().0 {
            self.pen.line_by(dx, dy)?;
        }
        Ok(())
    }

    fn alternating_lines(&mut self, args: &[f64], mut horizontal: bool) -> Result<(), Error> {
        for &d in args {
            let (dx, dy) = if horizontal { (d, 0.0) } else { (0.0, d) };
            self.pen.line_by(dx, dy)?;
            horizontal = !horizontal;
        }
        Ok(())
    }

    fn curves(&mut self, args: &[f64]) -> Result<(), Error> {
        for &p in args.as_chunks::<6>().0 {
            self.pen.curve_by(p)?;
        }
        Ok(())
    }

    /// `vvcurveto` y `hhcurveto`.
    fn straight_curves(&mut self, args: &[f64], horizontal: bool) -> Result<(), Error> {
        let odd = args.len() % 4;
        let mut extra = if odd == 1 { args[0] } else { 0.0 };
        for p in args[odd.min(args.len())..].as_chunks::<4>().0 {
            let d = if horizontal {
                [p[0], extra, p[1], p[2], p[3], 0.0]
            } else {
                [extra, p[0], p[1], p[2], 0.0, p[3]]
            };
            self.pen.curve_by(d)?;
            extra = 0.0;
        }
        Ok(())
    }

    /// `vhcurveto` y `hvcurveto`: la tangente alterna entre ejes.
    fn bent_curves(&mut self, args: &[f64], mut horizontal: bool) -> Result<(), Error> {
        let mut i = 0;
        while i + 4 <= args.len() {
            let tail = if args.len() - i == 5 {
                args[i + 4]
            } else {
                0.0
            };
            let p = &args[i..i + 4];
            let d = if horizontal {
                [p[0], 0.0, p[1], p[2], tail, p[3]]
            } else {
                [0.0, p[0], p[1], p[2], p[3], tail]
            };
            self.pen.curve_by(d)?;
            horizontal = !horizontal;
            i += 4;
        }
        Ok(())
    }

    fn pop(&mut self) -> Result<f64, Error> {
        self.stack.pop().ok_or_else(|| invalid("pila Type 2 vacía"))
    }

    fn escaped(&mut self, op: u8) -> Result<(), Error> {
        match op {
            34..=37 => {
                let args = std::mem::take(&mut self.stack);
                self.flex(op, &args)
            }
            5 | 9 | 14 | 26 => {
                let a = self.pop()?;
                self.push(match op {
                    5 => f64::from(a == 0.0),
                    9 => a.abs(),
                    14 => -a,
                    _ => a.max(0.0).sqrt(),
                })
            }
            3 | 4 | 10 | 11 | 12 | 15 | 24 => {
                let b = self.pop()?;
                let a = self.pop()?;
                self.push(match op {
                    3 => f64::from(a != 0.0 && b != 0.0),
                    4 => f64::from(a != 0.0 || b != 0.0),
                    10 => a + b,
                    11 => a - b,
                    12 => a / b,
                    15 => f64::from(a == b),
                    _ => a * b,
                })
            }
            _ => self.stack_operator(op),
        }
    }

    fn stack_operator(&mut self, op: u8) -> Result<(), Error> {
        match op {
            18 => self.pop().map(drop),
            20 => {
                let i = self.pop()?;
                let v = self.pop()?;
                let slot = self.transient.get_mut(i as usize);
                *slot.ok_or_else(|| invalid("put fuera de rango"))? = v;
                Ok(())
            }
            21 => {
                let i = self.pop()?;
                let v = self.transient.get(i as usize).copied();
                self.push(v.ok_or_else(|| invalid("get fuera de rango"))?)
            }
            22 => {
                let (v2, v1) = (self.pop()?, self.pop()?);
                let (s2, s1) = (self.pop()?, self.pop()?);
                self.push(if v1 <= v2 { s1 } else { s2 })
            }
            23 => {
                self.random = self.random.wrapping_mul(1_664_525).wrapping_add(1);
                self.push((f64::from(self.random >> 16) + 1.0) / 65536.0)
            }
            27 => {
                let a = self.pop()?;
                self.push(a)?;
                self.push(a)
            }
            28 => {
                let (b, a) = (self.pop()?, self.pop()?);
                self.push(b)?;
                self.push(a)
            }
            29 => {
                let i = self.pop()?.max(0.0) as usize;
                let len = self.stack.len();
                let pos = len.checked_sub(i.saturating_add(1));
                let v = pos.and_then(|p| self.stack.get(p)).copied();
                self.push(v.ok_or_else(|| invalid("index fuera de rango"))?)
            }
            30 => self.roll(),
            _ => {
                self.stack.clear();
                Ok(())
            }
        }
    }

    fn roll(&mut self) -> Result<(), Error> {
        let j = self.pop()? as i64;
        let n = self.pop()?.max(0.0) as usize;
        let start = self.stack.len().checked_sub(n);
        let start = start.ok_or_else(|| invalid("roll fuera de rango"))?;
        if n > 0 {
            let shift = j.rem_euclid(n as i64) as usize;
            self.stack[start..].rotate_right(shift);
        }
        Ok(())
    }

    /// Los cuatro flex son siempre dos cúbicas.
    fn flex(&mut self, op: u8, a: &[f64]) -> Result<(), Error> {
        let (first, second) = match op {
            35 => {
                let p: [f64; 12] = head(a)?;
                (
                    [p[0], p[1], p[2], p[3], p[4], p[5]],
                    [p[6], p[7], p[8], p[9], p[10], p[11]],
                )
            }
            34 => {
                let p: [f64; 7] = head(a)?;
                (
                    [p[0], 0.0, p[1], p[2], p[3], 0.0],
                    [p[4], 0.0, p[5], -p[2], p[6], 0.0],
                )
            }
            36 => {
                let p: [f64; 9] = head(a)?;
                (
                    [p[0], p[1], p[2], p[3], p[4], 0.0],
                    [p[5], 0.0, p[6], p[7], p[8], -(p[1] + p[3] + p[7])],
                )
            }
            _ => {
                let p: [f64; 11] = head(a)?;
                let dx = p[0] + p[2] + p[4] + p[6] + p[8];
                let dy = p[1] + p[3] + p[5] + p[7] + p[9];
                let (x6, y6) = if dx.abs() > dy.abs() {
                    (p[10], -dy)
                } else {
                    (-dx, p[10])
                };
                (
                    [p[0], p[1], p[2], p[3], p[4], p[5]],
                    [p[6], p[7], p[8], p[9], x6, y6],
                )
            }
        };
        self.pen.curve_by(first)?;
        self.pen.curve_by(second)
    }
}

fn head<const N: usize>(args: &[f64]) -> Result<[f64; N], Error> {
    args.first_chunk()
        .copied()
        .ok_or_else(|| invalid("faltan operandos Type 2"))
}

fn last<const N: usize>(args: &[f64]) -> Result<[f64; N], Error> {
    args.last_chunk()
        .copied()
        .ok_or_else(|| invalid("faltan operandos Type 2"))
}
