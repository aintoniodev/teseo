//! Filtros de flujo (ISO 32000-1, 7.4) en cadena, siempre con tope de salida.
//!
//! Cada decodificador produce como mucho un byte más del tope: así quien llama
//! distingue un flujo que cabe de uno que se pasa sin llegar a guardarlo.

mod ascii;
pub mod ccitt;
mod lzw;
mod predictor;
mod rows;
mod run_length;

pub use predictor::Predictor;
pub(crate) use predictor::parallel::inflate_predicted;

#[cfg(test)]
mod tests;

use crate::error::Error;
use crate::syntax::{Dict, Obj};

pub(crate) use rows::for_each_row;

/// Tope de bytes descomprimidos de un flujo cuando quien lo lee no sabe uno
/// mejor. El mayor contenido legítimo medido ronda los 550 MB.
pub const STREAM_LIMIT: usize = 1 << 30;

/// Filtros encadenados como mucho.
const MAX_FILTERS: usize = 32;

/// A partir de este tamaño comprimido Flate se reparte entre núcleos (medido:
/// 6 MB 22,6 ms en paralelo frente a 17,8 en serie; 12 MB 29,6 frente a 35,2).
pub(crate) const PARALLEL_INFLATE_THRESHOLD: usize = 8 << 20;

/// Cuánta salida se quiere y qué hacer con lo que sobre.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cap {
    pub bytes: usize,
    /// Quedarse con los primeros `bytes` en vez de dar error.
    pub truncate: bool,
}

impl Cap {
    /// Error si el flujo pasa de `bytes`.
    pub fn strict(bytes: usize) -> Self {
        Self {
            bytes,
            truncate: false,
        }
    }

    /// Solo los primeros `bytes`: lo que un consumidor de tamaño fijo usa.
    pub fn truncated(bytes: usize) -> Self {
        Self {
            bytes,
            truncate: true,
        }
    }

    fn apply(self, mut data: Vec<u8>) -> Result<Vec<u8>, Error> {
        if data.len() > self.bytes {
            if !self.truncate {
                return Err(Error::Invalid(format!(
                    "el flujo descomprimido pasa de {} bytes",
                    self.bytes
                )));
            }
            data.truncate(self.bytes);
        }
        Ok(data)
    }

    /// Tope de una etapa intermedia: la siguiente puede encoger (hexadecimal
    /// a la mitad, un predictor quita un byte por fila).
    fn intermediate(self) -> Self {
        let bytes = self.bytes.saturating_mul(2).saturating_add(1 << 20);
        Self {
            bytes: bytes.min(STREAM_LIMIT.max(self.bytes)),
            truncate: self.truncate,
        }
    }
}

/// Un filtro con sus parámetros ya sin referencias indirectas.
#[derive(Debug, Default)]
pub struct Filter {
    pub name: Vec<u8>,
    pub parms: Dict,
}

/// Nombre completo de un filtro escrito con su abreviatura (tabla 94).
pub fn full_name(name: &[u8]) -> &[u8] {
    match name {
        b"AHx" => b"ASCIIHexDecode",
        b"A85" => b"ASCII85Decode",
        b"LZW" => b"LZWDecode",
        b"Fl" => b"FlateDecode",
        b"RL" => b"RunLengthDecode",
        b"CCF" => b"CCITTFaxDecode",
        b"DCT" => b"DCTDecode",
        other => other,
    }
}

/// Lee `/Filter` y `/DecodeParms` de `dict`.
pub fn parse<F>(dict: &Dict, mut deref: F) -> Result<Vec<Filter>, Error>
where
    F: FnMut(&Obj) -> Result<Obj, Error>,
{
    let names = match dict.get(b"Filter") {
        None => Vec::new(),
        Some(raw) => parse_names(deref(raw)?, &mut deref)?,
    };
    if names.len() > MAX_FILTERS {
        return Err(Error::Invalid("demasiados filtros encadenados".into()));
    }
    if names.is_empty() {
        return Ok(Vec::new());
    }
    let parms = match dict.get(b"DecodeParms") {
        None => Obj::Null,
        Some(raw) => deref(raw)?,
    };
    let items: Vec<Obj> = match parms {
        Obj::Null => vec![Obj::Null; names.len()],
        Obj::Dict(d) if names.len() == 1 => vec![Obj::Dict(d)],
        Obj::Array(a) if a.len() == names.len() => {
            a.iter().map(&mut deref).collect::<Result<_, _>>()?
        }
        _ => return Err(Error::Invalid("/DecodeParms no casa con /Filter".into())),
    };
    names
        .into_iter()
        .zip(items)
        .map(|(name, item)| {
            let parms = resolve_parms(item, &mut deref)?;
            Ok(Filter { name, parms })
        })
        .collect()
}

fn parse_names<F>(filter: Obj, deref: &mut F) -> Result<Vec<Vec<u8>>, Error>
where
    F: FnMut(&Obj) -> Result<Obj, Error>,
{
    match filter {
        Obj::Null => Ok(Vec::new()),
        Obj::Name(n) => Ok(vec![full_name(&n).to_vec()]),
        Obj::Array(a) => a
            .iter()
            .map(|item| match deref(item)? {
                Obj::Name(n) => Ok(full_name(&n).to_vec()),
                _ => Err(Error::Invalid("/Filter en array no es nombre".into())),
            })
            .collect(),
        _ => Err(Error::Invalid("/Filter no válido".into())),
    }
}

