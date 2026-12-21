//! Propiedades del motor: recuperación de ángulo, entradas extremas,
//! determinismo entre hilos y cercanía a la identidad en páginas rectas.

use pliego_motor::synthetic::{Spec, Style, generate};
use pliego_motor::{
    Adjustments, Error, Override, Raster, Resample, Settings, analyze_page, analyze_page_with,
    register, restore, restore_page, restore_with,
};

fn flat(width: u32, height: u32, rgb: [u8; 3]) -> Raster {
    Raster {
        width,
        height,
        rgb: (0..width * height).flat_map(|_| rgb).collect(),
    }
}

fn noise(width: u32, height: u32, seed: u64) -> Raster {
    let mut state = seed;
    let rgb = (0..width * height * 3)
        .map(|_| {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (state >> 56) as u8
        })
        .collect();
    Raster { width, height, rgb }
}

fn psnr(a: &Raster, b: &Raster) -> f64 {
    assert_eq!((a.width, a.height), (b.width, b.height));
    let sq: f64 = a
        .rgb
        .iter()
        .zip(&b.rgb)
        .map(|(&x, &y)| (f64::from(x) - f64::from(y)).powi(2))
        .sum();
    if sq == 0.0 {
        99.0
    } else {
        10.0 * (255.0 * 255.0 / (sq / a.rgb.len() as f64)).log10()
    }
}

#[test]
fn el_barrido_de_angulos_se_recupera() {
    // Un giro horario `skew` se mide como `-skew`. El error de la medida está
    // por debajo del paso de 0,01 grados con que el original redondea.
    for (n, style) in [Style::Text, Style::Ruled, Style::Illustration, Style::Mixed]
        .into_iter()
        .enumerate()
    {
        for k in 0..=10 {
            let skew = -5.0 + k as f64;
            let skew = if skew == 0.0 { 0.35 } else { skew };
            let mut spec = Spec::new(540, 720, style, 40 + (n * 11 + k) as u64);
            spec.skew = skew;
            spec.shadow = 0.4;
            spec.noise = 2.0;
            let page = generate(&spec).scan;
            let a = analyze_page(&page).expect("medir");
            let error = (f64::from(a.angle) + skew).abs();
            assert!(
                error <= 0.06,
                "{style:?} giro {skew}: medido {} (error {error})",
                a.angle
            );
        }
    }
}

#[test]
fn las_fotografias_se_miden_con_el_giro_real() {
    for (k, skew) in [-4.0f64, 1.5, 4.5].into_iter().enumerate() {
        let mut spec = Spec::new(700, 900, Style::Text, 70 + k as u64);
        spec.skew = skew;
        spec.noise = 2.0;
        spec.desk = Some(pliego_motor::synthetic::Desk {
            perspective: 0.1,
            fill: 0.84,
        });
        let page = generate(&spec);
        let a = analyze_page(&page.scan).expect("medir");
        assert!(a.capture.is_some(), "debe detectar la hoja sobre la mesa");
        assert!(
            (f64::from(a.angle) + page.angle).abs() < 0.4,
            "giro {} medido {}",
            page.angle,
            a.angle
        );
    }
}

#[test]
fn entradas_extremas_no_hacen_panico() {
    let cases = [
        flat(1, 1, [255, 255, 255]),
        flat(1, 1, [0, 0, 0]),
        noise(2, 3, 1),
        flat(64, 64, [255, 255, 255]),
        flat(64, 64, [0, 0, 0]),
        flat(300, 400, [255, 255, 255]),
        flat(300, 400, [0, 0, 0]),
        noise(300, 400, 2),
        noise(1, 3000, 3),
        noise(3000, 1, 4),
        noise(5, 800, 5),
        noise(800, 5, 6),
        flat(2000, 7, [200, 190, 170]),
    ];
    let options = Adjustments::default();
    for page in &cases {
        let a = analyze_page(page).expect("medir");
        assert!(a.angle.is_finite() && a.shift.is_finite() && a.unrotated_shift.is_finite());
        let out = restore_page(page, &options, &Override::default()).expect("restaurar");
        assert_eq!(out.rgb.len(), out.width as usize * out.height as usize * 3);
        assert!(out.width >= 1 && out.height >= 1);
        // Ajustes manuales y análisis de otra página, también extremos.
        for angle in [89.0f32, -179.0, 1000.0, f32::NAN, f32::INFINITY] {
            for shift in [0.0f32, 500.0, -500.0, f32::NAN] {
                let manual = Override {
                    angle: Some(angle),
                    shift: Some(shift),
                };
                let layout = register(std::slice::from_ref(&a), &[(page.width, page.height)]);
                let out = restore(page, &a, &options, &manual, layout.first()).expect("restaurar");
                assert_eq!(out.rgb.len(), out.width as usize * out.height as usize * 3);
            }
        }
    }
}

