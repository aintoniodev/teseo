//! Registro: un diseño común para las páginas que se parecen.

use crate::alignment::Analysis;
use crate::js::middle;
use crate::types::Bounds;

/// Diseño elegido para una página. Si `valid` es falso la página no tiene
/// diseño propio y `restore` lo trata como si no hubiera registro.
#[derive(Clone, Debug)]
pub struct Registration {
    pub valid: bool,
    pub width: f64,
    pub height: f64,
    pub offset: f64,
    pub size: Option<(f64, f64)>,
    pub photo: bool,
}

impl Registration {
    fn none() -> Registration {
        Registration {
            valid: false,
            width: 1.0,
            height: 1.0,
            offset: 0.0,
            size: None,
            photo: false,
        }
    }
}

struct Metrics {
    width: f64,
    height: f64,
    fit: f64,
    aspect: f64,
    ruled: bool,
    bbox: Bounds,
    print: Bounds,
}

fn dimensions(a: &Analysis) -> Option<Metrics> {
    let (stock, bbox, print) = (a.stock.as_ref()?, a.bbox?, a.print?);
    if a.capture.is_some() {
        return None;
    }
    let frame = stock.frame;
    let fit = 2.3f64.min(1.0 / (frame.right - frame.left).max(frame.bottom - frame.top));
    let width = bbox.right - bbox.left;
    let height = bbox.bottom - bbox.top;
    if width < 0.12 || height < 0.12 {
        return None;
    }
    Some(Metrics {
        width,
        height,
        fit,
        aspect: a.aspect,
        ruled: a.ruled,
        bbox,
        print,
    })
}

fn median(values: &[f64]) -> f64 {
    let mut v = values.to_vec();
    v.sort_by(|a, b| a.total_cmp(b));
    if v.is_empty() {
        return f64::NAN;
    }
    let i = v.len() >> 1;
    if v.len() % 2 == 1 {
        v[i]
    } else {
        (v[i - 1] + v[i]) / 2.0
    }
}

/// Un objetivo para cada diseño recurrente. Una página de título, una viñeta
/// pequeña y un bloque de texto completo nunca se escalan al mismo tamaño.
pub fn register(pages: &[Analysis], sizes: &[(u32, u32)]) -> Vec<Registration> {
    let metrics: Vec<Metrics> = pages.iter().filter_map(dimensions).collect();
    let formats: Vec<(f64, f64)> = sizes.iter().map(|&(w, h)| (w as f64, h as f64)).collect();
    let photos: Vec<f64> = pages
        .iter()
        .filter_map(|p| p.capture.map(|c| c.aspect))
        .collect();
    let mut result = Vec::with_capacity(pages.len());
    for (index, a) in pages.iter().enumerate() {
        let size = formats.get(index).copied();
        if let (Some(capture), Some(bbox)) = (a.capture, a.bbox) {
            let peers: Vec<f64> = photos
                .iter()
                .copied()
                .filter(|r| (r / capture.aspect).ln().abs() < 0.042)
                .collect();
            let ratio = median(&peers);
            let edge = size.map_or(792.0, |s| s.0.max(s.1));
            result.push(Registration {
                valid: true,
                photo: true,
                width: 1.0 / (bbox.right - bbox.left),
                height: 1.0 / (bbox.bottom - bbox.top),
                offset: 0.0,
                size: Some((edge * ratio.min(1.0), edge * (1.0 / ratio).min(1.0))),
            });
            continue;
        }
        let Some(m) = dimensions(a) else {
            result.push(Registration::none());
            continue;
        };
        let (width, height, aspect, bbox, print, fit) =
            (m.width, m.height, m.aspect, m.bbox, m.print, m.fit);
        let peers: Vec<&Metrics> = metrics
            .iter()
            .filter(|o| {
                (o.aspect / aspect - 1.0).abs() < 0.075
                    && o.ruled == m.ruled
                    && ((o.width * o.fit) / (width * fit) - 1.0).abs() < 0.092
                    && ((o.height * o.fit) / (height * fit) - 1.0).abs() < 0.115
            })
            .collect();
        let similar: Vec<(f64, f64)> = match size {
            Some(sz) => formats
                .iter()
                .copied()
                .filter(|s| {
                    (s.0 / sz.0 - 1.0).abs() < 0.055
                        && (s.1 / sz.1 - 1.0).abs() < 0.055
                        && (s.0 / s.1 / aspect - 1.0).abs() < 0.05
                })
                .collect(),
            None => Vec::new(),
        };
        let format = if similar.len() > 1 {
            Some((
                median(&similar.iter().map(|s| s.0).collect::<Vec<_>>()),
                median(&similar.iter().map(|s| s.1).collect::<Vec<_>>()),
            ))
        } else {
            size
        };
        let target_aspect = format.map_or(aspect, |f| f.0 / f.1);
        let ratio = target_aspect / aspect;
        let mut sx = fit / 1f64.max(ratio);
        let mut sy = sx * ratio;
        let repeated = peers.len() >= 2 && width < 0.95 && aspect < 1.14;
        if repeated {
            let target = median(&peers.iter().map(|p| p.width * p.fit).collect::<Vec<_>>());
            sx = target / width;
            sy = sx * ratio;
            if m.ruled {
                let exact =
                    median(&peers.iter().map(|p| p.height * p.fit).collect::<Vec<_>>()) / height;
                if (exact / sy - 1.0).abs() < 0.032 {
                    sy = exact;
                }
            }
        }
        let same_layout = repeated && (height * fit > 0.48 || peers.len() >= 3);
        let stock = a.stock.as_ref();
        let from = if same_layout {
            (bbox.top + bbox.bottom) / 2.0
        } else {
            stock.map_or(0.5, |s| (s.frame.top + s.frame.bottom) / 2.0)
        };
        let dy = (-0.12f64).max(0.12f64.min(0.5 - from));
        let safety = 1f64
            .max((sx * (bbox.right.max(print.right) - bbox.left.min(print.left))) / 0.978)
            .max((sy * (bbox.bottom.max(print.bottom) - bbox.top.min(print.top))) / 0.978);
        sx /= safety;
        sy /= safety;
        let offset = (0.49 / sy - print.bottom.max(bbox.bottom) + 0.5)
            .min(dy.max(-0.49 / sy - print.top.min(bbox.top) + 0.5));
        result.push(Registration {
            valid: true,
            width: sx,
            height: sy,
            offset,
            size: format,
            photo: false,
        });
    }
    let _ = middle;
    result
}
