//! Reducción de una página a la resolución de medida.

use crate::par;
use crate::types::Img;

/// Lado largo con el que se mide.
pub const MEASURE_EDGE: u32 = 1440;

/// Dimensiones tras reducir a `edge` píxeles el lado largo (sin ampliar).
pub fn reduced_size(w: u32, h: u32, edge: u32) -> (usize, usize) {
    let scale = (edge as f64 / w.max(h) as f64).min(1.0);
    let nw = crate::js::round(w as f64 * scale).max(1.0) as usize;
    let nh = crate::js::round(h as f64 * scale).max(1.0) as usize;
    (nw, nh)
}

/// Pesos de promedio por área: para cada columna de destino, el intervalo de
/// origen que cubre con la fracción de cada píxel.
fn spans(src: usize, dst: usize) -> Vec<(usize, Vec<f32>)> {
    let ratio = src as f64 / dst as f64;
    (0..dst)
        .map(|d| {
            let a = d as f64 * ratio;
            let b = ((d + 1) as f64 * ratio).min(src as f64);
            let first = a.floor() as usize;
            let last = (b.ceil() as usize).min(src).max(first + 1);
            let mut weights = Vec::with_capacity(last - first);
            let mut total = 0.0;
            for i in first..last {
                let cover = ((i + 1) as f64).min(b) - (i as f64).max(a);
                let cover = cover.max(0.0);
                weights.push(cover as f32);
                total += cover;
            }
            if total <= 0.0 {
                weights.fill(0.0);
                weights[0] = 1.0;
                total = 1.0;
            }
            for wv in &mut weights {
                *wv = (*wv as f64 / total) as f32;
            }
            (first, weights)
        })
        .collect()
}

/// Promedio por área (filtro de caja exacto) a RGBA. Si la imagen ya cabe, es
/// una copia.
pub fn reduce(rgb: &[u8], w: usize, h: usize, edge: u32, threads: usize) -> Img {
    let (nw, nh) = reduced_size(w as u32, h as u32, edge);
    if nw == w && nh == h {
        return Img::from_rgb(w, h, rgb);
    }
    let xs = spans(w, nw);
    let ys = spans(h, nh);
    // Primero en horizontal, una fila de origen por tarea.
    // Un solo búfer plano: una página de un píxel de ancho y millones de alto
    // no debe costar una asignación por fila.
    let mut mid = vec![0f32; h * nw * 3];
    par::rows(&mut mid, nw * 3, 16, threads, |y0, chunk| {
        for (ry, line) in chunk.chunks_exact_mut(nw * 3).enumerate() {
            let y = y0 + ry;
            let src = &rgb[y * w * 3..(y + 1) * w * 3];
            for (x, (first, weights)) in xs.iter().enumerate() {
                let (mut r, mut g, mut b) = (0f32, 0f32, 0f32);
                for (k, wv) in weights.iter().enumerate() {
                    let p = (first + k) * 3;
                    r += wv * src[p] as f32;
                    g += wv * src[p + 1] as f32;
                    b += wv * src[p + 2] as f32;
                }
                line[x * 3] = r;
                line[x * 3 + 1] = g;
                line[x * 3 + 2] = b;
            }
        }
    });
    let mut out = Img::new(nw, nh);
    par::rows(&mut out.data, nw * 4, 16, threads, |y0, chunk| {
        for (ry, line) in chunk.chunks_exact_mut(nw * 4).enumerate() {
            let (first, weights) = &ys[y0 + ry];
            for x in 0..nw {
                let (mut r, mut g, mut b) = (0f32, 0f32, 0f32);
                for (k, wv) in weights.iter().enumerate() {
                    let line = &mid[(first + k) * nw * 3..][..nw * 3];
                    r += wv * line[x * 3];
                    g += wv * line[x * 3 + 1];
                    b += wv * line[x * 3 + 2];
                }
                line[x * 4] = crate::js::clamped(r as f64);
                line[x * 4 + 1] = crate::js::clamped(g as f64);
                line[x * 4 + 2] = crate::js::clamped(b as f64);
                line[x * 4 + 3] = 255;
            }
        }
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn una_imagen_pequena_no_cambia() {
        let rgb: Vec<u8> = (0..4 * 3 * 3).map(|i| (i * 7) as u8).collect();
        let img = reduce(&rgb, 4, 3, 1440, 1);
        assert_eq!((img.w, img.h), (4, 3));
        assert_eq!(img.to_rgb(), rgb);
    }

    #[test]
    fn el_promedio_por_area_conserva_los_planos() {
        let rgb = vec![200u8; 100 * 70 * 3];
        let img = reduce(&rgb, 100, 70, 33, 2);
        assert_eq!((img.w, img.h), (33, 23));
        assert!(img.to_rgb().iter().all(|&v| v == 200));
    }

    #[test]
    fn promedia_cajas_exactas() {
        // Cuatro píxeles 0, 100, 100, 200 en una celda de 2 x 2.
        let rgb = [0, 0, 0, 100, 100, 100, 100, 100, 100, 200, 200, 200];
        let img = reduce(&rgb, 2, 2, 1, 1);
        assert_eq!((img.w, img.h), (1, 1));
        assert_eq!(img.data[0], 100);
    }

    #[test]
    fn el_tamano_reducido_nunca_es_cero() {
        assert_eq!(reduced_size(1, 5000, 1440), (1, 1440));
        assert_eq!(reduced_size(5000, 1, 1440), (1440, 1));
        assert_eq!(reduced_size(2880, 1440, 1440), (1440, 720));
    }
}
