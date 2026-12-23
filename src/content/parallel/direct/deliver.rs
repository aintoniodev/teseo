//! Entrega en orden de los bloques del intérprete directo.
//!
//! Lo que el directo no sabe hacer no tira lo ya dibujado si se puede cortar
//! antes: en un `q` o `BT` sin pila gráfica ni trazado abierto. Desde ahí el
//! contenido queda como «final», que dibuja el intérprete general encima.

use super::exec::{BlockOut, Cut, Fail, run_block};
use super::res::Resources;
use super::session::Session;
use super::{DirectEnd, take_scene};
use crate::content::parallel::OutputChunk;
use crate::content::parallel::render::{OpenPath, Phase, ScenePool, add_phase, count_redo};
use crate::content::state::GraphicsState;
use crate::geom::Rect;
use std::time::Instant;

/// Bytes de final como mucho: más allá, todo va por el camino general.
const MAX_TAIL: usize = 1 << 20;
/// Bytes de un bloque que se retienen como mucho a la espera del siguiente.
const MAX_CARRY: usize = 1 << 16;

/// Un bloque interpretado suponiendo el estado inicial, y sus series medidas.
pub(super) type Guess = (Result<BlockOut, Fail>, Vec<Option<Rect>>);

/// Lo que el directo deja para el intérprete general.
pub(crate) struct Tail {
    pub(crate) bytes: Vec<u8>,
    /// Estado gráfico donde empieza.
    pub(crate) state: GraphicsState,
    /// Nombre de la fuente vigente: el identificador del estado es el del
    /// directo y no vale fuera.
    pub(crate) font: Option<Vec<u8>>,
}

pub(super) struct Delivery<'a, 'd, F> {
    res: &'a Resources<'d>,
    pool: &'a ScenePool,
    on_chunk: F,
    session: Session,
    /// Resto del bloque anterior, desde su último punto de corte, cuando
    /// acabó dentro de un `q`: si el siguiente falla, se puede cortar ahí.
    carry: Vec<u8>,
    tail: Option<Vec<u8>>,
    /// Bytes ya entregados y mínimo para dejar un final.
    delivered: usize,
    tail_after: usize,
}

impl<'a, 'd, F: FnMut(OutputChunk, OpenPath<'_>) -> bool> Delivery<'a, 'd, F> {
    pub(super) fn new(
        res: &'a Resources<'d>,
        pool: &'a ScenePool,
        tail_after: usize,
        on_chunk: F,
    ) -> Self {
        Self {
            res,
            pool,
            on_chunk,
            session: Session::new(),
            carry: Vec::new(),
            tail: None,
            delivered: 0,
            tail_after,
        }
    }

    /// El bloque siguiente, con lo que salió de interpretarlo suponiendo el
    /// estado inicial, si se hizo.
    pub(super) fn block(&mut self, block: &[u8], guessed: Option<Guess>) -> DirectEnd {
        let (guessed, run_boxes) = match guessed {
            Some((result, boxes)) => (Some(result), boxes),
            None => (None, Vec::new()),
        };
        if let Some(tail) = &mut self.tail {
            if tail.len().saturating_add(block.len()) > MAX_TAIL {
                return DirectEnd::Unsupported;
            }
            tail.extend_from_slice(block);
            return DirectEnd::Completed;
        }
        if !self.carry.is_empty() {
            self.discard(guessed);
            let mut joined = std::mem::take(&mut self.carry);
            joined.extend_from_slice(block);
            return self.exact(&joined, Phase::Redo, false);
        }
        match guessed {
            Some(Ok(out)) if self.session.matches(&out) => {
                self.delivered += block.len();
                self.accept(out, false, run_boxes)
            }
            Some(other) => {
                self.discard(Some(other));
                self.exact(block, Phase::Redo, false)
            }
            None => self.exact(block, Phase::Interpret, false),
        }
    }

    /// Acaba el recorrido: entrega lo retenido y devuelve el final, si lo hay.
    pub(super) fn finish(mut self) -> (DirectEnd, Option<Tail>) {
        let carry = std::mem::take(&mut self.carry);
        if !carry.is_empty() {
            let end = self.exact(&carry, Phase::Redo, true);
            if end != DirectEnd::Completed {
                return (end, None);
            }
        }
        let tail = self.tail.take().map(|bytes| {
            let mut state = self.session.state.clone();
            let font = state.font.take().and_then(|id| self.res.font_name(id));
            Tail { bytes, state, font }
        });
        (DirectEnd::Completed, tail)
    }

    fn discard(&self, guessed: Option<Result<BlockOut, Fail>>) {
        if let Some(Ok(out)) = guessed {
            crate::content::parallel::render::return_scene(self.pool, out.scene);
        }
    }

    /// Interpreta con el estado real; `safe` recibe el último punto de corte.
    fn run(&self, block: &[u8], phase: Phase, safe: &mut Option<Cut>) -> Result<BlockOut, Fail> {
        let start = Instant::now();
        let exact = self.session.exact_start();
        let result = run_block(self.res, block, take_scene(self.pool), Some(&exact), safe);
        add_phase(phase, start);
        if let Phase::Redo = phase {
            count_redo();
        }
        result
    }

    fn exact(&mut self, block: &[u8], phase: Phase, last: bool) -> DirectEnd {
        let mut safe = None;
        match self.run(block, phase, &mut safe) {
            Ok(mut out) => match safe {
                Some(cut)
                    if !last && !out.saved.is_empty() && block.len() - cut.offset <= MAX_CARRY =>
                {
                    self.carry = block[cut.offset..].to_vec();
                    if cut.offset == 0 {
                        self.discard(Some(Ok(out)));
                        return DirectEnd::Completed;
                    }
                    out.truncate(cut);
                    self.delivered += cut.offset;
                    self.accept(out, true, Vec::new())
                }
                _ => {
                    self.delivered += block.len();
                    self.accept(out, true, Vec::new())
                }
            },
            Err(_) => match safe {
                Some(cut)
                    if block.len() - cut.offset <= MAX_TAIL
                        && self.delivered + cut.offset >= self.tail_after =>
                {
                    self.tail = Some(block[cut.offset..].to_vec());
                    self.prefix(&block[..cut.offset])
                }
                _ => DirectEnd::Unsupported,
            },
        }
    }

    /// Entrega el trozo anterior a un punto de corte.
    fn prefix(&mut self, block: &[u8]) -> DirectEnd {
        if block.is_empty() {
            return DirectEnd::Completed;
        }
        match self.run(block, Phase::Redo, &mut None) {
            Ok(out) => self.accept(out, true, Vec::new()),
            Err(_) => DirectEnd::Unsupported,
        }
    }

    /// `run_boxes` son las de la escena de `out`; vacío si no se midieron.
    fn accept(&mut self, out: BlockOut, exact: bool, run_boxes: Vec<Option<Rect>>) -> DirectEnd {
        let Ok((mut chunk, reset)) = self.session.accept(out, exact) else {
            return DirectEnd::Unsupported;
        };
        chunk.run_boxes = run_boxes;
        self.res.set_ctm_hint(self.session.state.ctm);
        let open = OpenPath {
            builder: &mut self.session.path,
            ctm: self.session.path_ctm,
            open: self.session.has_path,
            reset,
        };
        if (self.on_chunk)(chunk, open) {
            DirectEnd::Completed
        } else {
            DirectEnd::Stopped
        }
    }
}
