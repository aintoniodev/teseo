//! Funciones de tipo 0 (muestreada) y 3 (a trozos), ISO 32000 §7.10.

use super::{Function, optional, pairs, parse_numbers, required};
use crate::document::Document;
use crate::error::Error;
use crate::filters::Cap;
use crate::syntax::{Dict, Obj, ObjRef};

/// Entradas de una función muestreada: cada evaluación lee `2^m` esquinas.
const MAX_INPUTS: usize = 8;
/// Salidas de una función de tipo 0 o 3.
const MAX_OUTPUTS: usize = 32;
/// Niveles de funciones a trozos anidadas.
const MAX_NESTING: usize = 8;
/// Funciones que puede sumar todo un árbol de tipo 3.
const MAX_PARTS: usize = 1024;
/// Bytes de la tabla de una función de muestras como mucho.
const MAX_TABLE_BYTES: usize = 256 << 20;

#[derive(Debug, Clone)]
pub(crate) enum Extended {
    Sampled(Sampled),
    Stitched(Stitched),
}

#[derive(Debug, Clone)]
pub(crate) struct Sampled {
    pub(super) domain: Vec<(f64, f64)>,
    pub(super) range: Vec<(f64, f64)>,
    pub(super) size: Vec<usize>,
    pub(super) bits: u32,
    pub(super) encode: Vec<(f64, f64)>,
    pub(super) decode: Vec<(f64, f64)>,
    pub(super) data: Vec<u8>,
}

#[derive(Debug, Clone)]
pub(crate) struct Stitched {
    pub(super) domain: (f64, f64),
    pub(super) range: Option<Vec<(f64, f64)>>,
    pub(super) parts: Vec<Function>,
    pub(super) bounds: Vec<f64>,
    pub(super) encode: Vec<(f64, f64)>,
}

/// Lee una función de tipo 0 o 3 ya resuelta.
pub(super) fn parse(doc: &Document, resolved: &Obj, kind: i64) -> Result<Extended, Error> {
    let mut budget = MAX_PARTS;
    parse_nested(doc, resolved, kind, 0, &mut budget)
}

fn parse_nested(
    doc: &Document,
    resolved: &Obj,
    kind: i64,
    depth: usize,
    budget: &mut usize,
) -> Result<Extended, Error> {
    let dict = resolved
        .as_dict()
        .ok_or_else(|| Error::Invalid("función sin diccionario".into()))?;
    match kind {
        0 => Ok(Extended::Sampled(parse_sampled(doc, resolved, dict)?)),
        3 => Ok(Extended::Stitched(parse_stitched(
            doc, dict, depth, budget,
        )?)),
        other => Err(Error::Unsupported(format!("FunctionType {other}"))),
    }
}

fn number_pairs(
    doc: &Document,
    dict: &Dict,
    key: &[u8],
    what: &'static str,
) -> Result<Option<Vec<(f64, f64)>>, Error> {
    let Some(obj) = optional(doc, dict, key)? else {
        return Ok(None);
    };
    let values = parse_numbers(doc, &obj, what)?;
    if values.iter().any(|v| !v.is_finite()) {
        return Err(Error::Invalid(format!("{what} no finito")));
    }
    // `/Domain` y `/Range` son intervalos; `/Encode` y `/Decode` pueden ir
    // de mayor a menor.
    if matches!(key, b"Encode" | b"Decode") && values.len().is_multiple_of(2) {
        let reversible = values.as_chunks::<2>().0;
        return Ok(Some(reversible.iter().map(|&[a, b]| (a, b)).collect()));
    }
    Ok(Some(pairs(&values, what)?))
}

