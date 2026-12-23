//! Funciones de tipo 4 preparadas para evaluar muchos puntos.
//!
//! `Function::batch` compila el programa una vez y `BatchFunction::eval_points`
//! lo ejecuta en bloques de carriles. El resultado coincide bit a bit con
//! `Function::eval`; los puntos con operaciones dudosas (no finitas, errores,
//! desbordamiento de entero o tipos que dependen de los datos) se recalculan
//! con `Function::eval`.

pub(super) mod compile;
mod eval;
mod iterate;
#[cfg(test)]
mod iterate_tests;
mod kernels;
#[cfg(test)]
mod tests;
mod trap;
mod trap_cycle;
#[cfg(test)]
mod trap_tests;

use crate::function::Function;
use crate::function::rounds::Rounds;
use crate::function::straight::{MAX_TAIL, Straight};

use compile::Compiled;
pub(crate) use compile::MandelbrotPlan;
use eval::scalar_point;

/// Función preparada para evaluar muchos puntos. Da lo mismo que
/// `Function::eval`, bit a bit.
pub struct BatchFunction {
    function: Function,
    compiled: Option<Compiled>,
    /// Rondas modulares reconocidas: entonces no hace falta compilar.
    rounds: Option<Rounds>,
    /// Programa largo de enteros, sin rondas que aprovechar.
    straight: Option<Straight>,
    fast_trig: bool,
}

