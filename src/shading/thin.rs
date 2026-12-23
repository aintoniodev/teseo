//! Retículas (tipo 5) que no caben: se leen por filas y se quedan una de cada
//! `k` filas y columnas, con los bordes, sin descomprimir más que una fila.

use crate::error::Error;
use std::io::Read;

/// Vértices de todas las retículas de una página antes de diezmar. La página
/// válida más densa medida tiene 18 millones; esto son 235 MB.
pub(crate) const MAX_PAGE_VERTICES: usize = 1 << 25;
/// A lo que se diezma: unos dos por píxel de una página de 1000 px.
const MOST_THINNED: usize = 1 << 21;
/// Lo que conserva cada retícula aunque la página ya haya gastado los suyos.
pub(super) const LEAST_THINNED: usize = 1 << 16;
/// Vértices de una fila como mucho.
const MAX_COLUMNS: usize = 1 << 22;

/// Los vértices a los que se reduce una retícula con sitio para `room`.
pub(super) fn budget(room: usize) -> usize {
    room.clamp(LEAST_THINNED, MOST_THINNED)
}

/// Las columnas que quedan de `width` saltando de `step` en `step`.
fn kept(width: usize, step: usize) -> Vec<usize> {
    let mut columns: Vec<usize> = (0..width).step_by(step).collect();
    if columns.last() != Some(&(width - 1)) {
        columns.push(width - 1);
    }
    columns
}

/// Lee las filas de `width` vértices de `size` bytes y devuelve las que quedan,
/// con a lo sumo unos `most` vértices, y cuántas columnas tienen.
pub(super) fn thin(
    mut reader: impl Read,
    (width, size): (usize, usize),
    most: usize,
) -> Result<(Vec<u8>, usize), Error> {
    if !(2..=MAX_COLUMNS).contains(&width) {
        return Err(Error::Unsupported("retícula demasiado ancha".into()));
    }
    let mut row = vec![0u8; width * size];
    let mut step = 1;
    let mut columns = kept(width, step);
    let mut out: Vec<u8> = Vec::new();
    let mut rows = 0usize;
    let mut last_kept = true;
    while read_row(&mut reader, &mut row, size)? {
        last_kept = rows.is_multiple_of(step);
        if last_kept {
            take(&row, &columns, size, &mut out);
        }
        rows += 1;
        while out.len() / size > most && step < width.max(rows) {
            step *= 2;
            let wider = kept(width, step);
            out = halve(&out, (&columns, &wider), size);
            columns = wider;
            last_kept = (rows - 1).is_multiple_of(step);
        }
    }
    if rows < 2 {
        return Err(Error::Invalid("malla tipo 5 sin dos filas".into()));
    }
    if !last_kept {
        // La última fila cierra la malla aunque no toque.
        take(&row, &columns, size, &mut out);
    }
    Ok((out, columns.len()))
}

fn take(row: &[u8], columns: &[usize], size: usize, out: &mut Vec<u8>) {
    for &column in columns {
        out.extend_from_slice(&row[column * size..(column + 1) * size]);
    }
}

/// Deja una fila de cada dos y, de ellas, las columnas de `wider`.
fn halve(out: &[u8], (columns, wider): (&[usize], &[usize]), size: usize) -> Vec<u8> {
    let picks: Vec<usize> = wider
        .iter()
        .filter_map(|column| columns.binary_search(column).ok())
        .collect();
    let mut halved = Vec::with_capacity(out.len() / 3);
    for row in out.chunks_exact(columns.len() * size).step_by(2) {
        take(row, &picks, size, &mut halved);
    }
    halved
}

