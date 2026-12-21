//! Comparación con el motor original (papero-engine, commit 1092297).
//!
//! Las páginas son las de `synthetic::golden()`, que el generador produce
//! siempre con los mismos bytes. Las cifras de referencia salen de ejecutar el
//! original en Node sobre esas mismas páginas:
//!
//! ```text
//! cargo run --release -p pliego-motor --example sintetico -- DIR --oro
//! node pliego/motor/oraculo/medir.mjs <checkout> --pixeles DIR/px DIR/oro-*.ppm > o.json
//! node pliego/motor/oraculo/constantes.mjs o.json DIR/px
//! ```
//!
//! Los hashes (FNV-1a de 64 bits sobre los bytes RGB) comprueban que cada
//! etapa de píxeles coincide bit a bit con el original.

use pliego_motor::synthetic::{generate, golden};
use pliego_motor::{
    Adjustments, Override, Raster, Settings, analyze_page, register, restore_page_with,
    restore_with, stages,
};

struct Golden {
    name: &'static str,
    angle: f64,
    shift: f64,
    unrotated_shift: f64,
    review: bool,
    paper: [f64; 3],
    grain: f64,
    bbox: Option<[f64; 4]>,
    print: Option<[f64; 4]>,
    ruled: bool,
    capture: bool,
    aspect: f64,
    layout: Option<[f64; 3]>,
    stages: &'static [(&'static str, u64)],
}

const GOLDEN: &[Golden] = &[
    Golden {
        name: "oro-texto",
        angle: 2.299999952316284,
        shift: 0.10999999940395355,
        unrotated_shift: 0.0,
        review: false,
        paper: [228.0, 219.0, 190.0],
        grain: 3.4,
        bbox: Some([
            0.13111111111111112,
            0.11666666666666667,
            0.8666666666666667,
            0.8883333333333333,
        ]),
        print: Some([
            0.11333333333333333,
            0.10833333333333334,
            0.8866666666666667,
            0.8983333333333333,
        ]),
        ruled: false,
        capture: false,
        aspect: 0.75,
        layout: Some([1.0, 1.0, 0.0]),
        stages: &[
            ("limpio", 0x8d261cc04f5e6d75),
            ("tono", 0x3b5f95f927441a43),
            ("tonoPorDefecto", 0xabe176759f253c52),
        ],
    },
    Golden {
        name: "oro-reglada",
        angle: -1.409999966621399,
        shift: 0.7200000286102295,
        unrotated_shift: 0.6700000166893005,
        review: false,
        paper: [234.0, 228.0, 211.0],
        grain: 3.2381804964729954,
        bbox: Some([
            0.11922038863932893,
            0.07908467709450873,
            0.8663853212773883,
            0.9008174702322423,
        ]),
        print: Some([
            0.10444444444444445,
            0.07166666666666667,
            0.8822222222222222,
            0.9083333333333333,
        ]),
        ruled: true,
        capture: false,
        aspect: 0.75,
        layout: Some([0.9747641492003398, 0.9643932273152469, 0.010048926336624464]),
        stages: &[
            ("limpio", 0x16f5791154af0469),
            ("tono", 0x323e75d3d4c07bc4),
            ("tonoPorDefecto", 0x98048931b16576f4),
            ("restauradoUno", 0x5c099853bff8254d),
        ],
    },
    Golden {
        name: "oro-grabado",
        angle: 0.800000011920929,
        shift: -0.8799999952316284,
        unrotated_shift: -0.6700000166893005,
        review: false,
        paper: [234.0, 228.0, 211.0],
        grain: 2.698178237321516,
        bbox: Some([
            0.1540811064228786,
            0.11086487907465825,
            0.8635353535353535,
            0.8740791666666666,
        ]),
        print: Some([
            0.14222222222222222,
            0.105,
            0.8711111111111111,
            0.8866666666666667,
        ]),
        ruled: true,
        capture: false,
        aspect: 0.75,
        layout: Some([1.0265772498220072, 1.0383368776614201, 0.00752797712933756]),
        stages: &[
            ("limpio", 0x06f494b8191281d2),
            ("tono", 0xc855a7954a319bb3),
            ("tonoPorDefecto", 0x8366231fac0f1d0d),
        ],
    },
    Golden {
        name: "oro-mesa",
        angle: -3.119999885559082,
        shift: 0.0,
        unrotated_shift: 0.0,
        review: false,
        paper: [234.0, 228.0, 210.0],
        grain: 1.975161567408377,
        bbox: Some([0.011697677739306245, 0.0, 0.9883023222606937, 1.0]),
        print: Some([0.011697677739306245, 0.0, 0.9883023222606937, 1.0]),
        ruled: false,
        capture: true,
        aspect: 0.7692307692307693,
        layout: Some([1.0239558101733974, 1.0, 0.0]),
        stages: &[
            ("fotografia", 0xcc7e571d46a9b4a5),
            ("proyectado", 0x91ec727d8d4dd239),
        ],
    },
];

