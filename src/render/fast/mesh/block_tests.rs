use super::*;
use crate::shading::{CompactBuilder, VertexTables};

/// Malla suave con un salto en un vértice de cada siete filas, para que haya
/// tramos en bruto además de tramos con residuos.
fn compact_mesh(cols: usize, rows: usize) -> CompactVertices {
    let mut bytes = Vec::new();
    for row in 0..rows {
        for col in 0..cols {
            let jump = if row % 7 == 3 && col == row % cols {
                9000
            } else {
                0
            };
            let x = (1000 + col * 61 + row * 3 + jump) as u16;
            let y = (40000 - row * 47 + (col * col) % 11) as u16;
            bytes.extend_from_slice(&x.to_be_bytes());
            bytes.extend_from_slice(&y.to_be_bytes());
            bytes.extend_from_slice(&[col as u8, row as u8, 7]);
        }
    }
    let decode = [
        (0.0, 655.35),
        (0.0, 655.35),
        (0.0, 1.0),
        (0.0, 1.0),
        (0.0, 1.0),
    ];
    let builder = CompactBuilder::new(cols);
    // Trozos que parten tramos y filas, entregados del último al primero.
    for (index, chunk) in bytes.chunks(101).enumerate().rev() {
        builder.push_chunk(index as u64 * 101, chunk);
    }
    builder
        .finish(bytes.len(), rows, VertexTables::new(&decode))
        .unwrap()
        .expect("compacta")
}

#[test]
fn packed_extents_give_the_same_boxes_as_the_vertices() {
    // Escalas negativas: el mínimo crudo es el máximo en dispositivo.
    let matrix = Matrix::new(-0.7, 0.0, 0.0, 1.3, 500.0, -20.0);
    for (cells_x, rows) in [(8, 3), (31, 4), (32, 3), (33, 70), (40, 9), (133, 67)] {
        let cols = cells_x + 1;
        let compact = compact_mesh(cols, rows);
        let device = CompactAxisPoints::new(&compact, &matrix).unwrap();
        let blocks = MeshBlocks::build(&device, cols, rows);
        let mut next = 0;
        for (index, bbox) in blocks.levels[0].iter().enumerate() {
            let (start, end) = block_range(cells_x, rows - 1, index);
            assert_eq!(start, next, "{cells_x} celdas, bloque {index}");
            next = end;
            let slow = block_cells_bbox(&device, cols, cells_x, start, end);
            assert_eq!(
                [bbox.min_x, bbox.min_y, bbox.max_x, bbox.max_y],
                [slow.min_x, slow.min_y, slow.max_x, slow.max_y],
                "{cells_x} celdas, bloque {index}"
            );
        }
        assert_eq!(next, cells_x * (rows - 1));
    }
}

/// El rango de píxeles de una caja es exactamente el de los que acepta
/// `box_meets_pixel`, también con bordes sobre enteros y fuera de la tesela.
#[test]
fn met_pixels_matches_the_closed_pixel_test() {
    let edges = [
        -3.0,
        -1.0,
        -0.5,
        0.0,
        0.25,
        1.0,
        1.0 + f32::EPSILON,
        2.5,
        4.0,
        7.75,
        8.0,
        9.0,
        20.0,
    ];
    for (first, count) in [(0usize, 8usize), (4, 4)] {
        for min in edges {
            for max in edges.into_iter().filter(|&max| max >= min) {
                let met: Vec<i64> = (first..first + count)
                    .filter(|&p| box_meets_pixel(&[min, max, 0.0, 0.0], p as f32, 0.0))
                    .map(|p| p as i64)
                    .collect();
                let [lo, hi] = met_pixels(min, max, first, count);
                assert_eq!(
                    (lo..=hi).collect::<Vec<_>>(),
                    met,
                    "{min}..{max} en {first}+{count}"
                );
            }
        }
    }
}
