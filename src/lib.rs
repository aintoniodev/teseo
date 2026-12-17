//! Teseo, lector de PDF sin dependencias para pdf-arena.

pub mod content;
pub mod document;
pub mod error;
pub mod flate;
pub mod font;
pub mod function;
pub mod geom;
pub mod image;
pub mod pages;
pub mod pool;
pub mod render;
pub mod scene;
pub mod shading;
pub mod source;
pub mod syntax;
pub mod sys;
pub mod view;

pub use error::Error;
pub use geom::{Matrix, Point, Rect};
pub use image::Image;
pub use pages::{PageInfo, PageTree, Rotate};
pub use scene::Scene;
pub use syntax::{Dict, Obj, ObjRef, Stream};
pub use view::View;
