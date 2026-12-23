//! Manejador de seguridad estándar (ISO 32000-1, 7.6.3; ISO 32000-2,
//! 7.6.4): lee `/Encrypt`, comprueba la contraseña de usuario vacía y da la
//! clave del fichero.

use super::aes::Aes;
use super::sha2::{sha256, sha384, sha512};
use super::{Method, NamedFilter, Security, md5::md5, rc4};
use crate::error::Error;
use crate::syntax::{Dict, Obj};

/// Relleno de las contraseñas (algoritmo 2); es la contraseña vacía rellenada.
const PAD: [u8; 32] = [
    0x28, 0xbf, 0x4e, 0x5e, 0x4e, 0x75, 0x8a, 0x41, 0x64, 0x00, 0x4e, 0x56, 0xff, 0xfa, 0x01, 0x08,
    0x2e, 0x2e, 0x00, 0xb6, 0xd0, 0x68, 0x3e, 0x80, 0x2f, 0x0c, 0xa9, 0xfe, 0x64, 0x53, 0x69, 0x7a,
];

/// Filtros de cifrado declarados en `/CF` como mucho.
const MAX_CRYPT_FILTERS: usize = 64;

/// Resuelve las referencias indirectas de `/Encrypt`.
pub(super) type Deref<'a> = dyn FnMut(&Obj) -> Result<Obj, Error> + 'a;

fn get(dict: &Dict, key: &[u8], deref: &mut Deref<'_>) -> Result<Obj, Error> {
    dict.get(key).map_or(Ok(Obj::Null), deref)
}

fn integer(dict: &Dict, key: &[u8], deref: &mut Deref<'_>) -> Result<Option<i64>, Error> {
    match get(dict, key, deref)? {
        Obj::Null => Ok(None),
        Obj::Int(n) => Ok(Some(n)),
        _ => Err(Error::Invalid("entero de /Encrypt no válido".into())),
    }
}

/// Los primeros `len` bytes de una cadena obligatoria.
fn string(dict: &Dict, key: &[u8], len: usize, deref: &mut Deref<'_>) -> Result<Vec<u8>, Error> {
    match get(dict, key, deref)? {
        Obj::Str(s) if s.len() >= len => Ok(s[..len].to_vec()),
        _ => Err(Error::Invalid(format!(
            "/{} de /Encrypt falta o es corta",
            String::from_utf8_lossy(key)
        ))),
    }
}

fn unsupported(what: String) -> Error {
    Error::Unsupported(format!("cifrado {what}"))
}

/// Lee el diccionario `/Encrypt` y abre con la contraseña vacía. `id` es la
/// primera cadena de `/ID` del trailer.
pub(super) fn open(dict: &Dict, id: &[u8], deref: &mut Deref<'_>) -> Result<Security, Error> {
    let handler = get(dict, b"Filter", deref)?;
    if handler.as_name() != Some(b"Standard") {
        let name = String::from_utf8_lossy(handler.as_name().unwrap_or(b"?")).into_owned();
        return Err(unsupported(format!("con el manejador {name}")));
    }
    let version = integer(dict, b"V", deref)?.unwrap_or(0);
    let revision = integer(dict, b"R", deref)?.ok_or(Error::Missing("/R en /Encrypt"))?;
    let encrypt_metadata =
        version < 4 || !matches!(get(dict, b"EncryptMetadata", deref)?, Obj::Bool(false));
    // Solo van cifrados los adjuntos: el documento se ve sin clave.
    if version >= 4 && only_embedded_files(dict, deref)? {
        return Ok(Security {
            key: Vec::new(),
            stm: Method::Identity,
            strf: Method::Identity,
            filters: Vec::new(),
            encrypt_metadata,
        });
    }
    let key = match (version, revision) {
        (1 | 2 | 4, 2..=4) => legacy_key(dict, id, (version, revision), encrypt_metadata, deref)?,
        (5, 5 | 6) => modern_key(dict, revision, deref)?,
        _ => return Err(unsupported(format!("/V {version} /R {revision}"))),
    };
    let mut security = Security {
        key,
        stm: Method::Rc4,
        strf: Method::Rc4,
        filters: Vec::new(),
        encrypt_metadata,
    };
    if version >= 4 {
        security.filters = crypt_filters(dict, version, deref)?;
        security.stm = security.default_filter(&get(dict, b"StmF", deref)?)?;
        security.strf = security.default_filter(&get(dict, b"StrF", deref)?)?;
    }
    Ok(security)
}

