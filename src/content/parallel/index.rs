//! Índice estructural de un flujo de contenido: una pasada que localiza los
//! operadores de nivel superior fuera de cadenas, arrays, diccionarios y
//! comentarios. Los finales de operador son bordes seguros para cortar el
//! flujo entre trozos.

/// Posición de un operador de nivel superior: inicio y fin en bytes globales.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OperatorSpan {
    pub start: u64,
    pub end: u64,
}

/// Índice de operadores de un contenido formado por varios flujos.
pub(crate) struct StructuralIndex {
    pub operators: Vec<OperatorSpan>,
    pub total: u64,
}

fn is_white(b: u8) -> bool {
    matches!(b, 0x00 | 0x09 | 0x0a | 0x0c | 0x0d | 0x20)
}

fn is_delimiter(b: u8) -> bool {
    matches!(
        b,
        b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
    )
}

fn is_keyword_literal(word: &[u8]) -> bool {
    matches!(word, b"true" | b"false" | b"null")
}

struct ScanState {
    array_depth: usize,
    dict_depth: usize,
}

impl StructuralIndex {
    pub fn new(chunks: &[Vec<u8>]) -> Self {
        let mut operators = Vec::new();
        let mut base = 0u64;
        let mut state = ScanState {
            array_depth: 0,
            dict_depth: 0,
        };
        for data in chunks {
            scan_chunk(data, base, &mut state, &mut operators);
            base += data.len() as u64;
        }
        Self {
            operators,
            total: base,
        }
    }

    /// Cortes seguros cerca de múltiplos de `step`, sin repetir y dentro del
    /// flujo. Si no hay operadores suficientes devuelve solo los extremos.
    pub fn cut_points(&self, step: u64) -> Vec<u64> {
        let step = step.max(1);
        let mut bounds = vec![0u64];
        let mut approx = step;
        let mut op_index = 0usize;
        while approx < self.total {
            while op_index < self.operators.len() && self.operators[op_index].end < approx {
                op_index += 1;
            }
            // Elige el final de operador más cercano a `approx`.
            let mut best: Option<u64> = None;
            for span in self.operators.iter().skip(op_index).take(2) {
                let end = span.end;
                if end <= *bounds.last().unwrap() || end >= self.total {
                    continue;
                }
                best = Some(match best {
                    None => end,
                    Some(prev) => {
                        if end.abs_diff(approx) < prev.abs_diff(approx) {
                            end
                        } else {
                            prev
                        }
                    }
                });
            }
            if let Some(cut) = best {
                bounds.push(cut);
            }
            approx = approx.saturating_add(step);
        }
        if self.total > *bounds.last().unwrap() {
            bounds.push(self.total);
        }
        bounds
    }

    /// Construye los rangos a partir de los cortes.
    pub fn ranges(&self, step: u64) -> Vec<(u64, u64)> {
        self.cut_points(step)
            .windows(2)
            .map(|w| (w[0], w[1]))
            .collect()
    }
}

fn scan_chunk(data: &[u8], base: u64, state: &mut ScanState, operators: &mut Vec<OperatorSpan>) {
    let len = data.len();
    let mut i = 0usize;
    let mut in_literal_depth = 0usize;
    let mut in_comment = false;
    let mut in_hex = false;
    while i < len {
        let b = data[i];
        if in_comment {
            i += 1;
            if matches!(b, b'\r' | b'\n') {
                in_comment = false;
            }
            continue;
        }
        if in_literal_depth > 0 {
            if b == b'\\' {
                i = (i + 2).min(len);
            } else {
                if b == b'(' {
                    in_literal_depth += 1;
                } else if b == b')' {
                    in_literal_depth -= 1;
                }
                i += 1;
            }
            continue;
        }
        if in_hex {
            i += 1;
            if b == b'>' {
                in_hex = false;
            }
            continue;
        }
        if is_white(b) {
            i += 1;
            continue;
        }
        match b {
            b'%' => {
                in_comment = true;
                i += 1;
            }
            b'(' => {
                in_literal_depth = 1;
                i += 1;
            }
            b'<' => {
                if i + 1 < len && data[i + 1] == b'<' {
                    state.dict_depth += 1;
                    i += 2;
                } else {
                    in_hex = true;
                    i += 1;
                }
            }
            b'>' => {
                if i + 1 < len && data[i + 1] == b'>' {
                    state.dict_depth = state.dict_depth.saturating_sub(1);
                    i += 2;
                } else {
                    i += 1;
                }
            }
            b'[' => {
                state.array_depth += 1;
                i += 1;
            }
            b']' => {
                state.array_depth = state.array_depth.saturating_sub(1);
                i += 1;
            }
            b'{' | b'}' => {
                i += 1;
            }
            b')' => {
                i += 1;
            }
            b'/' => {
                i += 1;
                while i < len && !is_white(data[i]) && !is_delimiter(data[i]) {
                    i += 1;
                }
            }
            _ => {
                let start = i;
                while i < len && !is_white(data[i]) && !is_delimiter(data[i]) {
                    i += 1;
                }
                let word = &data[start..i];
                if state.array_depth == 0
                    && state.dict_depth == 0
                    && !is_keyword_literal(word)
                    && !(word.len() == 1 && matches!(word[0], b'{' | b'}'))
                {
                    // Los números son operandos, no operadores: un número no
                    // tiene letras ni signos de operador PDF salvo signo/dígito.
                    let first = word[0];
                    let numeric_start =
                        first.is_ascii_digit() || matches!(first, b'+' | b'-' | b'.');
                    if !numeric_start {
                        operators.push(OperatorSpan {
                            start: base + start as u64,
                            end: base + i as u64,
                        });
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_skips_strings_comments_arrays_and_dicts() {
        let content = b"q 1 0 0 1 0 0 cm % re dentro de comentario\n(hola (re) \\) cm) Tj [(a) -20 (f)] TJ <</K (f)>> BDC /Name Do Q";
        let index = StructuralIndex::new(&[content.to_vec()]);
        let words: Vec<&[u8]> = index
            .operators
            .iter()
            .map(|s| &content[s.start as usize..s.end as usize])
            .collect();
        assert_eq!(
            words,
            vec![
                &b"q"[..],
                &b"cm"[..],
                &b"Tj"[..],
                &b"TJ"[..],
                &b"BDC"[..],
                &b"Do"[..],
                &b"Q"[..]
            ]
        );
    }

    #[test]
    fn cut_points_are_operator_ends() {
        let content = b"q 1 0 0 1 0 0 cm 0 0 10 10 re f Q";
        let index = StructuralIndex::new(&[content.to_vec()]);
        let ends: Vec<u64> = index.operators.iter().map(|o| o.end).collect();
        for cut in index.cut_points(4) {
            if cut > 0 && cut < content.len() as u64 {
                assert!(ends.contains(&cut), "corte {cut} no es fin de operador");
            }
        }
    }

    #[test]
    fn chunks_preserve_operator_offsets() {
        let chunks = vec![b"q 1 0 ".to_vec(), b"0 1 0 0 cm 0 0 1 1 re f Q".to_vec()];
        let index = StructuralIndex::new(&chunks);
        let all: Vec<u8> = chunks.concat();
        let words: Vec<&[u8]> = index
            .operators
            .iter()
            .map(|s| &all[s.start as usize..s.end as usize])
            .collect();
        assert_eq!(
            words,
            vec![&b"q"[..], &b"cm"[..], &b"re"[..], &b"f"[..], &b"Q"[..]]
        );
    }
}
