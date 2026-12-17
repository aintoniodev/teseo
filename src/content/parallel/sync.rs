//! Cortes deterministas del contenido: `sync_point` elige un final de
//! operador cerca de una frontera aproximada, fuera de `BT…ET` y con el menor
//! nivel relativo de `q/Q` de su ventana.

use crate::content::interp::is_known_operator;
use crate::content::lexer::{Lexer, TokenKind};

/// Ventana que se examina desde el principio de la línea de la frontera.
const LOOKAHEAD: u64 = 4 * 1024;
/// Contexto previo para conocer el anidamiento real de `BT/ET`.
const CONTEXT_BACK: u64 = 8 * 1024;
/// Intentos máximos de recolocar el inicio si el contexto empieza dentro de
/// una cadena o comentario que el léxico no puede recorrer.
const MAX_ATTEMPTS: usize = 8;

pub(crate) struct ChunkIndex<'a> {
    pub chunks: &'a [Vec<u8>],
    starts: Vec<u64>,
    pub total: u64,
}

impl<'a> ChunkIndex<'a> {
    pub fn new(chunks: &'a [Vec<u8>]) -> Self {
        let mut starts = Vec::with_capacity(chunks.len() + 1);
        let mut offset = 0u64;
        for data in chunks {
            starts.push(offset);
            offset += data.len() as u64;
        }
        starts.push(offset);
        Self {
            chunks,
            starts,
            total: offset,
        }
    }

    pub fn byte_at(&self, offset: u64) -> Option<u8> {
        if offset >= self.total {
            return None;
        }
        let idx = match self.starts.binary_search(&offset) {
            Ok(i) => i,
            Err(i) => i - 1,
        };
        let local = (offset - self.starts[idx]) as usize;
        self.chunks[idx].get(local).copied()
    }

    fn line_start(&self, offset: u64) -> u64 {
        let mut pos = offset.min(self.total);
        while pos > 0 {
            match self.byte_at(pos - 1) {
                Some(b'\n' | b'\r') => return pos,
                Some(_) => pos -= 1,
                None => return 0,
            }
        }
        0
    }

    fn next_line_start(&self, offset: u64) -> u64 {
        let mut pos = (offset + 1).min(self.total);
        while pos < self.total {
            match self.byte_at(pos - 1) {
                Some(b'\n' | b'\r') => return pos,
                _ => pos += 1,
            }
        }
        self.total
    }
}

struct ScanResult {
    cut: Option<u64>,
}

fn scan_attempt(
    index: &ChunkIndex<'_>,
    start: u64,
    line_start: u64,
    window_end: u64,
    approx: u64,
) -> Result<ScanResult, ()> {
    let chunks = index.chunks;
    let mut lex = Lexer::<true>::new_range(chunks, start, window_end);
    let mut q_depth: i64 = 0;
    let mut bt_depth: i64 = 0;
    let mut baseline: Option<i64> = None;
    let mut best: Option<(i64, u64, u64)> = None; // (nivel, distancia, corte)
    loop {
        let tok = match lex.next() {
            Ok(Some(tok)) => tok,
            Ok(None) => break,
            Err(_) => {
                if lex.boundary_bad() {
                    break;
                }
                return Err(());
            }
        };
        let TokenKind::Keyword(word) = tok.kind else {
            continue;
        };
        if matches!(word, b"true" | b"false" | b"null" | b"{" | b"}") {
            continue;
        }
        if tok.offset >= line_start && baseline.is_none() {
            baseline = Some(q_depth);
        }
        if word == b"BT" {
            bt_depth += 1;
        } else if word == b"ET" && bt_depth > 0 {
            bt_depth -= 1;
        }
        let is_operator = is_known_operator(word) || !matches!(word, b"BI" | b"BX" | b"EX");
        if !is_operator {
            continue;
        }
        if word == b"q" {
            q_depth += 1;
        } else if word == b"Q" {
            q_depth -= 1;
        }
        if (tok.offset) < line_start {
            continue;
        }
        if bt_depth != 0 {
            continue;
        }
        let end = lex.offset();
        if end == 0 || end >= index.total || end > window_end {
            continue;
        }
        let base = baseline.unwrap_or(0);
        let level = q_depth - base;
        let dist = end.abs_diff(approx);
        let better = match best {
            None => true,
            Some((best_level, best_dist, best_end)) => {
                level < best_level
                    || (level == best_level
                        && (dist < best_dist || (dist == best_dist && end < best_end)))
            }
        };
        if better {
            best = Some((level, dist, end));
        }
    }
    Ok(ScanResult {
        cut: best.map(|(_, _, end)| end),
    })
}

/// Devuelve el corte determinista más cercano a `approx` según la ventana de
/// la línea que lo contiene. `None` si no hay ningún final de operador válido.
pub(crate) fn sync_point(index: &ChunkIndex<'_>, approx: u64) -> Option<u64> {
    if index.total == 0 || approx >= index.total {
        return None;
    }
    let line_start = index.line_start(approx);
    let window_end = (line_start + LOOKAHEAD).min(index.total);
    let target = line_start.saturating_sub(CONTEXT_BACK);
    let mut start = index.line_start(target);
    let mut attempts = 0usize;
    loop {
        match scan_attempt(index, start, line_start, window_end, approx) {
            Ok(res) => {
                if res.cut.is_some() || start >= line_start || attempts + 1 >= MAX_ATTEMPTS {
                    return res.cut;
                }
                // Si no había candidatos y el contexto venía de más atrás pero
                // empezaba en un lugar incómodo, se reintenta desde la propia
                // línea de la frontera.
                start = line_start;
                attempts += 1;
            }
            Err(()) => {
                if attempts + 1 >= MAX_ATTEMPTS {
                    return None;
                }
                let next = index.next_line_start(start.max(line_start));
                if next >= window_end {
                    return None;
                }
                start = next;
                attempts += 1;
            }
        }
    }
}
