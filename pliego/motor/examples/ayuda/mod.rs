//! Lectura y escritura de PPM (P6) compartida por los ejemplos.
#![allow(dead_code)]

use pliego_motor::Raster;

pub fn read_ppm(path: &str) -> Raster {
    let bytes = std::fs::read(path).unwrap_or_else(|e| panic!("{path}: {e}"));
    let mut pos = 0;
    let mut token = || {
        while pos < bytes.len() && (bytes[pos] as char).is_whitespace() {
            pos += 1;
        }
        let start = pos;
        while pos < bytes.len() && !(bytes[pos] as char).is_whitespace() {
            pos += 1;
        }
        String::from_utf8_lossy(&bytes[start..pos]).into_owned()
    };
    assert_eq!(token(), "P6", "{path}: no es un P6");
    let width: u32 = token().parse().expect("ancho");
    let height: u32 = token().parse().expect("alto");
    let _max = token();
    let data = bytes[pos + 1..].to_vec();
    Raster {
        width,
        height,
        rgb: data,
    }
}

pub fn write_ppm(path: &str, raster: &Raster) {
    let mut bytes = format!("P6\n{} {}\n255\n", raster.width, raster.height).into_bytes();
    bytes.extend_from_slice(&raster.rgb);
    std::fs::write(path, bytes).unwrap_or_else(|e| panic!("{path}: {e}"));
}
