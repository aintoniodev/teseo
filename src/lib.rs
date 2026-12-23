//! Teseo, lector de PDF sin dependencias para pdf-arena.

pub mod brotli;
pub mod color;
pub mod content;
mod crypt;
pub mod diag;
pub(crate) mod digits;
pub mod document;
pub mod error;
pub mod filters;
pub mod flate;
pub mod font;
pub mod fonts;
pub mod function;
pub mod geom;
pub(crate) mod handoff;
pub mod image;
pub mod jbig2;
pub mod jpeg;
mod jpx;
pub mod pages;
pub(crate) mod pauses;
pub mod pool;
pub mod render;
pub mod scene;
pub mod shading;
pub mod soft_mask;
pub mod source;
pub mod syntax;
pub mod sys;
pub mod text;
pub mod view;

/// Prepara lo que no depende del documento, antes de poner el reloj (ADR
/// 0010): hilos del pool, fuente incluida y memoria para una imagen de `side`
/// píxeles de lado.
pub fn warm_up(side: u32) {
    pool::warm_up();
    render::fast::warm_up();
    image::warm_up(side);
    // Aquí esperar no cuesta: aún no se ha abierto nada.
    pool::rouse_and_wait();
}

/// Como `rouse`, pero espera (20 ms como mucho) a que los hilos estén
/// girando. Para cuando se acaba de abrir un documento: la primera página
/// llega enseguida y no debe encontrarlos dormidos. Devuelve si lo están.
pub fn rouse_and_wait() -> bool {
    pool::rouse_and_wait()
}

/// Pide a los hilos dormidos del pool que giren de nuevo, para que la
/// siguiente región paralela no espere a que despierte nadie.
pub fn rouse() {
    pool::rouse();
}

pub use error::Error;
pub use geom::{Matrix, Point, Rect};
pub use image::Image;
pub use pages::{PageInfo, PageTree, Rotate};
pub use scene::Scene;
pub use syntax::{Dict, Obj, ObjRef, Stream};
pub use view::View;