/// `/StmF` y `/StrF` son `Identity` y los filtros de `/CF` se abren solo al
/// sacar un adjunto (`/AuthEvent /EFOpen`).
fn only_embedded_files(dict: &Dict, deref: &mut Deref<'_>) -> Result<bool, Error> {
    for key in [&b"StmF"[..], b"StrF"] {
        match get(dict, key, deref)? {
            Obj::Null => {}
            Obj::Name(name) if name.as_ref() == b"Identity" => {}
            _ => return Ok(false),
        }
    }
    let Obj::Dict(filters) = get(dict, b"CF", deref)? else {
        return Ok(false);
    };
    for (_, value) in filters.iter() {
        let Obj::Dict(filter) = deref(value)? else {
            return Ok(false);
        };
        if get(&filter, b"AuthEvent", deref)?.as_name() != Some(b"EFOpen") {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Los filtros de `/CF` con su método. El que no sabemos aplicar se queda en
/// `None` y solo falla si algo lo usa.
fn crypt_filters(
    dict: &Dict,
    version: i64,
    deref: &mut Deref<'_>,
) -> Result<Vec<NamedFilter>, Error> {
    let Obj::Dict(filters) = get(dict, b"CF", deref)? else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for (name, value) in filters.iter() {
        if out.len() >= MAX_CRYPT_FILTERS {
            return Err(Error::Invalid("demasiados filtros de cifrado".into()));
        }
        let Obj::Dict(filter) = deref(value)? else {
            return Err(Error::Invalid("filtro de cifrado no válido".into()));
        };
        let method = match (version, get(&filter, b"CFM", deref)?.as_name()) {
            (4, Some(b"V2")) => Some(Method::Rc4),
            (4, Some(b"AESV2")) => Some(Method::Aes128),
            (5, Some(b"AESV3")) => Some(Method::Aes256),
            _ => None,
        };
        out.push((name.to_vec(), method));
    }
    Ok(out)
}

/// Algoritmos 2, 4 y 5: la clave de las revisiones 2 a 4.
fn legacy_key(
    dict: &Dict,
    id: &[u8],
    (version, revision): (i64, i64),
    encrypt_metadata: bool,
    deref: &mut Deref<'_>,
) -> Result<Vec<u8>, Error> {
    let bits = match version {
        4 => 128,
        2 => integer(dict, b"Length", deref)?.unwrap_or(40),
        _ => 40,
    };
    // Hay quien escribe `/Length` en bytes.
    let bits = if (5..=16).contains(&bits) {
        bits * 8
    } else {
        bits
    };
    if !(40..=128).contains(&bits) || bits % 8 != 0 {
        return Err(Error::Invalid("/Length de /Encrypt no válido".into()));
    }
    let len = if revision == 2 { 5 } else { bits as usize / 8 };
    let owner = string(dict, b"O", 32, deref)?;
    let user = string(dict, b"U", 32, deref)?;
    // `/P` es de 32 bits con signo, aunque alguno la escriba sin él.
    let permissions = integer(dict, b"P", deref)?.ok_or(Error::Missing("/P en /Encrypt"))?;

    let mut input = PAD.to_vec();
    input.extend_from_slice(&owner);
    input.extend_from_slice(&(permissions as u32).to_le_bytes());
    input.extend_from_slice(id);
    if revision >= 4 && !encrypt_metadata {
        input.extend_from_slice(&[0xff; 4]);
    }
    let mut digest = md5(&input);
    if revision >= 3 {
        for _ in 0..50 {
            digest = md5(&digest[..len]);
        }
    }
    let key = digest[..len].to_vec();
    if opens(&key, revision, id, &user) {
        Ok(key)
    } else {
        Err(needs_password())
    }
}

/// Algoritmo 6: rehace `/U` con la clave y la compara.
fn opens(key: &[u8], revision: i64, id: &[u8], user: &[u8]) -> bool {
    if revision == 2 {
        let mut expected = PAD;
        rc4::apply(key, &mut expected);
        return user == expected;
    }
    let mut input = PAD.to_vec();
    input.extend_from_slice(id);
    let mut expected = md5(&input);
    for round in 0..20u8 {
        let turned: Vec<u8> = key.iter().map(|b| b ^ round).collect();
        rc4::apply(&turned, &mut expected);
    }
    user.starts_with(&expected)
}

fn needs_password() -> Error {
    Error::Unsupported("cifrado: el documento necesita contraseña".into())
}

/// Algoritmo 2.A de ISO 32000-2: la clave de las revisiones 5 y 6, con la
/// contraseña vacía de usuario o, si no abre, de propietario.
fn modern_key(dict: &Dict, revision: i64, deref: &mut Deref<'_>) -> Result<Vec<u8>, Error> {
    let user = string(dict, b"U", 48, deref)?;
    if let Some(key) = unwrap_key(dict, revision, &user, &[], (b"UE", deref))? {
        return Ok(key);
    }
    let owner = string(dict, b"O", 48, deref)?;
    // El propietario mezcla además la `/U` entera.
    unwrap_key(dict, revision, &owner, &user[..48], (b"OE", deref))?.ok_or_else(needs_password)
}

/// La clave del fichero envuelta en `entry` si la contraseña vacía casa con
/// `record`, que es `/U` o `/O`.
fn unwrap_key(
    dict: &Dict,
    revision: i64,
    record: &[u8],
    user: &[u8],
    (entry, deref): (&[u8], &mut Deref<'_>),
) -> Result<Option<Vec<u8>>, Error> {
    let (check, salts) = record.split_at(32);
    let (validation, wrap) = salts.split_at(8);
    if password_hash(revision, validation, user) != check {
        return Ok(None);
    }
    let intermediate = password_hash(revision, &wrap[..8], user);
    let mut key = string(dict, entry, 32, deref)?;
    Aes::decryptor(&intermediate).cbc_decrypt(&[0; 16], &mut key);
    Ok(Some(key))
}

/// Resumen de la contraseña vacía con su sal: SHA-256 en la revisión 5 y el
/// algoritmo 2.B en la 6. `user` es `/U` al probar la de propietario.
fn password_hash(revision: i64, salt: &[u8], user: &[u8]) -> Vec<u8> {
    let mut hash = sha256(&[salt, user].concat());
    if revision == 5 {
        return hash;
    }
    let mut round = 0u32;
    loop {
        let mut block = [hash.as_slice(), user].concat().repeat(64);
        let (key, rest) = hash.split_at(16);
        let mut iv = [0u8; 16];
        iv.copy_from_slice(&rest[..16]);
        Aes::encryptor(key).cbc_encrypt(&iv, &mut block);
        // Como 256 ≡ 1 (mod 3), el resto del número es el de la suma de bytes.
        let selector = block[..16].iter().map(|&b| u32::from(b)).sum::<u32>() % 3;
        hash = match selector {
            0 => sha256(&block),
            1 => sha384(&block),
            _ => sha512(&block),
        };
        round += 1;
        let last = block.last().map_or(0, |&b| u32::from(b));
        if round >= 64 && last <= round - 32 {
            break;
        }
    }
    hash.truncate(32);
    hash
}