/// La fila siguiente; `false` al final del flujo. Los bytes que sobran sin
/// llegar a un vértice de `size` no cuentan.
fn read_row(reader: &mut impl Read, row: &mut [u8], size: usize) -> Result<bool, Error> {
    let mut filled = 0;
    while filled < row.len() {
        match reader.read(&mut row[filled..]) {
            Ok(0) if filled < size => return Ok(false),
            Ok(0) => return Err(Error::Invalid("filas incompletas en malla tipo 5".into())),
            Ok(n) => filled += n,
            Err(error) => return Err(Error::Invalid(format!("malla truncada: {error}"))),
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Cada vértice lleva su columna y su fila.
    fn grid(width: u8, height: u8) -> Vec<u8> {
        (0..height)
            .flat_map(|y| (0..width).flat_map(move |x| [x, y]))
            .collect()
    }

    #[test]
    fn keeps_the_edges_and_a_regular_lattice() {
        for (width, height, most) in [(100, 100, 700), (7, 200, 50), (200, 3, 20)] {
            let data = grid(width, height);
            let (out, columns) = thin(&data[..], (width.into(), 2), most).unwrap();
            let rows = out.len() / 2 / columns;
            assert!(rows >= 2 && columns >= 2);
            assert!(rows * columns <= 2 * most, "{columns}x{rows}");
            let corner = |i: usize| [out[2 * i], out[2 * i + 1]];
            assert_eq!(corner(0), [0, 0]);
            assert_eq!(corner(columns - 1), [width - 1, 0]);
            assert_eq!(corner(rows * columns - 1), [width - 1, height - 1]);
            // Todas las filas tienen las mismas columnas.
            for row in out.chunks(2 * columns) {
                assert!(
                    row.chunks(2)
                        .map(|v| v[0])
                        .eq(out[..2 * columns].iter().copied().step_by(2))
                );
            }
        }
    }

    #[test]
    fn a_small_lattice_is_left_alone() {
        let data = grid(10, 10);
        let (out, columns) = thin(&data[..], (10, 2), 1000).unwrap();
        assert_eq!((out, columns), (data, 10));
    }

    #[test]
    fn incomplete_rows_are_invalid() {
        assert!(thin(&[0u8; 30][..], (4, 2), 100).is_err());
    }

    #[test]
    fn a_mesh_over_the_room_is_thinned_and_not_rejected() {
        use crate::content::deferred::tests::{file, stream, zlib};
        use crate::shading::{Shading, ShadingKind};
        let (width, height) = (300u32, 400u32);
        let data: Vec<u8> = (0..width * height)
            .flat_map(|i| [(i % width % 256) as u8, (i / width % 256) as u8, 128])
            .collect();
        let dict = format!(
            "/ShadingType 5 /ColorSpace /DeviceGray /BitsPerCoordinate 8 /BitsPerComponent 8 \
             /Decode [0 255 0 255 0 1] /VerticesPerRow {width} /Filter /FlateDecode"
        );
        let body = stream(&dict, &zlib(&data));
        let pdf = file("", b"", "<< >>", &[body]);
        let doc = crate::document::Document::from_bytes(pdf).unwrap();
        let object = crate::syntax::Obj::Ref(crate::syntax::ObjRef { num: 5, r#gen: 0 });
        let size = |room| match Shading::parse_within(&doc, &object, room).unwrap().kind {
            ShadingKind::LatticeMesh { columns, rows, .. } => columns * rows,
            _ => panic!("no es una retícula"),
        };
        assert_eq!(size(width as usize * height as usize), width * height);
        assert!(size(1000) <= 1 << 16, "{}", size(1000));
    }

    /// Sin filtro, con dos filtros, con bytes de sobra al final o cuando la
    /// página ya gastó su tope: se dibuja como antes.
    #[test]
    fn any_filter_is_thinned_and_a_small_lattice_is_left_whole() {
        use crate::content::deferred::tests::{file, stream, zlib};
        use crate::shading::{Shading, ShadingKind};
        let data: Vec<u8> = (0..300u32 * 400)
            .flat_map(|i| [(i % 300 % 256) as u8, (i / 300 % 256) as u8, 128])
            .collect();
        let hex: String = zlib(&data).iter().map(|b| format!("{b:02x}")).collect();
        let tail = [&data[..], b"\n"].concat();
        let cases = [
            ("", data.clone()),
            ("", tail),
            ("/Filter [/ASCIIHexDecode /FlateDecode]", hex.into_bytes()),
        ];
        for (filter, body) in cases {
            let dict = format!(
                "/ShadingType 5 /ColorSpace /DeviceGray /BitsPerCoordinate 8 \
                 /BitsPerComponent 8 /Decode [0 255 0 255 0 1] /VerticesPerRow 300 {filter}"
            );
            let pdf = file("", b"", "<< >>", &[stream(&dict, &body)]);
            let doc = crate::document::Document::from_bytes(pdf).unwrap();
            let object = crate::syntax::Obj::Ref(crate::syntax::ObjRef { num: 5, r#gen: 0 });
            let size = |room| match Shading::parse_within(&doc, &object, room).unwrap().kind {
                ShadingKind::LatticeMesh { columns, rows, .. } => columns * rows,
                _ => panic!("no es una retícula"),
            };
            assert_eq!(size(1 << 20), 120_000, "{filter}");
            assert!(size(0) <= 1 << 16, "{filter}: {}", size(0));
        }
        let small = stream(
            "/ShadingType 5 /ColorSpace /DeviceGray /BitsPerCoordinate 8 \
             /BitsPerComponent 8 /Decode [0 255 0 255 0 1] /VerticesPerRow 2",
            &[0; 12],
        );
        let pdf = file("", b"", "<< >>", &[small]);
        let doc = crate::document::Document::from_bytes(pdf).unwrap();
        let object = crate::syntax::Obj::Ref(crate::syntax::ObjRef { num: 5, r#gen: 0 });
        assert!(Shading::parse_within(&doc, &object, 0).is_ok());
    }
}
