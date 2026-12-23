//! Los cortes conocidos de una función de una entrada: donde cambia de trozo
//! (tipo 3) o de par de muestras (tipo 0). Entre dos cortes seguidos las
//! funciones de tipo 2 y 0 son monótonas, así que probar en ellos basta para
//! saber si una recta sirve.

use super::extended::Extended;
use super::{Function, FunctionKind};

/// Lo que se sabe de la forma de una función en un intervalo.
pub(crate) struct Cuts {
    /// Entradas donde puede cambiar de forma, sin orden.
    pub(crate) at: Vec<f64>,
    /// Hay programas de tipo 4 o tintas, de los que no se sabe nada.
    pub(crate) opaque: bool,
}

impl Function {
    /// Los cortes entre `low` y `high`, o `None` si son más de `most`.
    pub(crate) fn cuts(&self, low: f64, high: f64, most: usize) -> Option<Cuts> {
        let mut cuts = Cuts {
            at: Vec::new(),
            opaque: false,
        };
        self.collect_cuts((low, high), most, &mut cuts)
            .then_some(cuts)
    }

    /// Falso si hay más de `most`.
    fn collect_cuts(&self, span: (f64, f64), most: usize, out: &mut Cuts) -> bool {
        match &self.kind {
            FunctionKind::Type2 { domain, .. } => {
                push(out, span, domain[0]);
                push(out, span, domain[1]);
            }
            FunctionKind::Type4 { .. } => out.opaque = true,
            FunctionKind::Array { funcs, .. } => {
                return funcs.iter().all(|f| f.collect_cuts(span, most, out));
            }
            FunctionKind::GrayToRgb { inner } => return inner.collect_cuts(span, most, out),
            FunctionKind::Converted { inner, .. } => {
                out.opaque = true;
                return inner.collect_cuts(span, most, out);
            }
            FunctionKind::Extended(inner) => return extended_cuts(inner, span, most, out),
        }
        out.at.len() <= most
    }
}

fn push(out: &mut Cuts, (low, high): (f64, f64), x: f64) {
    if x > low && x < high {
        out.at.push(x);
    }
}

/// `x` de `from` llevado a `to`; `None` si `from` es un punto.
fn map(x: f64, from: (f64, f64), to: (f64, f64)) -> Option<f64> {
    (from.0 != from.1).then(|| to.0 + (x - from.0) * (to.1 - to.0) / (from.1 - from.0))
}

fn extended_cuts(function: &Extended, span: (f64, f64), most: usize, out: &mut Cuts) -> bool {
    match function {
        Extended::Sampled(f) => {
            let (Some(&domain), Some(&encode), Some(&size)) =
                (f.domain.first(), f.encode.first(), f.size.first())
            else {
                return true;
            };
            if size > most {
                return false;
            }
            push(out, span, domain.0);
            push(out, span, domain.1);
            for k in 0..size {
                if let Some(x) = map(k as f64, encode, domain) {
                    push(out, span, x);
                }
            }
        }
        Extended::Stitched(f) => {
            push(out, span, f.domain.0);
            push(out, span, f.domain.1);
            for (index, part) in f.parts.iter().enumerate() {
                let low = if index == 0 {
                    f.domain.0
                } else {
                    f.bounds[index - 1]
                };
                let high = f.bounds.get(index).copied().unwrap_or(f.domain.1);
                push(out, span, low);
                let (from, encode) = ((low.max(span.0), high.min(span.1)), f.encode[index]);
                if from.0 >= from.1 {
                    continue;
                }
                // El trozo visto, en la entrada de su función.
                let (Some(a), Some(b)) = (
                    map(from.0, (low, high), encode),
                    map(from.1, (low, high), encode),
                ) else {
                    continue;
                };
                let mut inner = Cuts {
                    at: Vec::new(),
                    opaque: false,
                };
                if !part.collect_cuts((a.min(b), a.max(b)), most, &mut inner) {
                    return false;
                }
                out.opaque |= inner.opaque;
                for u in inner.at {
                    if let Some(x) = map(u, encode, (low, high)) {
                        push(out, span, x);
                    }
                }
                if out.at.len() > most {
                    return false;
                }
            }
        }
    }
    out.at.len() <= most
}
