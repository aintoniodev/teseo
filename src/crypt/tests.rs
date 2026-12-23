//! Documentos cifrados de principio a fin. Los vectores salen de una
//! implementación aparte del algoritmo (`hashlib` para los resúmenes y
//! `openssl` para AES), con la contraseña vacía salvo los `_PWD`.

use crate::document::Document;
use crate::error::Error;
use crate::syntax::{Obj, ObjRef};

pub(super) fn hex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
        .collect()
}

const STRING: &[u8] = b"cadena del objeto cinco";
const STREAM: &[u8] = b"flujo del objeto cuatro";

struct Vector {
    /// Diccionario `/Encrypt`.
    encrypt: &'static str,
    id: &'static str,
    /// `STRING` cifrada como del objeto 5 y `STREAM`, del 4.
    string: &'static str,
    stream: &'static str,
}

mod vectors {
    use super::Vector;

    pub(super) const R2: Vector = Vector {
        encrypt: "<< /Filter /Standard /V 1 /R 2 /P -44 /O <c92422687facee686e373f10b5c7d04738053152f7e2ee30e11c69ec442576ab> /U <187e316a6d6bfacf820d281b621224a485e336a9b41f83bf3202ae342ca17bb0> >>",
        id: "ab656a913e976c024a1c0f9151111d17",
        string: "f5c01309059cd236131e3851c8c8c1002afba81a02fb91",
        stream: "742cdb81711e74e770a7dbf012669f64350b5ac736eb7b",
    };
    pub(super) const R3: Vector = Vector {
        encrypt: "<< /Filter /Standard /V 2 /R 3 /P -44 /O <5aa76885b2e53967c3801bb1f410212158fb76648cfa30dc728b5e1b1a5cfd7b> /U <2bf36702ba5e5c06fbf2c9098bdf2b5d00000000000000000000000000000000> /Length 56 >>",
        id: "49ab52b5e611c5dc2d787bc504fa748e",
        string: "785b373e8fba760511ef953b11be775ee97dc935478951",
        stream: "056c5184b2a2a38e67282a51cf064d914f78ef93eae695",
    };
    pub(super) const R4_RC4: Vector = Vector {
        encrypt: "<< /Filter /Standard /V 4 /R 4 /P -44 /O <566fa873ee33c797cd3b904fdadf814afa34df9a38f6ed41b984e2c6da2aa6f5> /U <6972863a20b3bd7c7e0299fa852729c800000000000000000000000000000000> /Length 128 /CF << /StdCF << /CFM /V2 /Length 16 >> >> /StmF /StdCF /StrF /StdCF /EncryptMetadata false >>",
        id: "380454a0bf17af9447ba21928db0fed8",
        string: "bb6729a07d0e96043572b158c94ecbf8726f09d1db7de1",
        stream: "87bdd183c12119b77e22fe5551d43286a24199cbad0991",
    };
    pub(super) const R4_AES: Vector = Vector {
        encrypt: "<< /Filter /Standard /V 4 /R 4 /P -44 /O <566fa873ee33c797cd3b904fdadf814afa34df9a38f6ed41b984e2c6da2aa6f5> /U <ff32aad4505d91f7354daa752d191e6e00000000000000000000000000000000> /Length 128 /CF << /StdCF << /CFM /AESV2 /Length 16 >> >> /StmF /StdCF /StrF /StdCF >>",
        id: "b6cf0a3d9d1a5a4b3a2ddb5304951928",
        string: "38a150a346c30955bd5713391079716049af23d75828e0bb825e4966d5f2c96305d2c7e02f75034a32d035e53fd01744",
        stream: "a7074cc9f256644bea5ada28c50256ef6fd6934f4e4056e0d9ee2b41f57c5295b91a241ee0d77a496d42305e2834ba55",
    };
    pub(super) const R5: Vector = Vector {
        encrypt: "<< /Filter /Standard /V 5 /R 5 /P -44 /O <000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000> /U <36978e7062506160e4c7200fcc8f7048e1757bd470c55174577cba13cb7b39b1dc29dc7255e33620ed833259b456988f> /Length 256 /UE <a23e2854472c02a3d790ba1fb4649f12042e6c5bcfe0c3ad8f6f90ce0a4e4016> /OE <0000000000000000000000000000000000000000000000000000000000000000> /Perms <00000000000000000000000000000000> /CF << /StdCF << /CFM /AESV3 /Length 32 >> >> /StmF /StdCF /StrF /StdCF >>",
        id: "93edf10a348057afd8aac2dc51f0525e",
        string: "055e1118619cc5dcc123fae3b22fa69f7b11d69a7cf8689c8ddf634c3afe816a7b9b49193587bb963a02eaa783306938",
        stream: "e9e66f9cb8fd8f6ef1dac17d0a60f9a21882173902fb17155d8133f4c2889edf8c353b6189adb638085dc92714c91985",
    };
    pub(super) const R6: Vector = Vector {
        encrypt: "<< /Filter /Standard /V 5 /R 6 /P -44 /O <000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000> /U <16ae0c9b72841db564e6f96dbc2ba207e0863bb8f8b52b3f774da12586d21591dae048735e713c4f0157e0d6148fbac3> /Length 256 /UE <99b3fa74e02fbccb8ae0ba9604ac855740d3a81f491177b2d7551b9f299e880a> /OE <0000000000000000000000000000000000000000000000000000000000000000> /Perms <00000000000000000000000000000000> /CF << /StdCF << /CFM /AESV3 /Length 32 >> >> /StmF /StdCF /StrF /StdCF >>",
        id: "245e93a809517e42da458577075a895b",
        string: "c854ded382828478082d4cf8a51722778f721299900686a1bb3ac94f0bbb3d3735c68b30a68b1a0b2ca0134ef3ad860b",
        stream: "38f7b8e883edc6ac0f70d9fb47fb554c007903e242778bbb1bae0dcf6863c373168362b5f9673db1e8e788c29513912f",
    };
    pub(super) const R3_PWD: Vector = Vector {
        encrypt: "<< /Filter /Standard /V 2 /R 3 /P -44 /O <1dbc875bc56ef298f775ab936441800c82e5252de0b0fdc1205823063e56c326> /U <5646a46a8fd4aca6fc98b07345c7195c00000000000000000000000000000000> /Length 128 >>",
        id: "74c1e5493123ca19bf2b5be16cabc5c8",
        string: "0def2586b1ef82c97a176681d2810daf6f8612502abc17",
        stream: "91fc4d41c2c37c05897365aba5270c7e99c9f6398d6786",
    };
    pub(super) const R6_PWD: Vector = Vector {
        encrypt: "<< /Filter /Standard /V 5 /R 6 /P -44 /O <000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000> /U <6d6fddc98c7ee5c1ad39acb3fbcea7f651d525255e2ef2a146a952af51ab841e5fa138b31ae1586980c5700d08ad9ea8> /Length 256 /UE <ceafc9d06e51633c55e56cc773e7c5a72c1e1b84191b3d3ba1eba1efb0da3e03> /OE <0000000000000000000000000000000000000000000000000000000000000000> /Perms <00000000000000000000000000000000> /CF << /StdCF << /CFM /AESV3 /Length 32 >> >> /StmF /StdCF /StrF /StdCF >>",
        id: "34c99d109d0c0c5baee942fee98ed33a",
        string: "a44ed45e67589bb5681df72bb1ec049479059fe4fb74ed41cdfad408e03c364f4f941b07845bebfa3cb52127bcb377a6",
        stream: "f05ce18b36d293e40fa9ac65e3fb5f2c83ee386b18f4d58c67ff6cf91b59c2aa1d4729f69e7c879f58ed9503a385b528",
    };
}