fn parse_sampled(doc: &Document, resolved: &Obj, dict: &Dict) -> Result<Sampled, Error> {
    let domain = number_pairs(doc, dict, b"Domain", "Domain")?.ok_or(Error::Missing("Domain"))?;
    let range = number_pairs(doc, dict, b"Range", "Range")?.ok_or(Error::Missing("Range"))?;
    if domain.is_empty() || domain.len() > MAX_INPUTS {
        return Err(Error::Unsupported(
            "función tipo 0 con demasiadas entradas".into(),
        ));
    }
    if range.is_empty() || range.len() > MAX_OUTPUTS {
        return Err(Error::Invalid("Range de tipo 0 no válido".into()));
    }
    let size_values = parse_numbers(doc, &required(doc, dict, b"Size", "Size")?, "Size")?;
    let bits = required(doc, dict, b"BitsPerSample", "BitsPerSample")?
        .as_i64()
        .filter(|b| matches!(b, 1 | 2 | 4 | 8 | 12 | 16 | 24 | 32))
        .ok_or_else(|| Error::Invalid("BitsPerSample no válido".into()))? as u32;
    if size_values.len() != domain.len() || size_values.iter().any(|&s| !(1.0..=1e9).contains(&s)) {
        return Err(Error::Invalid("Size no válido".into()));
    }
    let size: Vec<usize> = size_values.iter().map(|&s| s as usize).collect();
    let stream = resolved
        .as_stream()
        .ok_or_else(|| Error::Invalid("función tipo 0 sin flujo".into()))?;
    let needed = size
        .iter()
        .try_fold(range.len() as u64 * u64::from(bits), |total, &s| {
            total.checked_mul(s as u64)
        })
        .ok_or_else(|| Error::Invalid("tabla de tipo 0 demasiado grande".into()))?;
    // Solo se leen las muestras que pide `/Size`.
    let bytes = usize::try_from(needed.div_ceil(8))
        .ok()
        .filter(|&n| n <= MAX_TABLE_BYTES)
        .ok_or_else(|| Error::Unsupported("tabla de tipo 0 demasiado grande".into()))?;
    let data = doc.stream_data_capped(stream, Cap::truncated(bytes))?;
    if needed > data.len() as u64 * 8 {
        return Err(Error::Invalid("tabla de tipo 0 truncada".into()));
    }
    let encode = number_pairs(doc, dict, b"Encode", "Encode")?
        .unwrap_or_else(|| size.iter().map(|&s| (0.0, (s - 1) as f64)).collect());
    let decode = number_pairs(doc, dict, b"Decode", "Decode")?.unwrap_or_else(|| range.clone());
    if encode.len() != domain.len() || decode.len() != range.len() {
        return Err(Error::Invalid(
            "Encode o Decode de tipo 0 no válidos".into(),
        ));
    }
    Ok(Sampled {
        domain,
        range,
        size,
        bits,
        encode,
        decode,
        data,
    })
}

fn parse_stitched(
    doc: &Document,
    dict: &Dict,
    depth: usize,
    budget: &mut usize,
) -> Result<Stitched, Error> {
    let domain = number_pairs(doc, dict, b"Domain", "Domain")?.ok_or(Error::Missing("Domain"))?;
    let functions = required(doc, dict, b"Functions", "Functions")?;
    let items = functions
        .as_array()
        .ok_or_else(|| Error::Invalid("Functions no es array".into()))?;
    if depth >= MAX_NESTING || items.len() > *budget {
        return Err(Error::Invalid("función tipo 3 demasiado anidada".into()));
    }
    *budget -= items.len();
    let mut parts = Vec::with_capacity(items.len());
    for item in items {
        parts.push(parse_part(doc, item, depth + 1, budget)?);
    }
    let bounds = parse_numbers(doc, &required(doc, dict, b"Bounds", "Bounds")?, "Bounds")?;
    let encode = number_pairs(doc, dict, b"Encode", "Encode")?.ok_or(Error::Missing("Encode"))?;
    let outputs = parts.first().map_or(0, Function::outputs);
    if domain.len() != 1
        || parts.is_empty()
        || bounds.len() + 1 != parts.len()
        || encode.len() != parts.len()
        || outputs == 0
        || outputs > MAX_OUTPUTS
        || parts
            .iter()
            .any(|f| f.inputs() != 1 || f.outputs() != outputs)
    {
        return Err(Error::Invalid("función tipo 3 incoherente".into()));
    }
    let range = number_pairs(doc, dict, b"Range", "Range")?;
    if range.as_ref().is_some_and(|r| r.len() != outputs) {
        return Err(Error::Invalid("Range de tipo 3 no válido".into()));
    }
    Ok(Stitched {
        domain: domain[0],
        range,
        parts,
        bounds,
        encode,
    })
}