fn fnv(raster: &Raster) -> u64 {
    raster.rgb.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

fn near(a: f64, b: f64, what: &str) {
    assert!(
        (a - b).abs() <= 1e-9 * a.abs().max(1.0),
        "{what}: {a} contra {b}"
    );
}

fn bounds(b: &Option<pliego_motor::Bounds>) -> Option<[f64; 4]> {
    b.as_ref().map(|b| [b.left, b.top, b.right, b.bottom])
}

#[test]
fn medida_y_etapas_coinciden_con_el_original() {
    let pages: Vec<_> = golden()
        .into_iter()
        .map(|(name, spec)| (name, generate(&spec).scan))
        .collect();
    let analyses: Vec<_> = pages
        .iter()
        .map(|(_, p)| analyze_page(p).expect("medir"))
        .collect();
    let sizes: Vec<_> = pages.iter().map(|(_, p)| (p.width, p.height)).collect();
    let layouts = register(&analyses, &sizes);
    let tone = Adjustments {
        contrast: 30.0,
        deyellow: 45.0,
        ..Adjustments::default()
    };
    let flat = Adjustments {
        sharpen: 0.0,
        show_through: false,
        clean: false,
        ..Adjustments::default()
    };
    assert_eq!(GOLDEN.len(), pages.len());
    for (i, g) in GOLDEN.iter().enumerate() {
        let (name, page) = (&pages[i].0, &pages[i].1);
        assert_eq!(*name, g.name);
        let a = &analyses[i];
        near(f64::from(a.angle), g.angle, "ángulo");
        near(f64::from(a.shift), g.shift, "desplazamiento");
        near(
            f64::from(a.unrotated_shift),
            g.unrotated_shift,
            "desplazamiento sin giro",
        );
        assert_eq!(a.review, g.review, "{name}: revisión");
        for k in 0..3 {
            near(a.paper[k], g.paper[k], "papel");
        }
        near(a.stock.as_ref().map_or(-1.0, |s| s.grain), g.grain, "grano");
        for (got, want, what) in [
            (bounds(&a.bbox), g.bbox, "caja"),
            (bounds(&a.print), g.print, "impreso"),
        ] {
            assert_eq!(got.is_some(), want.is_some(), "{name}: {what}");
            if let (Some(got), Some(want)) = (got, want) {
                for k in 0..4 {
                    near(got[k], want[k], what);
                }
            }
        }
        assert_eq!(a.ruled, g.ruled, "{name}: filetes");
        assert_eq!(a.capture.is_some(), g.capture, "{name}: fotografía");
        near(a.aspect, g.aspect, "proporción");
        match (&layouts[i], g.layout) {
            (l, Some(want)) if l.valid => {
                near(l.width, want[0], "ancho del diseño");
                near(l.height, want[1], "alto del diseño");
                near(l.offset, want[2], "desplazamiento del diseño");
            }
            (l, None) => assert!(!l.valid, "{name}: diseño inesperado"),
            (_, Some(_)) => panic!("{name}: falta el diseño"),
        }
        for &(stage, hash) in g.stages {
            let got = match stage {
                "limpio" => stages::clean_page(page, a, 1.0).expect("limpiar"),
                "tono" => stages::tone_page(
                    &stages::clean_page(page, a, 1.0).expect("limpiar"),
                    a,
                    &tone,
                )
                .expect("tono"),
                "tonoPorDefecto" => stages::tone_page(
                    &stages::clean_page(page, a, 1.0).expect("limpiar"),
                    a,
                    &Adjustments::default(),
                )
                .expect("tono"),
                "fotografia" => restore_with(
                    page,
                    a,
                    &Adjustments::default(),
                    &Override::default(),
                    layouts.get(i),
                    &Settings::default(),
                )
                .expect("restaurar"),
                "proyectado" => restore_with(
                    page,
                    a,
                    &flat,
                    &Override::default(),
                    layouts.get(i),
                    &Settings::default(),
                )
                .expect("restaurar"),
                "restauradoUno" => restore_page_with(
                    page,
                    &Adjustments::default(),
                    &Override::default(),
                    &Settings::default(),
                )
                .expect("restaurar"),
                other => panic!("etapa desconocida {other}"),
            };
            assert_eq!(fnv(&got), hash, "{name}: etapa {stage}");
        }
    }
}