/// PDF con el flujo y la cadena del vector. `extra` añade claves al flujo 4.
fn pdf(v: &Vector, stream: &[u8], extra: &str) -> Vec<u8> {
    let data = stream;
    let mut head = format!("<< /Length {} {extra} >>\nstream\n", data.len()).into_bytes();
    head.extend_from_slice(data);
    head.extend_from_slice(b"\nendstream");
    let objects: [Vec<u8>; 6] = [
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [] /Count 0 >>".to_vec(),
        b"null".to_vec(),
        head,
        format!("[<{0}> << /K <{0}> >> 3 0 R]", v.string).into_bytes(),
        v.encrypt.as_bytes().to_vec(),
    ];
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (i, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend(format!("{} 0 obj\n", i + 1).into_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    out.extend_from_slice(b"xref\n0 7\n0000000000 65535 f \n");
    for offset in offsets {
        out.extend(format!("{offset:010} 00000 n \n").into_bytes());
    }
    let trailer = format!(
        "trailer\n<< /Size 7 /Root 1 0 R /Encrypt 6 0 R /ID [<{0}><{0}>] >>\nstartxref\n{xref}\n%%EOF\n",
        v.id
    );
    out.extend_from_slice(trailer.as_bytes());
    out
}

fn object(doc: &Document, num: u32) -> Obj {
    doc.resolve(ObjRef { num, r#gen: 0 }).unwrap()
}

/// La cadena suelta del objeto 5 y la de su diccionario anidado.
fn plain_strings(doc: &Document) -> [Vec<u8>; 2] {
    let array = object(doc, 5);
    let array = array.as_array().unwrap();
    let nested = array[1].as_dict().unwrap().get(b"K").unwrap();
    [&array[0], nested].map(|obj| match obj {
        Obj::Str(s) => s.to_vec(),
        other => panic!("no es una cadena: {other:?}"),
    })
}

fn plain_stream(doc: &Document) -> Vec<u8> {
    let obj = object(doc, 4);
    let stream = obj.as_stream().unwrap();
    let data = doc.stream_data(stream).unwrap().to_vec();
    // La segunda vez sale de lo guardado.
    assert_eq!(doc.raw_stream(stream).unwrap(), data);
    data
}

fn open(v: &Vector, extra: &str) -> Result<Document, Error> {
    Document::from_bytes(pdf(v, &hex(v.stream), extra))
}

/// Las revisiones 2 a 6, con la clave de 40, 56, 128 y 256 bits.
#[test]
fn every_revision_opens_with_empty_password() {
    use vectors::*;
    for v in [R2, R3, R4_AES, R5, R6] {
        let doc = open(&v, "").unwrap();
        assert_eq!(plain_strings(&doc), [STRING; 2], "{}", v.encrypt);
        assert_eq!(plain_stream(&doc), STREAM, "{}", v.encrypt);
        assert!(matches!(object(&doc, 3), Obj::Null));
    }
    // Las cadenas de `/Encrypt` no se descifran.
    let doc = open(&R2, "").unwrap();
    let dict = object(&doc, 6);
    let Some(Obj::Str(o)) = dict.as_dict().unwrap().get(b"O") else {
        panic!("sin /O");
    };
    assert!(R2.encrypt.contains(&format!("/O <{}>", to_hex(o))));
}

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[test]
fn metadata_and_crypt_filter_exceptions() {
    let v = vectors::R4_RC4;
    let doc = open(&v, "").unwrap();
    assert_eq!(plain_stream(&doc), STREAM);
    // Los metadatos en claro y el filtro `Identity` se entregan tal cual.
    for extra in [
        "/Type /Metadata",
        "/Filter /Crypt",
        "/Filter [/Crypt] /DecodeParms [<< /Name /Identity >>]",
    ] {
        let doc = Document::from_bytes(pdf(&v, STREAM, extra)).unwrap();
        assert_eq!(plain_stream(&doc), STREAM, "{extra}");
    }
    let named = "/Filter /Crypt /DecodeParms << /Name /StdCF >>";
    assert_eq!(plain_stream(&open(&v, named).unwrap()), STREAM);
    // Un filtro de cifrado que no existe no se adivina.
    let doc = open(&v, "/Filter /Crypt /DecodeParms << /Name /Otro >>").unwrap();
    let obj = object(&doc, 4);
    assert!(matches!(
        doc.stream_data(obj.as_stream().unwrap()),
        Err(Error::Unsupported(_))
    ));
}

/// Con `/StmF` y `/StrF` en `Identity`, un flujo aún puede pedir `/StdCF`.
#[test]
fn identity_defaults_still_decrypt_a_named_filter() {
    let mut v = vectors::R4_RC4;
    let encrypt = v.encrypt.replace(
        "/StmF /StdCF /StrF /StdCF",
        "/StmF /Identity /StrF /Identity",
    );
    v.encrypt = encrypt.leak();
    let doc = open(&v, "/Filter /Crypt /DecodeParms << /Name /StdCF >>").unwrap();
    assert_eq!(plain_stream(&doc), STREAM);
}

#[test]
fn user_password_is_reported() {
    for v in [vectors::R3_PWD, vectors::R6_PWD] {
        match open(&v, "") {
            Err(Error::Unsupported(what)) => assert!(what.contains("necesita contraseña")),
            other => panic!("se esperaba el error de contraseña: {}", other.is_ok()),
        }
    }
}

/// El flujo ocupa casi todo el fichero: contarlo una vez por hilo pasaría del
/// tope de lo descifrado.
#[test]
fn threads_asking_for_the_same_stream_share_it() {
    let v = vectors::R3;
    let big = vec![7u8; 8 << 20];
    let doc = Document::from_bytes(pdf(&v, &big, "")).unwrap();
    let obj = object(&doc, 4);
    let stream = obj.as_stream().unwrap();
    let start = std::sync::Barrier::new(8);
    let read = || {
        start.wait();
        doc.raw_stream(stream).unwrap().as_ptr() as usize
    };
    let seen: Vec<usize> = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..8).map(|_| scope.spawn(read)).collect();
        threads.into_iter().map(|t| t.join().unwrap()).collect()
    });
    assert!(seen.iter().all(|&ptr| ptr == seen[0]));
}

#[test]
fn stream_length_with_a_trailing_newline_is_accepted() {
    let v = vectors::R4_AES;
    let mut data = hex(v.stream);
    data.push(b'\n');
    let doc = Document::from_bytes(pdf(&v, &data, "")).unwrap();
    assert_eq!(plain_stream(&doc), STREAM);
}
