//! Programas tipo 4 largos, rectos y de enteros: el color solo depende de la
//! celda entera de cada entrada, así que se calcula una vez por celda, de
//! [`exec::LANES`] en [`exec::LANES`].
//!
//! Vale cualquier forma que empiece truncando las coordenadas. El tramo de
//! enteros se compila ([`compile`]); lo que venga detrás del primer operador
//! que no lo es se ejecuta con el intérprete, celda a celda.

use super::{Function, FunctionKind, Instr, STACK_CAP, Value, finish_type4, run_code};
use crate::sys;
use compile::{Compiler, Slot};
use exec::{Ins, LANES, Lanes};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

mod compile;
mod exec;
#[cfg(test)]
mod tests;

/// Con programas más cortos el camino general ya es rápido.
const MIN_INSTRUCTIONS: usize = 2000;
/// Instrucciones que puede tener el resto, que va celda a celda.
pub(super) const MAX_TAIL: usize = 2000;
/// Con más celdas la tabla de colores ocupa demasiado.
const MAX_CELLS: usize = 1 << 22;
/// Celdas recientes en las que se busca la de un punto.
const LOOKBACK: usize = 8;

type Color = Option<[f32; 3]>;

/// Colores de todas las celdas, por filas de la primera entrada.
struct Table {
    low: [i32; 2],
    width: usize,
    colors: Vec<Color>,
}

pub(crate) struct Straight {
    code: Arc<[Ins]>,
    registers: usize,
    /// La pila con la que empieza el resto.
    exit: Vec<Slot>,
    tail: Arc<[Instr]>,
    domain: [(f64, f64); 2],
    range: Vec<(f64, f64)>,
    /// Compartida entre los sombreados con la misma función.
    table: Arc<OnceLock<Table>>,
}

impl Straight {
    /// `None` si el programa debe seguir otro camino.
    pub(crate) fn recognize(function: &Function) -> Option<Self> {
        let FunctionKind::Type4 {
            program,
            inputs: 2,
            outputs: 3,
            domain,
            range,
        } = &function.kind
        else {
            return None;
        };
        let domain = [domain[0], domain[1]];
        if domain
            .iter()
            .any(|&(lo, hi)| lo < 0.0 || hi >= i32::MAX as f64)
        {
            return None;
        }
        let segments = 0..program.segment_count();
        let length: usize = segments.clone().map(|i| program.segment(i).len()).sum();
        if length < MIN_INSTRUCTIONS {
            return None;
        }
        let code = program.flat_range(segments);
        let end = code
            .iter()
            .position(|&i| !Compiler::knows(i))
            .unwrap_or(code.len());
        let tail = &code[end..];
        let jumps = |i: &Instr| matches!(i, Instr::Jump(_) | Instr::JumpIfFalse(_));
        if end < MIN_INSTRUCTIONS || tail.len() > MAX_TAIL || tail.iter().any(jumps) {
            return None;
        }
        let mut compiler = Compiler::new(domain.map(|(lo, hi)| (lo as i64, hi as i64)));
        for &instr in &code[..end] {
            compiler.step(instr)?;
        }
        let exit = compiler.stack.clone();
        if exit
            .iter()
            .any(|s| matches!(s, Slot::Input(_) | Slot::Whole(_)))
        {
            return None;
        }
        Some(Self {
            registers: compiler.registers(),
            code: compiler.code.into(),
            exit,
            tail: tail.into(),
            domain,
            range: range.clone(),
            table: Arc::default(),
        })
    }

    /// Color de las celdas `(first[i], second[i])`, hasta [`LANES`].
    fn cells(&self, registers: &mut [Lanes], cells: &[Lanes; 2], out: &mut [Color]) {
        registers[..2].copy_from_slice(cells);
        exec::run(&self.code, registers);
        let mut stack = [Value::Int(0); STACK_CAP];
        for (lane, color) in out.iter_mut().enumerate() {
            *color = self.finish(registers, lane, &mut stack);
        }
    }

    fn finish(&self, registers: &[Lanes], lane: usize, stack: &mut [Value; STACK_CAP]) -> Color {
        for (value, slot) in stack.iter_mut().zip(&self.exit) {
            *value = Value::Int(match *slot {
                Slot::Reg(r, ..) => registers[usize::from(r)][lane],
                Slot::Const(v) => v,
                Slot::Input(_) | Slot::Whole(_) => return None,
            });
        }
        let mut sp = self.exit.len();
        run_code(&self.tail, stack, &mut sp).ok()?;
        let mut output = [0.0f64; 3];
        finish_type4(stack, sp, 3, &self.range, &mut output).ok()?;
        Some(output.map(|v| v as f32))
    }