fn parse_part(
    doc: &Document,
    item: &Obj,
    depth: usize,
    budget: &mut usize,
) -> Result<Function, Error> {
    let resolved = match item {
        Obj::Ref(ObjRef { .. }) => doc.deref(item)?,
        direct => direct.clone(),
    };
    let dict = resolved
        .as_dict()
        .ok_or_else(|| Error::Invalid("función sin diccionario".into()))?;
    match required(doc, dict, b"FunctionType", "FunctionType")?.as_i64() {
        Some(kind @ (0 | 3)) => {
            let inner = parse_nested(doc, &resolved, kind, depth, budget)?;
            Ok(Function::from_extended(inner))
        }
        _ => Function::parse(doc, &resolved),
    }
}

/// Lleva `x` del intervalo `from` al intervalo `to`.
fn interpolate(x: f64, from: (f64, f64), to: (f64, f64)) -> f64 {
    if from.0 == from.1 {
        return to.0;
    }
    to.0 + (x - from.0) * (to.1 - to.0) / (from.1 - from.0)
}

/// `clamp` que admite intervalos del fichero con los extremos al revés.
fn limit(x: f64, (a, b): (f64, f64)) -> f64 {
    x.max(a.min(b)).min(a.max(b))
}

impl Extended {
    pub(super) fn inputs(&self) -> usize {
        match self {
            Extended::Sampled(f) => f.domain.len(),
            Extended::Stitched(_) => 1,
        }
    }

    pub(super) fn outputs(&self) -> usize {
        match self {
            Extended::Sampled(f) => f.range.len(),
            Extended::Stitched(f) => f.parts[0].outputs(),
        }
    }

    pub(super) fn eval(&self, input: &[f64], output: &mut [f64]) -> Result<(), Error> {
        if input.len() < self.inputs() || output.len() < self.outputs() {
            return Err(Error::Invalid(
                "tamaño de entrada o salida incorrecto".into(),
            ));
        }
        if input[..self.inputs()].iter().any(|v| v.is_nan()) {
            return Err(Error::Invalid("entrada no válida".into()));
        }
        match self {
            Extended::Sampled(f) => {
                f.eval(input, output);
                Ok(())
            }
            Extended::Stitched(f) => f.eval(input[0], output),
        }
    }
}

impl Sampled {
    /// Muestra de índice `index`, con los bits seguidos y el más alto primero.
    fn sample(&self, index: u64) -> f64 {
        let start = index * u64::from(self.bits);
        let mut value = 0u64;
        for bit in start..start + u64::from(self.bits) {
            let byte = self.data.get((bit / 8) as usize).copied().unwrap_or(0);
            value = value << 1 | u64::from(byte >> (7 - bit % 8) & 1);
        }
        value as f64
    }

    /// Interpolación multilineal; la primera entrada es la que varía antes.
    fn eval(&self, input: &[f64], output: &mut [f64]) {
        let inputs = self.domain.len();
        let mut low = [0usize; MAX_INPUTS];
        let mut fraction = [0.0f64; MAX_INPUTS];
        for i in 0..inputs {
            let x = limit(input[i], self.domain[i]);
            let top = (self.size[i] - 1) as f64;
            let e = interpolate(x, self.domain[i], self.encode[i]).clamp(0.0, top);
            low[i] = e.floor() as usize;
            fraction[i] = e - e.floor();
        }
        let outputs = self.range.len();
        let max = ((1u64 << self.bits) - 1) as f64;
        output[..outputs].fill(0.0);
        for corner in 0..1usize << inputs {
            let (mut index, mut stride, mut weight) = (0u64, 1u64, 1.0f64);
            for i in 0..inputs {
                let up = corner >> i & 1 == 1;
                let position = (low[i] + usize::from(up)).min(self.size[i] - 1);
                weight *= if up { fraction[i] } else { 1.0 - fraction[i] };
                index += position as u64 * stride;
                stride *= self.size[i] as u64;
            }
            if weight == 0.0 {
                continue;
            }
            for (j, out) in output[..outputs].iter_mut().enumerate() {
                *out += weight * self.sample(index * outputs as u64 + j as u64);
            }
        }
        for (j, out) in output[..outputs].iter_mut().enumerate() {
            let decoded = interpolate(*out, (0.0, max), self.decode[j]);
            *out = limit(decoded, self.range[j]);
        }
    }
}

