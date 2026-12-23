//! Pruebas de las fuentes incluidas.

use super::*;

fn all_faces() -> Vec<Faces> {
    let mut faces = vec![
        Faces::sans_bold(),
        Faces::condensed(false),
        Faces::condensed(true),
    ];
    for bold in [false, true] {
        faces.extend([Faces::serif(bold, false), Faces::serif(bold, true)]);
    }
    faces.into_iter().map(Result::unwrap).collect()
}

fn width(faces: &Faces, c: char) -> f64 {
    let gid = faces.by_unicode(u32::from(c)).unwrap();
    let box_ = faces.outline(gid).unwrap().0.bbox().unwrap();
    box_.x1() - box_.x0()
}

#[test]
fn every_tex_gyre_face_draws_its_latin() {
    for faces in all_faces() {
        for c in "AEOgqy0579&@éÑŁ€—“”ﬁ".chars() {
            let gid = faces.by_unicode(u32::from(c)).unwrap();
            assert!(matches!(gid, Gid::Main(_)), "{c}");
            assert!(!faces.outline(gid).unwrap().0.is_empty(), "{c}");
            assert!(faces.advance(gid) > 0.0, "{c}");
        }
        // Los nombres propios del programa también sirven.
        assert!(faces.by_name(b"Aacute").is_some());
    }
}

#[test]
fn termes_has_the_advances_of_times() {
    let advance = |bold, italic, c: char| {
        let faces = Faces::serif(bold, italic).unwrap();
        faces.advance(faces.by_unicode(u32::from(c)).unwrap())
    };
    assert!((advance(false, false, 'W') - 0.944).abs() < 1e-9);
    assert!((advance(true, false, 'W') - 1.0).abs() < 1e-9);
    assert!((advance(false, true, 'W') - 0.833).abs() < 1e-9);
    assert!((advance(true, true, 'W') - 0.889).abs() < 1e-9);
}

#[test]
fn what_termes_lacks_comes_from_the_spare_face_and_is_synthesised() {
    let faces = Faces::serif(true, true).unwrap();
    for c in "Жяάώ".chars() {
        let gid = faces.by_unicode(u32::from(c)).unwrap();
        assert!(matches!(gid, Gid::Spare(_)), "{c}");
        let (path, bold, italic) = faces.outline(gid).unwrap();
        assert!(!path.is_empty() && bold && italic, "{c}");
    }
    let own = faces.by_unicode(u32::from('A')).unwrap();
    let (_, bold, italic) = faces.outline(own).unwrap();
    assert!(!bold && !italic);
}

#[test]
fn bold_is_drawn_and_condensed_is_narrow() {
    let serif = |bold| Faces::serif(bold, false).unwrap();
    assert!(width(&serif(true), 'l') >= width(&serif(false), 'l'));
    assert!(width(&serif(true), 'I') > width(&serif(false), 'I') + 0.02);
    let condensed = Faces::condensed(false).unwrap();
    assert!(width(&condensed, 'O') < 0.85 * width(&Faces::plain().unwrap(), 'O'));
}
