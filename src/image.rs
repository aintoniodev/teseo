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
        let esperado = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(3))
            .ok_or_else(|| Error::Invalid("dimensiones de imagen desbordadas".into()))?;
        if rgb.len() != esperado {
            return Err(Error::Invalid(format!(
                "la imagen mide {} bytes y se esperaban {esperado}",
                rgb.len()
            )));
        }
        Ok(Self { width, height, rgb })
    }

    /// Indica si todos los píxeles tienen el mismo color.
    pub fn is_uniform(&self) -> bool {
        let Some(primero) = self.rgb.get(..3) else {
            return true;
        };
        self.rgb
            .as_chunks::<3>()
            .0
            .iter()
            .all(|p| p.as_slice() == primero)
    }
}

/// Indica si todos los píxeles de la imagen tienen el mismo color.
pub fn is_uniform(image: &Image) -> bool {
    image.is_uniform()
}

/// Escribe una imagen en PPM binario P6 con valor máximo 255.
pub fn write_ppm(path: impl AsRef<Path>, image: &Image) -> Result<(), Error> {
    let esperado = (image.width as usize)
        .checked_mul(image.height as usize)
        .and_then(|n| n.checked_mul(3))
        .ok_or_else(|| Error::Invalid("dimensiones de imagen desbordadas".into()))?;
    if image.rgb.len() != esperado {
        return Err(Error::Invalid(format!(
            "la imagen mide {} bytes y se esperaban {esperado}",
            image.rgb.len()
        )));
    }
    let mut datos = Vec::with_capacity(esperado + 32);
    datos.extend_from_slice(format!("P6\n{} {}\n255\n", image.width, image.height).as_bytes());
    datos.extend_from_slice(&image.rgb);
    fs::write(path.as_ref(), datos)?;
    Ok(())
}

/// Lee un PPM binario P6 con valor máximo 255. Admite comentarios con `#`.
pub fn read_ppm(path: impl AsRef<Path>) -> Result<Image, Error> {
    let datos = fs::read(path.as_ref())?;
    read_ppm_bytes(&datos)
}

fn read_ppm_bytes(datos: &[u8]) -> Result<Image, Error> {
    let mut pos = 0usize;
    let mut campos: Vec<&[u8]> = Vec::with_capacity(4);
    while campos.len() < 4 {
        pos = saltar_blancos_y_comentarios(datos, pos)?;
        if pos >= datos.len() {
            return Err(Error::Invalid("cabecera PPM incompleta".into()));
        }
        let inicio = pos;
        while pos < datos.len() && !datos[pos].is_ascii_whitespace() && datos[pos] != b'#' {
            pos += 1;
        }
        campos.push(&datos[inicio..pos]);
    }
    if campos[0] != b"P6" {
        return Err(Error::Invalid("el archivo no es PPM P6".into()));
    }
    let width = parse_campo(campos[1], "ancho")?;
    let height = parse_campo(campos[2], "alto")?;
    let maxval = parse_campo(campos[3], "valor máximo")?;
    if maxval != 255 {
        return Err(Error::Invalid(format!(
            "valor máximo PPM no admitido: {maxval}"
        )));
    }
    if pos >= datos.len() || !datos[pos].is_ascii_whitespace() {
        return Err(Error::Invalid(
            "falta el separador de la cabecera PPM".into(),
        ));
    }
    if datos[pos] == b'\r' && datos.get(pos + 1) == Some(&b'\n') {
        pos += 2;
    } else {
        pos += 1;
    }
    let esperado = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(3))
        .ok_or_else(|| Error::Invalid("dimensiones de imagen desbordadas".into()))?;
    if datos.len().saturating_sub(pos) != esperado {
        return Err(Error::Invalid(format!(
            "el PPM tiene {} bytes de datos y se esperaban {esperado}",
            datos.len().saturating_sub(pos)
        )));
    }
    Image::new(width, height, datos[pos..].to_vec())
}

fn saltar_blancos_y_comentarios(datos: &[u8], mut pos: usize) -> Result<usize, Error> {
    loop {
        while pos < datos.len() && datos[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos < datos.len() && datos[pos] == b'#' {
            while pos < datos.len() && datos[pos] != b'\n' {
                pos += 1;
            }
            continue;
        }
        return Ok(pos);
    }
}

fn parse_campo(campo: &[u8], nombre: &str) -> Result<u32, Error> {
    let texto = std::str::from_utf8(campo)
        .map_err(|_| Error::Invalid(format!("{nombre} del PPM no es texto")))?;
    let valor: u32 = texto
        .parse()
        .map_err(|_| Error::Invalid(format!("{nombre} del PPM no es un entero")))?;
    if valor == 0 {
        return Err(Error::Invalid(format!("{nombre} del PPM es cero")));
    }
    Ok(valor)
}

#[cfg(test)]
mod tests {
    use super::{Image, read_ppm, write_ppm};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn ruta(nombre: &str) -> PathBuf {
        static N: AtomicUsize = AtomicUsize::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "teseo-image-{}-{}-{nombre}.ppm",
            std::process::id(),
            n
        ))
    }

    #[test]
    fn ida_y_vuelta_con_comentarios() {
        let img = Image {
            width: 2,
            height: 1,
            rgb: vec![1, 2, 3, 250, 251, 252],
        };
        let ruta = ruta("ida");
        write_ppm(&ruta, &img).unwrap();
        assert_eq!(read_ppm(&ruta).unwrap(), img);
        std::fs::write(
            &ruta,
            b"P6\n# comentario\n2 1\n# otro\n255\n\x01\x02\x03\xfa\xfb\xfc",
        )
        .unwrap();
        assert_eq!(read_ppm(&ruta).unwrap(), img);
        std::fs::remove_file(&ruta).unwrap();
    }

    #[test]
    fn detecta_uniforme() {
        let uniforme = Image {
            width: 2,
            height: 2,
            rgb: vec![7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7],
        };
        assert!(uniforme.is_uniform());
        assert!(Image::default().is_uniform());
        let distinta = Image {
            width: 2,
            height: 1,
            rgb: vec![7, 7, 7, 8, 7, 7],
        };
        assert!(!distinta.is_uniform());
    }

    #[test]
    fn rechaza_ppm_invalido() {
        let ruta = ruta("malo");
        for datos in [
            &b"P3\n1 1\n255\n1 2 3"[..],
            &b"P6\n1 1\n65535\n\0\0\0\0\0\0"[..],
            &b"P6\n1 1\n255\n\0\0"[..],
            &b"P6\n0 1\n255\n"[..],
        ] {
            std::fs::write(&ruta, datos).unwrap();
            assert!(read_ppm(&ruta).is_err(), "datos aceptados: {datos:?}");
        }
        std::fs::remove_file(&ruta).unwrap();
    }

    #[test]
    fn write_ppm_comprueba_longitud() {
        let mala = Image {
            width: 2,
            height: 2,
            rgb: vec![0; 3],
        };
        let ruta = ruta("longitud");
        assert!(write_ppm(&ruta, &mala).is_err());
    }
}