impl Stitched {
    fn eval(&self, x: f64, output: &mut [f64]) -> Result<(), Error> {
        let x = limit(x, self.domain);
        let index = self
            .bounds
            .iter()
            .position(|&bound| x < bound)
            .unwrap_or(self.bounds.len());
        let low = if index == 0 {
            self.domain.0
        } else {
            self.bounds[index - 1]
        };
        let high = self.bounds.get(index).copied().unwrap_or(self.domain.1);
        let mapped = interpolate(x, (low, high), self.encode[index]);
        self.parts[index].eval(&[mapped], output)?;
        if let Some(range) = &self.range {
            for (out, &r) in output.iter_mut().zip(range) {
                *out = limit(*out, r);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
impl Function {
    /// Una función a trozos sobre `0..1`, cada trozo con `/Encode [0 1]`.
    pub(crate) fn stitched_for_test(parts: Vec<Function>, bounds: Vec<f64>) -> Self {
        Function::from_extended(Extended::Stitched(Stitched {
            domain: (0.0, 1.0),
            range: None,
            encode: vec![(0.0, 1.0); parts.len()],
            parts,
            bounds,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::{Extended, Sampled, Stitched};
    use crate::function::Function;

    fn eval(function: &Function, input: &[f64]) -> Vec<f64> {
        let mut out = vec![0.0; function.outputs()];
        function.eval(input, &mut out).unwrap();
        out
    }

    #[test]
    fn sampled_interpolates_two_inputs() {
        // Rejilla 2x2 de un solo canal de 8 bits: (0,0)=0 (1,0)=100 (0,1)=200 (1,1)=40.
        let f = Function::from_extended(Extended::Sampled(Sampled {
            domain: vec![(0.0, 1.0); 2],
            range: vec![(0.0, 255.0)],
            size: vec![2, 2],
            bits: 8,
            encode: vec![(0.0, 1.0); 2],
            decode: vec![(0.0, 255.0)],
            data: vec![0, 100, 200, 40],
        }));
        assert_eq!(eval(&f, &[1.0, 0.0]), [100.0]);
        assert_eq!(eval(&f, &[0.0, 1.0]), [200.0]);
        assert_eq!(eval(&f, &[0.5, 0.5]), [85.0]);
        assert_eq!(eval(&f, &[7.0, -3.0]), [100.0]);
    }

    #[test]
    fn sampled_reads_twelve_bit_samples() {
        // Dos puntos, dos canales: 0x000, 0xFFF, 0xFFF, 0x000.
        let f = Function::from_extended(Extended::Sampled(Sampled {
            domain: vec![(0.0, 1.0)],
            range: vec![(0.0, 1.0); 2],
            size: vec![2],
            bits: 12,
            encode: vec![(0.0, 1.0)],
            decode: vec![(0.0, 1.0); 2],
            data: vec![0x00, 0x0F, 0xFF, 0xFF, 0xF0, 0x00],
        }));
        assert_eq!(eval(&f, &[0.0]), [0.0, 1.0]);
        assert_eq!(eval(&f, &[1.0]), [1.0, 0.0]);
    }

    #[test]
    fn stitched_picks_the_part_by_bounds() {
        let part =
            |a: f64, b: f64| Function::from_type2([0.0, 1.0], &[a], &[b], 1.0, None).unwrap();
        let f = Function::from_extended(Extended::Stitched(Stitched {
            domain: (0.0, 1.0),
            range: None,
            parts: vec![part(0.0, 1.0), part(10.0, 20.0)],
            bounds: vec![0.5],
            encode: vec![(0.0, 1.0), (1.0, 0.0)],
        }));
        assert_eq!(eval(&f, &[0.25]), [0.5]);
        assert_eq!(eval(&f, &[0.5]), [20.0]);
        assert_eq!(eval(&f, &[1.0]), [10.0]);
    }
}