#[test]
fn un_giro_enorme_se_acota_sin_panico() {
    let mut spec = Spec::new(300, 400, Style::Text, 9);
    spec.skew = 40.0;
    spec.noise = 2.0;
    let page = generate(&spec).scan;
    let out =
        restore_page(&page, &Adjustments::default(), &Override::default()).expect("restaurar");
    assert_eq!((out.width, out.height), (300, 400));
    let extreme = Adjustments {
        strength: 1e9,
        sharpen: 1e9,
        contrast: -1e9,
        deyellow: f32::NAN,
        ..Adjustments::default()
    };
    restore_page(&page, &extreme, &Override::default()).expect("restaurar");
}

#[test]
fn las_dimensiones_invalidas_son_errores() {
    let empty = Raster {
        width: 0,
        height: 5,
        rgb: vec![],
    };
    assert_eq!(analyze_page(&empty).err(), Some(Error::EmptyImage));
    let empty = Raster {
        width: 5,
        height: 0,
        rgb: vec![],
    };
    assert_eq!(
        restore_page(&empty, &Adjustments::default(), &Override::default()).err(),
        Some(Error::EmptyImage)
    );
    let short = Raster {
        width: 4,
        height: 4,
        rgb: vec![0; 47],
    };
    assert_eq!(
        analyze_page(&short).err(),
        Some(Error::BadLength {
            expected: 48,
            found: 47
        })
    );
    let long = Raster {
        width: 4,
        height: 4,
        rgb: vec![0; 49],
    };
    assert!(restore_page(&long, &Adjustments::default(), &Override::default()).is_err());
    let huge = Raster {
        width: u32::MAX,
        height: u32::MAX,
        rgb: vec![],
    };
    assert!(analyze_page(&huge).is_err());
    assert!(Error::EmptyImage.to_string().contains("cero"));
}

#[test]
fn el_resultado_no_depende_del_numero_de_hilos() {
    let mut spec = Spec::new(600, 800, Style::Mixed, 21);
    spec.skew = 2.7;
    spec.shadow = 0.5;
    spec.stain = 0.5;
    spec.noise = 3.0;
    spec.bleed = 0.1;
    let page = generate(&spec).scan;
    let options = Adjustments {
        contrast: 20.0,
        deyellow: 30.0,
        ..Adjustments::default()
    };
    for resample in [
        Resample::Bilinear,
        Resample::Mitchell,
        Resample::CatmullRom,
        Resample::Lanczos3,
    ] {
        let reference = Settings {
            threads: 1,
            resample,
            ..Settings::default()
        };
        let a1 = analyze_page_with(&page, &reference).expect("medir");
        let r1 = restore_with(&page, &a1, &options, &Override::default(), None, &reference)
            .expect("restaurar");
        for threads in [2, 3, 7, 16] {
            let s = Settings {
                threads,
                ..reference
            };
            let a = analyze_page_with(&page, &s).expect("medir");
            assert_eq!(a.angle.to_bits(), a1.angle.to_bits());
            assert_eq!(a.shift.to_bits(), a1.shift.to_bits());
            assert_eq!(
                a.stock.as_ref().map(|s| &s.field),
                a1.stock.as_ref().map(|s| &s.field)
            );
            let r = restore_with(&page, &a, &options, &Override::default(), None, &s)
                .expect("restaurar");
            assert_eq!(r, r1, "{resample:?} con {threads} hilos");
        }
    }
}

#[test]
fn restaurar_una_pagina_limpia_y_recta_cambia_poco() {
    for style in [Style::Text, Style::Ruled, Style::Illustration] {
        let spec = Spec::new(600, 800, style, 5);
        let page = generate(&spec).truth;
        let a = analyze_page(&page).expect("medir");
        assert_eq!(a.angle, 0.0, "{style:?}");
        let options = Adjustments {
            center: false,
            match_margins: false,
            ..Adjustments::default()
        };
        let out = restore(&page, &a, &options, &Override::default(), None).expect("restaurar");
        let quality = psnr(&out, &page);
        assert!(quality > 30.0, "{style:?}: PSNR {quality}");
        let identity = Adjustments {
            clean: false,
            sharpen: 0.0,
            show_through: false,
            ..options
        };
        let out = restore(&page, &a, &identity, &Override::default(), None).expect("restaurar");
        assert!(
            psnr(&out, &page) > 45.0 || out == page,
            "{style:?}: sin retoque debe ser casi la identidad"
        );
    }
}

#[test]
fn la_reduccion_a_1440_conserva_el_giro() {
    let mut spec = Spec::new(1800, 2400, Style::Text, 33);
    spec.skew = -2.0;
    spec.noise = 2.0;
    let page = generate(&spec).scan;
    let a = analyze_page(&page).expect("medir");
    assert!(
        (f64::from(a.angle) - 2.0).abs() < 0.06,
        "medido {}",
        a.angle
    );
}
