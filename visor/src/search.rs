//! Hueco para la búsqueda de texto (Cmd/Ctrl+F).
//!
//! La implementa otro encargo, que extrae el texto con su posición en el
//! motor. Cuando exista, `request` abrirá la barra de búsqueda y el visor
//! resaltará las coincidencias sobre los azulejos desde `Viewer::compose`.

use crate::viewer::Viewer;

/// Se llama al pulsar Cmd/Ctrl+F. Devuelve `true` si la búsqueda lo ha atendido.
pub fn request(_viewer: &mut Viewer) -> bool {
    eprintln!("la búsqueda de texto todavía no está disponible");
    false
}
