//! Color, transparencia e imágenes como llegan en ficheros reales.

use crate::content::images::tests::{page, stream};
use crate::error::Error;
use crate::scene::{ImageData, Op, Scene};
use crate::shading::ShadingKind;

fn axial(space: &str, c1: &str, extra: &[Vec<u8>]) -> Result<Scene, Error> {
    let shading = format!(
        "<< /Shading << /S << /ShadingType 2 /ColorSpace {space} /Coords [0 0 100 0] \
         /Function << /FunctionType 2 /Domain [0 1] /N 1 {c1} >> >> >> >>"
    );
    page(b"/S sh", &shading, extra)
}

fn end_color(scene: &Scene) -> [u8; 3] {
    let shading = &scene.shadings[0];
    assert!(matches!(shading.kind, ShadingKind::Axial { .. }));
    let color = shading.color_at(crate::geom::Point::new(100.0, 0.0));
    color.unwrap().map(|v| (v * 255.0).round() as u8)
}

#[test]
fn shadings_convert_their_color_space() {
    let cmyk = axial("/DeviceCMYK", "/C0 [0 0 0 0] /C1 [0 1 1 0]", &[]).unwrap();
    assert_eq!(end_color(&cmyk), [255, 0, 0]);
    let tint = "<< /FunctionType 2 /Domain [0 1] /N 1 /C0 [1 1 1] /C1 [0 0 1] >>";
    let space = format!("[/DeviceN [/A] /DeviceRGB {tint}]");
    let device_n = axial(&space, "/C0 [0] /C1 [1]", &[]).unwrap();
    assert_eq!(end_color(&device_n), [0, 0, 255]);
}

#[test]
fn broken_shading_paints_nothing() {
    let shading = "<< /Shading << /S << /ShadingType 4 /ColorSpace /DeviceGray /BitsPerFlag 0 \
                   /BitsPerCoordinate 8 /BitsPerComponent 8 /Decode [0 1 0 1 0 1] >> >> >>";
    let scene = page(b"/S sh 0 0 5 5 re f", shading, &[]).unwrap();
    let ops = &scene.nodes[0].ops;
    assert!(matches!(ops.as_slice(), [Op::Fill { .. }]));
}

#[test]
fn clip_marked_before_the_path_still_clips() {
    let scene = page(b"W 10 10 20 20 re n 0 0 100 100 re f", "<< >>", &[]).unwrap();
    let Op::Fill { state, .. } = scene.nodes[0].ops[0] else {
        panic!("sin relleno")
    };
    assert!(scene.states[state.index()].clip.is_some());
}

fn knockouts(scene: &Scene) -> usize {
    let knockout = |n: &&crate::scene::Node| n.group.is_some_and(|g| g.knockout);
    scene.nodes.iter().filter(knockout).count()
}

#[test]
fn fill_and_stroke_group_only_when_it_shows() {
    let states = "<< /ExtGState << /H << /CA 0.5 >> /F << /ca 0.5 >> >> >>";
    let run = |content: &[u8]| knockouts(&page(content, states, &[]).unwrap());
    assert_eq!(run(b"/H gs 10 10 50 50 re B"), 1);
    assert_eq!(run(b"/F gs 10 10 50 50 re B"), 0);
    assert_eq!(run(b"10 10 50 50 re B"), 0);
}

#[test]
fn alpha_is_shape_only_matters_in_knockout_groups() {
    let states = "<< /ExtGState << /S << /AIS true /ca 0.5 /CA 0.5 >> >> >>";
    assert!(page(b"/S gs 10 10 50 50 re f", states, &[]).is_ok());
    let knocked = page(b"/S gs 10 10 50 50 re B", states, &[]);
    assert!(matches!(knocked, Err(Error::Unsupported(_))));
}

#[test]
fn broken_images_are_left_out() {
    let image = stream(
        "/Type /XObject /Subtype /Image /ColorSpace /DeviceRGB /Width 2 /Height 2 \
         /BitsPerComponent 8 /Filter /DCTDecode",
        b"1234",
    );
    let resources = "<< /XObject << /I 5 0 R >> >>";
    let scene = page(b"/I Do 0 0 5 5 re f", resources, &[image]).unwrap();
    assert!(matches!(scene.nodes[0].ops.as_slice(), [Op::Fill { .. }]));
}

#[test]
fn a_mask_that_is_not_a_stencil_is_ignored() {
    let image = stream(
        "/Type /XObject /Subtype /Image /ColorSpace /DeviceGray /Width 1 /Height 1 \
         /BitsPerComponent 8 /Mask 6 0 R",
        &[0],
    );
    let mask = stream(
        "/Type /XObject /Subtype /Image /ColorSpace /DeviceGray /Width 1 /Height 1 \
         /BitsPerComponent 1",
        &[0],
    );
    let resources = "<< /XObject << /I 5 0 R >> >>";
    let scene = page(b"/I Do", resources, &[image, mask]).unwrap();
    assert!(matches!(scene.images[0].data, ImageData::Rgb(_)));
}

#[test]
fn shaded_stroke_only_shades_around_the_path() {
    let pattern = b"<< /Type /Pattern /PatternType 2 /Shading << /ShadingType 2 \
                    /ColorSpace /DeviceRGB /Coords [0 0 100 0] /Function << /FunctionType 2 \
                    /Domain [0 1] /C0 [1 0 0] /C1 [0 0 1] /N 1 >> >> >>"
        .to_vec();
    let resources = "<< /Pattern << /P 5 0 R >> >>";
    let content = b"/Pattern CS /P SCN 10 10 m 20 10 l S";
    let scene = page(content, resources, &[pattern]).unwrap();
    let Op::Shade { state, .. } = scene.nodes[0].ops[0] else {
        panic!("sin sombreado")
    };
    assert!(scene.states[state.index()].clip.is_some());
}
