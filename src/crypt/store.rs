//! El descifrado de un documento abierto: las cadenas se descifran al leer su
//! objeto y los flujos, la primera vez que se piden sus bytes.

use super::{Method, Security, standard};
use crate::error::Error;
use crate::filters;
use crate::syntax::{Dict, Obj, ObjRef, Stream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};

/// Holgura sobre el tamaño del fichero para los flujos descifrados guardados.
const HELD_SLACK: usize = 1 << 20;

/// Árbol de 16 ramas por número de objeto: hondo como mucho 8, sin mover nunca
/// lo guardado, así que se pueden prestar sus bytes.
#[derive(Default)]
struct Slot {
    data: OnceLock<Box<[u8]>>,
    /// Lo tiene quien descifra: si varios hilos piden el mismo flujo, se
    /// descifra y se cuenta una sola vez.
    busy: Mutex<()>,
    children: [OnceLock<Box<Slot>>; 16],
}

impl Slot {
    fn of(&self, num: u32) -> &Slot {
        let (mut slot, mut rest) = (self, num);
        while rest != 0 {
            slot = slot.children[(rest & 15) as usize].get_or_init(Box::default);
            rest >>= 4;
        }
        slot
    }
}

pub(crate) struct Decryption {
    security: Security,
    /// Objeto del propio `/Encrypt`, que no va cifrado.
    encrypt: Option<u32>,
    streams: Slot,
    /// Bytes descifrados que se guardan y su tope: con flujos que se solapan,
    /// un fichero pequeño podría pedir gigas.
    held: AtomicUsize,
    limit: usize,
}

impl Decryption {
    /// Abre el `/Encrypt` de `trailer` con la contraseña vacía; `None` si no
    /// está cifrado. `deref` resuelve sin descifrar.
    pub(crate) fn open(
        trailer: &Dict,
        file_len: usize,
        deref: &mut dyn FnMut(&Obj) -> Result<Obj, Error>,
    ) -> Result<Option<Box<Self>>, Error> {
        let value = match trailer.get(b"Encrypt") {
            None | Some(Obj::Null) => return Ok(None),
            Some(value) => value,
        };
        let Obj::Dict(dict) = deref(value)? else {
            return Err(Error::Unsupported("Encrypt".into()));
        };
        let id = match trailer.get(b"ID").map(&mut *deref).transpose()? {
            Some(Obj::Array(items)) => items.first().map(&mut *deref).transpose()?,
            _ => None,
        };
        let id = match &id {
            Some(Obj::Str(s)) => &s[..],
            _ => &[],
        };
        let encrypt = match value {
            Obj::Ref(r) => Some(r.num),
            _ => None,
        };
        Ok(Some(Box::new(Self {
            security: standard::open(&dict, id, deref)?,
            encrypt,
            streams: Slot::default(),
            held: AtomicUsize::new(0),
            limit: file_len.saturating_mul(2).saturating_add(HELD_SLACK),
        })))
    }

    /// El objeto `id`, leído del fichero fuera de un object stream, con sus
    /// cadenas descifradas.
    pub(crate) fn object(&self, id: ObjRef, obj: Obj) -> Result<Obj, Error> {
        if self.encrypt == Some(id.num) || self.security.strf == Method::Identity {
            return Ok(obj);
        }
        if let Obj::Dict(dict) = &obj
            && is_xref(dict)
        {
            return Ok(obj);
        }
        self.strings(id, obj)
    }

    /// El diccionario del flujo `id` con sus cadenas descifradas.
    pub(crate) fn dict(&self, id: ObjRef, dict: &Dict) -> Result<Dict, Error> {
        if self.security.strf == Method::Identity || is_xref(dict) {
            return Ok(dict.clone());
        }
        // El `/Contents` de una firma va en claro (ISO 32000-2, 7.6.2).
        let signature = dict.get(b"ByteRange").is_some();
        let mut out = Dict::new();
        for (key, value) in dict.iter() {
            let value = if signature && key == b"Contents" {
                value.clone()
            } else {
                self.strings(id, value.clone())?
            };
            out.insert(key.to_vec(), value);
        }
        Ok(out)
    }

    /// Hondura acotada por la del analizador que construyó `obj`.
    fn strings(&self, id: ObjRef, obj: Obj) -> Result<Obj, Error> {
        Ok(match obj {
            Obj::Str(s) => Obj::Str(self.security.decrypt(self.security.strf, id, &s)?.into()),
            Obj::Array(items) => Obj::Array(
                items
                    .iter()
                    .map(|item| self.strings(id, item.clone()))
                    .collect::<Result<Vec<_>, _>>()?
                    .into(),
            ),
            Obj::Dict(dict) => Obj::Dict(self.dict(id, &dict)?.into()),
            other => other,
        })
    }

    /// Los bytes de `stream` sin cifrar; `raw` son los del fichero. `deref`
    /// resuelve `/Filter` y `/DecodeParms`.
    pub(crate) fn stream<'a>(
        &'a self,
        stream: &Stream,
        raw: &'a [u8],
        deref: &mut dyn FnMut(&Obj) -> Result<Obj, Error>,
    ) -> Result<&'a [u8], Error> {
        let slot = self.streams.of(stream.id.num);
        if let Some(data) = slot.data.get() {
            return Ok(data);
        }
        let method = self.stream_method(&stream.dict, deref)?;
        if method == Method::Identity {
            return Ok(raw);
        }
        let _busy = slot.busy.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(data) = slot.data.get() {
            return Ok(data);
        }
        let plain = self.security.decrypt(method, stream.id, raw)?;
        let held = self.held.fetch_add(plain.len(), Ordering::Relaxed);
        if held.saturating_add(plain.len()) > self.limit {
            self.held.fetch_sub(plain.len(), Ordering::Relaxed);
            return Err(Error::Invalid(
                "demasiados flujos cifrados solapados".into(),
            ));
        }
        Ok(slot.data.get_or_init(|| plain.into_boxed_slice()))
    }

    fn stream_method(
        &self,
        dict: &Dict,
        deref: &mut dyn FnMut(&Obj) -> Result<Obj, Error>,
    ) -> Result<Method, Error> {
        let kind = dict.get(b"Type").and_then(Obj::as_name);
        if is_xref(dict) || (kind == Some(b"Metadata") && !self.security.encrypt_metadata) {
            return Ok(Method::Identity);
        }
        if dict.get(b"Filter").is_some() {
            for filter in filters::parse(dict, deref)? {
                if filter.name == b"Crypt" {
                    let name = filter.parms.get(b"Name").and_then(Obj::as_name);
                    return self.security.filter(name.unwrap_or(b"Identity"));
                }
            }
        }
        Ok(self.security.stm)
    }
}

/// Las xref en flujo nunca van cifradas.
fn is_xref(dict: &Dict) -> bool {
    dict.get(b"Type").and_then(Obj::as_name) == Some(b"XRef")
}