    fn cell(&self, input: usize, value: f64) -> i32 {
        let (lo, hi) = self.domain[input];
        value.clamp(lo, hi) as i32
    }

    /// Color de cada punto de `flat` (dos coordenadas por punto).
    pub(crate) fn eval_flat(&self, flat: &[f64], out: &mut [Color]) {
        let points = flat.as_chunks::<2>().0;
        if let Some(table) = self.table.get() {
            for (slot, point) in out.iter_mut().zip(points) {
                *slot = if point.iter().any(|v| v.is_nan()) {
                    None
                } else {
                    let column = (self.cell(0, point[0]) - table.low[0]) as usize;
                    let row = (self.cell(1, point[1]) - table.low[1]) as usize;
                    table.colors[row * table.width + column]
                };
            }
            return;
        }
        let mut registers = vec![[0; LANES]; self.registers];
        for (points, slots) in points.chunks(LANES).zip(out.chunks_mut(LANES)) {
            self.block(&mut registers, points, slots);
        }
    }

    /// Hasta [`LANES`] puntos, calculando una vez las celdas repetidas.
    fn block(&self, registers: &mut [Lanes], points: &[[f64; 2]], out: &mut [Color]) {
        let mut cells = [[0; LANES]; 2];
        let mut cell_of = [LANES; LANES];
        let mut count = 0usize;
        for (slot, point) in cell_of.iter_mut().zip(points) {
            if point.iter().any(|v| v.is_nan()) {
                continue;
            }
            let pair = [self.cell(0, point[0]), self.cell(1, point[1])];
            let seen = (count.saturating_sub(LOOKBACK)..count)
                .rfind(|&c| [cells[0][c], cells[1][c]] == pair);
            *slot = seen.unwrap_or_else(|| {
                [cells[0][count], cells[1][count]] = pair;
                count += 1;
                count - 1
            });
        }
        let mut colors = [None; LANES];
        self.cells(registers, &cells, &mut colors[..count]);
        for (slot, &cell) in out.iter_mut().zip(&cell_of) {
            *slot = colors.get(cell).copied().flatten();
        }
    }

    #[cfg(test)]
    pub(crate) fn has_table(&self) -> bool {
        self.table.get().is_some()
    }

    fn span(&self, input: usize) -> (i32, usize) {
        let (lo, hi) = self.domain[input];
        (lo as i32, (hi as i32 - lo as i32) as usize + 1)
    }

    /// Celdas de la tabla, si sale más barata que calcular las de `samples`
    /// puntos que se van a pintar.
    pub(crate) fn wanted(&self, samples: usize) -> Option<usize> {
        let cells = self.span(0).1.saturating_mul(self.span(1).1);
        (cells <= MAX_CELLS.min(samples)).then_some(cells)
    }

    /// Si `other` calcula lo mismo, pasa a usar su programa y su tabla.
    pub(crate) fn share(&mut self, other: &Self) -> bool {
        let same = self.domain == other.domain
            && self.range == other.range
            && self.exit == other.exit
            && self.tail == other.tail
            && self.code == other.code;
        if same {
            self.code = Arc::clone(&other.code);
            self.table = Arc::clone(&other.table);
        }
        same
    }

    /// Calcula todas las celdas, repartidas entre `threads` hilos.
    pub(crate) fn fill(&self, threads: usize) {
        let ((low_a, width), (low_b, height)) = (self.span(0), self.span(1));
        let cells = width * height;
        self.table.get_or_init(|| {
            let mut colors = vec![None; cells];
            {
                let queue = Mutex::new(colors.chunks_mut(LANES).enumerate());
                let job = |_: usize| {
                    let mut registers = vec![[0; LANES]; self.registers];
                    loop {
                        let next = queue.lock().unwrap_or_else(PoisonError::into_inner).next();
                        let Some((block, out)) = next else {
                            return;
                        };
                        let at = |lane: usize| block * LANES + lane;
                        let pair = [
                            std::array::from_fn(|i| low_a + (at(i) % width) as i32),
                            std::array::from_fn(|i| low_b + (at(i) / width) as i32),
                        ];
                        self.cells(&mut registers, &pair, out);
                    }
                };
                sys::threads::scoped(
                    threads.saturating_sub(1),
                    sys::threads::Latecomers::Revoke,
                    &job,
                    || job(0),
                );
            }
            Table {
                low: [low_a, low_b],
                width,
                colors,
            }
        });
    }
}