#[cfg(test)]
thread_local! {
    /// Puntos evaluados por `eval_flat` en este hilo.
    pub(crate) static EVALUATED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl Function {
    /// Prepara esta función para evaluar muchos puntos por lotes.
    pub fn batch(&self) -> BatchFunction {
        self.prepare_batch(false)
    }

    /// Como `batch`, con seno y coseno vectoriales de precisión cercana a libm.
    pub fn batch_fast(&self) -> BatchFunction {
        self.prepare_batch(true)
    }

    fn prepare_batch(&self, fast_trig: bool) -> BatchFunction {
        let mut rounds = Rounds::recognize(self);
        // Unas rondas con un resto largo lo harían punto a punto.
        let straight = match &rounds {
            Some(found) if found.tail_len() <= MAX_TAIL => None,
            _ => Straight::recognize(self),
        };
        if straight.is_some() {
            rounds = None;
        }
        let compiled = match (&rounds, &straight) {
            (None, None) => compile::compile(self, compile::Options::default()).ok(),
            _ => None,
        };
        BatchFunction {
            function: self.clone(),
            compiled,
            rounds,
            straight,
            fast_trig,
        }
    }
}

#[cfg(test)]
fn batch_with(function: &Function, options: compile::Options) -> BatchFunction {
    BatchFunction {
        function: function.clone(),
        compiled: compile::compile(function, options).ok(),
        rounds: None,
        straight: None,
        fast_trig: false,
    }
}

impl BatchFunction {
    /// Número de entradas de la función.
    pub(crate) fn input_count(&self) -> usize {
        self.function.inputs()
    }

    /// La función cifra las coordenadas enteras (`Rounds`, `Straight`): cada
    /// celda del dominio tiene su color y no se parece a la de al lado.
    pub(crate) fn is_cell_cipher(&self) -> bool {
        self.rounds.is_some() || self.straight.is_some()
    }

    /// Iteración de escape de muchas vueltas: se muestrea una vez por píxel.
    pub(crate) fn is_escape_iteration(&self) -> bool {
        self.compiled
            .as_ref()
            .is_some_and(Compiled::is_escape_iteration)
    }

    /// Cada punto cuesta miles de veces más que en una función corriente:
    /// quien reparte el trabajo debe hacerlo en trozos pequeños.
    pub(crate) fn is_costly(&self) -> bool {
        self.is_cell_cipher() || self.compiled.as_ref().is_some_and(Compiled::is_costly)
    }

    /// Celdas de la tabla que conviene calcular de antemano, en una página de
    /// `pixels` píxeles donde se van a pedir `samples` puntos de la función.
    pub(crate) fn table_cells(&self, samples: usize, pixels: usize) -> Option<usize> {
        match (&self.rounds, &self.straight) {
            (Some(rounds), _) => rounds.wanted(pixels),
            (_, Some(straight)) => straight.wanted(samples),
            _ => None,
        }
    }

    /// Si `other` calcula lo mismo celda a celda, comparte su tabla.
    pub(crate) fn share_table(&mut self, other: &Self) -> bool {
        match (
            &mut self.rounds,
            &mut self.straight,
            &other.rounds,
            &other.straight,
        ) {
            (Some(mine), _, Some(theirs), _) => mine.share(theirs),
            (_, Some(mine), _, Some(theirs)) => mine.share(theirs),
            _ => false,
        }
    }

    /// Calcula la tabla que pidió [`Self::table_cells`].
    pub(crate) fn fill_table(&self, pixels: usize, threads: usize) {
        if let Some(rounds) = &self.rounds {
            rounds.precompute(pixels, threads);
        }
        if let Some(straight) = &self.straight {
            straight.fill(threads);
        }
    }

    /// Si ya están calculadas todas sus celdas.
    #[cfg(test)]
    pub(crate) fn has_table(&self) -> bool {
        self.rounds.as_ref().is_some_and(Rounds::has_table)
            || self.straight.as_ref().is_some_and(Straight::has_table)
    }

    /// Por dónde se calcula.
    #[cfg(test)]
    pub(crate) fn path(&self) -> &'static str {
        match (&self.rounds, &self.straight, &self.compiled) {
            (Some(_), ..) => "rondas",
            (_, Some(_), _) => "recto",
            (.., Some(_)) => "compilado",
            _ => "escalar",
        }
    }

    /// Parámetros si la función entera es el Mandelbrot reconocido del oráculo.
    pub(crate) fn mandelbrot_plan(&self) -> Option<&MandelbrotPlan> {
        self.compiled.as_ref()?.mandelbrot.as_ref()
    }

    /// Evalúa la función en cada punto; `None` en los puntos donde `eval`
    /// daría error.
    ///
    /// El resultado es el de las tres primeras salidas (el resto no se
    /// devuelve), convertidas a `f32` como hace `Shading::color_at`.
    pub fn eval_points(&self, inputs: &[&[f64]], out: &mut [Option<[f32; 3]>]) {
        assert_eq!(
            inputs.len(),
            out.len(),
            "eval_points necesita un resultado por punto"
        );
        let stride = self.input_count();
        let n = inputs.len();
        let mut flat = vec![0.0f64; n * stride];
        for (i, input) in inputs.iter().enumerate() {
            if input.len() < stride {
                // `eval` devolvería error por tamaño; NaN fuerza el mismo None
                // también en los caminos escalares de respaldo.
                for j in 0..stride {
                    flat[i * stride + j] = f64::NAN;
                }
            } else {
                flat[i * stride..(i + 1) * stride].copy_from_slice(&input[..stride]);
            }
        }
        self.eval_flat_inner(&flat, out);
    }

    /// Evalúa una lista plana de coordenadas (stride = entradas de la función).
    pub(crate) fn eval_flat(&self, flat: &[f64], out: &mut [Option<[f32; 3]>]) {
        #[cfg(test)]
        EVALUATED.with(|n| n.set(n.get() + out.len()));
        let stride = self.input_count();
        assert!(
            flat.len() >= out.len() * stride,
            "faltan coordenadas para los puntos"
        );
        self.eval_flat_inner(&flat[..out.len() * stride], out);
    }

    fn eval_flat_inner(&self, flat: &[f64], out: &mut [Option<[f32; 3]>]) {
        if let Some(rounds) = &self.rounds {
            rounds.eval_flat(flat, out);
            return;
        }
        if let Some(straight) = &self.straight {
            straight.eval_flat(flat, out);
            return;
        }
        if let Some(compiled) = &self.compiled {
            eval::eval_compiled(compiled, &self.function, flat, out, self.fast_trig);
            return;
        }
        let stride = self.input_count();
        let mut scratch = vec![0.0f64; self.function.outputs()];
        for (i, slot) in out.iter_mut().enumerate() {
            let inp = &flat[i * stride..(i + 1) * stride];
            *slot = scalar_point(&self.function, inp, &mut scratch);
        }
    }
}
