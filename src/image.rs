//! Imagen RGB y lectura y escritura de PPM binario.

use crate::error::Error;
use std::fs;
use std::path::Path;

/// Imagen RGB de 8 bits por canal, en orden de filas de arriba abajo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub rgb: Vec<u8>,
}

impl Default for Image {
    fn default() -> Self {
        Self::new(0, 0, Vec::new()).expect("imagen vacía válida")
    }
}

impl Image {
    /// Crea una imagen comprobando que `rgb` mide `width * height * 3`.
    pub fn new(width: u32, height: u32, rgb: Vec<u8>) -> Result<Self, Error> {
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(3))
            .ok_or_else(|| Error::Invalid("dimensiones de imagen desbordadas".into()))?;
        if rgb.len() != expected {
            return Err(Error::Invalid(format!(
                "la imagen mide {} bytes y se esperaban {expected}",
                rgb.len()
            )));
        }
        Ok(Self { width, height, rgb })
    }

    /// Indica si todos los píxeles tienen el mismo color.
    pub fn is_uniform(&self) -> bool {
        let Some(first) = self.rgb.get(..3) else {
            return true;
        };
        self.rgb
            .as_chunks::<3>()
            .0
            .iter()
            .all(|p| p.as_slice() == first)
    }
}

/// Toca y libera la memoria de una imagen cuadrada de `side` píxeles: el
/// asignador la reutiliza ya paginada. Con lados enormes no hace nada.
pub fn warm_up(side: u32) {
    let side = side as usize;
    if side <= WARM_SIDE_MAX {
        let buffer = std::hint::black_box(vec![1u8; side * side * 3]);
        std::hint::black_box(&buffer);
    }
}

/// Lado máximo que se toca de antemano.
const WARM_SIDE_MAX: usize = 4096;

/// Indica si todos los píxeles de la imagen tienen el mismo color.
pub fn is_uniform(image: &Image) -> bool {
    image.is_uniform()
}

/// Escribe una imagen en PPM binario P6 con valor máximo 255.
pub fn write_ppm(path: impl AsRef<Path>, image: &Image) -> Result<(), Error> {
    let expected = (image.width as usize)
        .checked_mul(image.height as usize)
        .and_then(|n| n.checked_mul(3))
        .ok_or_else(|| Error::Invalid("dimensiones de imagen desbordadas".into()))?;
    if image.rgb.len() != expected {
        return Err(Error::Invalid(format!(
            "la imagen mide {} bytes y se esperaban {expected}",
            image.rgb.len()
        )));
    }
    let mut data = Vec::with_capacity(expected + 32);
    data.extend_from_slice(format!("P6\n{} {}\n255\n", image.width, image.height).as_bytes());
    data.extend_from_slice(&image.rgb);
    fs::write(path.as_ref(), data)?;
    Ok(())
}

/// Lee un PPM binario P6 con valor máximo 255. Admite comentarios con `#`.
pub fn read_ppm(path: impl AsRef<Path>) -> Result<Image, Error> {
    let data = fs::read(path.as_ref())?;
    read_ppm_bytes(&data)
}

fn read_ppm_bytes(data: &[u8]) -> Result<Image, Error> {
    let mut pos = 0usize;
    let mut fields: Vec<&[u8]> = Vec::with_capacity(4);
    while fields.len() < 4 {
        pos = skip_whitespace_and_comments(data, pos)?;
        if pos >= data.len() {
            return Err(Error::Invalid("cabecera PPM incompleta".into()));
        }
        let start = pos;
        while pos < data.len() && !data[pos].is_ascii_whitespace() && data[pos] != b'#' {
            pos += 1;
        }
        fields.push(&data[start..pos]);
    }
    if fields[0] != b"P6" {
        return Err(Error::Invalid("el archivo no es PPM P6".into()));
    }
    let width = parse_field(fields[1], "ancho")?;
    let height = parse_field(fields[2], "alto")?;
    let maxval = parse_field(fields[3], "valor máximo")?;
    if maxval != 255 {
        return Err(Error::Invalid(format!(
            "valor máximo PPM no admitido: {maxval}"
        )));
    }
    if pos >= data.len() || !data[pos].is_ascii_whitespace() {
        return Err(Error::Invalid(
            "falta el separador de la cabecera PPM".into(),
        ));
    }
    if data[pos] == b'\r' && data.get(pos + 1) == Some(&b'\n') {
        pos += 2;
    } else {
        pos += 1;
    }
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(3))
        .ok_or_else(|| Error::Invalid("dimensiones de imagen desbordadas".into()))?;
    if data.len().saturating_sub(pos) != expected {
        return Err(Error::Invalid(format!(
            "el PPM tiene {} bytes de datos y se esperaban {expected}",
            data.len().saturating_sub(pos)
        )));
    }
    Image::new(width, height, data[pos..].to_vec())
}

fn skip_whitespace_and_comments(data: &[u8], mut pos: usize) -> Result<usize, Error> {
    loop {
        while pos < data.len() && data[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos < data.len() && data[pos] == b'#' {
            while pos < data.len() && data[pos] != b'\n' {
                pos += 1;
            }
            continue;
        }
        return Ok(pos);
    }
}

fn parse_field(field: &[u8], name: &str) -> Result<u32, Error> {
    let text = std::str::from_utf8(field)
        .map_err(|_| Error::Invalid(format!("{name} del PPM no es texto")))?;
    let value: u32 = text
        .parse()
        .map_err(|_| Error::Invalid(format!("{name} del PPM no es un entero")))?;
    if value == 0 {
        return Err(Error::Invalid(format!("{name} del PPM es cero")));
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::{Image, read_ppm, write_ppm};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn path(name: &str) -> PathBuf {
        static N: AtomicUsize = AtomicUsize::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "teseo-image-{}-{}-{name}.ppm",
            std::process::id(),
            n
        ))
    }

    #[test]
    fn round_trip_with_comments() {
        let img = Image {
            width: 2,
            height: 1,
            rgb: vec![1, 2, 3, 250, 251, 252],
        };
        let path = path("ida");
        write_ppm(&path, &img).unwrap();
        assert_eq!(read_ppm(&path).unwrap(), img);
        std::fs::write(
            &path,
            b"P6\n# comentario\n2 1\n# otro\n255\n\x01\x02\x03\xfa\xfb\xfc",
        )
        .unwrap();
        assert_eq!(read_ppm(&path).unwrap(), img);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn detects_uniform() {
        let uniform = Image {
            width: 2,
            height: 2,
            rgb: vec![7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7],
        };
        assert!(uniform.is_uniform());
        assert!(Image::default().is_uniform());
        let different = Image {
            width: 2,
            height: 1,
            rgb: vec![7, 7, 7, 8, 7, 7],
        };
        assert!(!different.is_uniform());
    }

    #[test]
    fn rejects_invalid_ppm() {
        let path = path("malo");
        for data in [
            &b"P3\n1 1\n255\n1 2 3"[..],
            &b"P6\n1 1\n65535\n\0\0\0\0\0\0"[..],
            &b"P6\n1 1\n255\n\0\0"[..],
            &b"P6\n0 1\n255\n"[..],
        ] {
            std::fs::write(&path, data).unwrap();
            assert!(read_ppm(&path).is_err(), "datos aceptados: {data:?}");
        }
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn write_ppm_checks_length() {
        let bad = Image {
            width: 2,
            height: 2,
            rgb: vec![0; 3],
        };
        let path = path("longitud");
        assert!(write_ppm(&path, &bad).is_err());
    }
}
