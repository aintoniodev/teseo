//! Descifrado del manejador estándar con la contraseña de usuario vacía
//! (ISO 32000-1, 7.6; ISO 32000-2, 7.6 para AES de 256 bits). Solo descifra.

mod aes;
mod md5;
mod rc4;
mod sha2;
mod standard;
mod store;

#[cfg(test)]
mod tests;

pub(crate) use store::Decryption;

use crate::error::Error;
use crate::syntax::{Obj, ObjRef};

/// Cómo está cifrado un flujo o una cadena.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Method {
    Identity,
    Rc4,
    Aes128,
    Aes256,
}

/// Un filtro de `/CF` y su método; `None` si no se conoce.
type NamedFilter = (Vec<u8>, Option<Method>);

/// Lo que dice `/Encrypt` una vez abierto.
struct Security {
    /// Clave del fichero.
    key: Vec<u8>,
    /// `/StmF` y `/StrF`.
    stm: Method,
    strf: Method,
    /// Filtros de `/CF`; sin método, el que no sabemos aplicar.
    filters: Vec<NamedFilter>,
    encrypt_metadata: bool,
}

impl Security {
    /// Método del filtro de cifrado `name`; `Identity` está predefinido.
    fn filter(&self, name: &[u8]) -> Result<Method, Error> {
        if name == b"Identity" {
            return Ok(Method::Identity);
        }
        let found = self.filters.iter().find(|(n, _)| n == name);
        found.and_then(|(_, method)| *method).ok_or_else(|| {
            Error::Unsupported(format!(
                "cifrado con el filtro {}",
                String::from_utf8_lossy(name)
            ))
        })
    }

    /// El filtro que nombra `/StmF` o `/StrF`; si falta, `Identity`.
    fn default_filter(&self, value: &Obj) -> Result<Method, Error> {
        match value {
            Obj::Null => Ok(Method::Identity),
            Obj::Name(name) => self.filter(name),
            _ => Err(Error::Invalid("/StmF o /StrF no es un nombre".into())),
        }
    }

    /// Descifra los datos del objeto `id` (algoritmos 1 y 1.A).
    fn decrypt(&self, method: Method, id: ObjRef, data: &[u8]) -> Result<Vec<u8>, Error> {
        match method {
            Method::Identity => Ok(data.to_vec()),
            Method::Rc4 => {
                let mut out = data.to_vec();
                rc4::apply(&self.object_key(method, id), &mut out);
                Ok(out)
            }
            Method::Aes128 => unwrap_aes(&self.object_key(method, id), data),
            Method::Aes256 => unwrap_aes(&self.key, data),
        }
    }

    /// Clave de un objeto en las revisiones 2 a 4.
    fn object_key(&self, method: Method, id: ObjRef) -> Vec<u8> {
        let mut input = self.key.clone();
        input.extend_from_slice(&id.num.to_le_bytes()[..3]);
        input.extend_from_slice(&id.r#gen.to_le_bytes());
        if method == Method::Aes128 {
            input.extend_from_slice(b"sAlT");
        }
        md5::md5(&input)[..(self.key.len() + 5).min(16)].to_vec()
    }
}

/// Un dato AES: vector inicial, bloques en CBC y relleno PKCS#5.
fn unwrap_aes(key: &[u8], data: &[u8]) -> Result<Vec<u8>, Error> {
    let bad = || Error::Invalid("datos cifrados con AES mal formados".into());
    // Hay quien no cifra lo vacío, o lo deja en el vector inicial solo.
    if data.is_empty() {
        return Ok(Vec::new());
    }
    let (iv, body) = data.split_first_chunk::<16>().ok_or_else(bad)?;
    // Un `/Length` que cuenta el salto de línea final deja un bloque a medias.
    let mut out = body[..body.len() / 16 * 16].to_vec();
    aes::Aes::decryptor(key).cbc_decrypt(iv, &mut out);
    // Sin un relleno válido, todo es dato: hay quien no lo escribe.
    let pad = out.last().map_or(0, |&b| usize::from(b));
    if (1..=16).contains(&pad)
        && out[out.len() - pad..]
            .iter()
            .all(|&b| usize::from(b) == pad)
    {
        out.truncate(out.len() - pad);
    }
    Ok(out)
}