fn resolve_parms<F>(item: Obj, deref: &mut F) -> Result<Dict, Error>
where
    F: FnMut(&Obj) -> Result<Obj, Error>,
{
    let mut out = Dict::new();
    match item {
        Obj::Null => {}
        Obj::Dict(d) => {
            for (key, value) in d.iter() {
                out.insert(key.to_vec(), deref(value)?);
            }
        }
        _ => return Err(Error::Invalid("elemento de /DecodeParms no válido".into())),
    }
    Ok(out)
}

thread_local! {
    /// El último filtro de este hilo solo pudo entregar una parte.
    static PARTIAL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn note_partial() {
    PARTIAL.set(true);
}

/// Si desde la última llamada algún flujo se quedó a medias.
pub(crate) fn take_partial() -> bool {
    PARTIAL.replace(false)
}

/// Aplica la cadena de filtros a `raw`.
pub fn decode(filters: &[Filter], raw: &[u8], cap: Cap) -> Result<Vec<u8>, Error> {
    let Some((first, rest)) = filters.split_first() else {
        return cap.apply(raw.to_vec());
    };
    let stage = |left: usize| if left == 0 { cap } else { cap.intermediate() };
    let mut data = decode_one(first, raw, stage(rest.len()))?;
    for (i, filter) in rest.iter().enumerate() {
        data = decode_one(filter, &data, stage(rest.len() - 1 - i))?;
    }
    Ok(data)
}

fn decode_one(filter: &Filter, input: &[u8], cap: Cap) -> Result<Vec<u8>, Error> {
    let parms = &filter.parms;
    let data = match filter.name.as_slice() {
        // El cifrado ya lo quita quien entrega los bytes del flujo (7.4.10).
        b"Crypt" => input.to_vec(),
        b"FlateDecode" => return flate(input, parms, cap),
        b"LZWDecode" => return lzw_predicted(input, parms, cap),
        b"BrotliDecode" => return brotli(input, parms, cap),
        b"ASCIIHexDecode" => ascii::hex(input, cap.bytes)?,
        b"ASCII85Decode" => ascii::base85(input, cap.bytes)?,
        b"RunLengthDecode" => run_length::decode(input, cap.bytes),
        b"JBIG2Decode" => {
            let globals = match parms.get(b"JBIG2Globals") {
                Some(Obj::Str(bytes)) => &bytes[..],
                _ => &[],
            };
            crate::jbig2::decode(input, globals, cap.bytes)?
        }
        b"CCITTFaxDecode" => ccitt::decode(input, &ccitt::Params::parse(parms)?, cap.bytes)?,
        other => {
            return Err(Error::Unsupported(format!(
                "filtro {}",
                String::from_utf8_lossy(other)
            )));
        }
    };
    cap.apply(data)
}

fn flate(input: &[u8], parms: &Dict, cap: Cap) -> Result<Vec<u8>, Error> {
    let predictor = predictor::Predictor::parse(parms)?;
    let limit = predictor.map_or(cap.bytes, |p| p.encoded_limit(cap.bytes));
    let inflated = if input.len() >= PARALLEL_INFLATE_THRESHOLD {
        crate::flate::inflate_parallel_limited(input, None, limit)
    } else {
        crate::flate::inflate_limited(input, None, limit)
    };
    // Un flujo dañado vale hasta donde se entienda.
    let data = inflated.or_else(|error| {
        let (part, complete) = crate::flate::salvage(input, limit);
        if part.is_empty() {
            Err(error)
        } else {
            if !complete {
                note_partial();
            }
            Ok(part)
        }
    })?;
    unpredict(data, predictor, cap)
}

/// Lo que se pueda leer, hasta `expected` bytes, de un Flate que ha fallado;
/// `None` si no es Flate.
pub(crate) fn salvage_predicted(
    input: &[u8],
    predictor: Option<Predictor>,
    expected: usize,
) -> Option<Vec<u8>> {
    // Sin cabecera zlib no hay imagen dañada, sino algo que no es Flate.
    crate::flate::parse_zlib_header(input).ok()?;
    let limit = predictor.map_or(expected, |p| p.encoded_limit(expected));
    let (mut data, _) = crate::flate::salvage(input, limit);
    data.truncate(limit);
    if let Some(predictor) = predictor
        && predictor.apply(&mut data).is_err()
    {
        data.clear();
    }
    data.truncate(expected);
    Some(data)
}

fn brotli(input: &[u8], parms: &Dict, cap: Cap) -> Result<Vec<u8>, Error> {
    let predictor = predictor::Predictor::parse(parms)?;
    let limit = predictor.map_or(cap.bytes, |p| p.encoded_limit(cap.bytes));
    let data = crate::brotli::decode(input, limit)?;
    unpredict(data, predictor, cap)
}

fn lzw_predicted(input: &[u8], parms: &Dict, cap: Cap) -> Result<Vec<u8>, Error> {
    let predictor = predictor::Predictor::parse(parms)?;
    let limit = predictor.map_or(cap.bytes, |p| p.encoded_limit(cap.bytes));
    let early = parms.get(b"EarlyChange").and_then(Obj::as_i64) != Some(0);
    let data = lzw::decode(input, early, limit)?;
    unpredict(data, predictor, cap)
}

fn unpredict(
    mut data: Vec<u8>,
    predictor: Option<predictor::Predictor>,
    cap: Cap,
) -> Result<Vec<u8>, Error> {
    if let Some(predictor) = predictor {
        predictor.apply(&mut data)?;
    }
    cap.apply(data)
}

/// Entero de `/DecodeParms`, o `default` si falta.
fn integer(parms: &Dict, key: &[u8], default: i64) -> Result<i64, Error> {
    match parms.get(key) {
        None | Some(Obj::Null) => Ok(default),
        Some(value) => value
            .as_i64()
            .ok_or_else(|| Error::Invalid("parámetro de filtro no entero".into())),
    }
}
