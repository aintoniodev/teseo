//! Contenido mal formado: lo que no se entiende se salta y la página sigue. Lo
//! que es válido y Teseo no sabe hacer sigue siendo un error.

use crate::content::builder::Builder;
use crate::content::lexer::Lexer;
use crate::content::marks::is_mark;
use crate::content::resources::ResourceScopeId;
use crate::content::state::GraphicsState;
use crate::error::Error;
use crate::geom::Matrix;
use crate::scene::{Node, NodeId, Op, Scene, SoftMask};
use crate::syntax::{ObjRef, Stream};

/// El recurso que falló.
#[derive(Debug, PartialEq, Eq, Hash)]
pub(crate) enum Failed {
    Object(ObjRef),
    Named(&'static str, ResourceScopeId, Vec<u8>),
    /// Los datos de un formulario o de una celda.
    Content(ObjRef),
}

/// Fallos que se perdonan como mucho. Acota lo que cuesta un fichero hostil,
/// como un formulario que se llama a sí mismo dos veces.
pub(crate) const MAX_SKIPPED: u32 = 100_000;

/// El error de pintar con un patrón que no se pudo leer.
pub(crate) const LOST_PATTERN: &str = "patrón que no se pudo leer";

/// Si el error es del fichero y no de lo que Teseo no sabe hacer.
pub(crate) fn is_damage(error: &Error) -> bool {
    matches!(
        error,
        Error::Syntax { .. } | Error::Invalid(_) | Error::Missing(_)
    )
}

/// Si es una pieza rota que por sí sola no hace fallar la página: un XObject
/// imagen o un sombreado. Los topes de tamaño no lo son.
pub(crate) fn is_broken_piece(error: &Error) -> bool {
    match error {
        Error::Missing(_) => true,
        Error::Invalid(why) => !why.contains("demasiado"),
        _ => false,
    }
}

/// Si el operador que falla es una pieza así. `gs` por sí solo no dibuja, y un
/// patrón sin una clave obligatoria no llega a ser un patrón.
pub(crate) fn is_piece(word: &[u8], error: &Error) -> bool {
    match word {
        b"sh" | b"gs" => true,
        b"scn" | b"SCN" => matches!(error, Error::Missing(_)),
        _ => false,
    }
}

/// Lo que se ha saltado al interpretar una página.
#[derive(Debug, Default)]
pub(crate) struct Skips {
    count: u32,
    first: Option<Error>,
}

impl Skips {
    pub(crate) fn count(&self) -> u32 {
        self.count
    }

    /// Cuenta algo que falta o está a medias y no es un error de por sí.
    pub(crate) fn add(&mut self, pieces: u32) {
        self.count = self.count.saturating_add(pieces);
    }

    /// El error queda para cuando no hay nada que dibujar: entonces se
    /// devuelve el primero que se perdonó.
    pub(crate) fn check_something_drawn(&self, scene: &mut Scene) -> Result<(), Error> {
        scene.skipped = self.count;
        let mut ops = scene.nodes.iter().flat_map(|node| &node.ops);
        match &self.first {
            Some(first) if ops.all(|op| matches!(op, Op::Child { .. }) || is_mark(scene, op)) => {
                Err(first.copy())
            }
            _ => Ok(()),
        }
    }
}

impl Builder<'_> {
    /// Deja pasar un error de un fichero mal escrito, o lo devuelve.
    pub(crate) fn forgive(&mut self, error: Error) -> Result<(), Error> {
        if !is_damage(&error) || self.skips.count >= MAX_SKIPPED {
            return Err(error);
        }
        self.skips.count += 1;
        // Pintar con un patrón que ya falló no es otro daño: manda el primero.
        if !matches!(&error, Error::Invalid(why) if why == LOST_PATTERN) {
            self.skips.first.get_or_insert(error);
        }
        Ok(())
    }

    /// Como `forgive`, para una imagen o un sombreado: si no queda nada más
    /// que dibujar, la página sale en blanco y no en error.
    pub(crate) fn forgive_piece(&mut self, error: Error) -> Result<(), Error> {
        if !is_broken_piece(&error) || self.skips.count >= MAX_SKIPPED {
            return self.forgive(error);
        }
        self.skips.count += 1;
        Ok(())
    }

    /// Lee un recurso con `read` y recuerda el fallo: uno roto y grande no se
    /// vuelve a leer en cada uso.
    pub(crate) fn remembered<T>(
        &mut self,
        reference: ObjRef,
        read: impl FnOnce(&mut Self) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let key = Failed::Object(reference);
        if let Some(error) = self.failed.get(&key) {
            return Err(error.copy());
        }
        let result = read(self);
        if let Err(error) = &result {
            self.failed.insert(key, error.copy());
        }
        result
    }

    /// Como `remembered`, para un recurso escrito directamente en los
    /// recursos, que no tiene referencia.
    pub(crate) fn remembered_name<T>(
        &mut self,
        category: &'static str,
        scope: ResourceScopeId,
        name: &[u8],
        read: impl FnOnce(&mut Self) -> Result<T, Error>,
    ) -> Result<T, Error> {
        // Sin fallos no se copia el nombre: es el camino de cada operador.
        if !self.failed.is_empty()
            && let Some(error) = self
                .failed
                .get(&Failed::Named(category, scope, name.to_vec()))
        {
            return Err(error.copy());
        }
        let result = read(self);
        if let Err(error) = &result {
            let key = Failed::Named(category, scope, name.to_vec());
            self.failed.insert(key, error.copy());
        }
        result
    }

    /// Como `remembered`, para descomprimir los datos de `object`.
    pub(crate) fn remembered_content(
        &mut self,
        object: ObjRef,
        read: impl FnOnce(&mut Self) -> Result<Vec<u8>, Error>,
    ) -> Result<Vec<u8>, Error> {
        let key = Failed::Content(object);
        if let Some(error) = self.failed.get(&key) {
            return Err(error.copy());
        }
        let result = read(self);
        if let Err(error) = &result {
            self.failed.insert(key, error.copy());
        }
        result
    }

    /// Un flujo cortado se usa hasta donde llega, pero se avisa.
    pub(crate) fn note_partial(&mut self, stream: &Stream) {
        if self.doc.is_partial(stream) {
            self.skips.add(1);
        }
    }

    /// Recuerda que a `node` le falta algo.
    pub(crate) fn built_node(&mut self, node: NodeId, before: u32) {
        let missing = self.skips.count - before;
        if missing > 0 {
            self.torn_nodes.insert(node, missing);
        }
    }

    /// Usar otra vez un nodo incompleto cuenta como volver a construirlo.
    pub(crate) fn reuse_node(&mut self, node: NodeId) {
        if let Some(&missing) = self.torn_nodes.get(&node) {
            self.skips.add(missing);
        }
    }

    /// Una máscara suave que vale 0 en todas partes.
    pub(crate) fn blank_mask(&mut self) -> SoftMask {
        SoftMask {
            node: self.scene.add_node(Node::default()),
            to_node: Matrix::new(0.0, 0.0, 0.0, 0.0, 0.0, 0.0),
            params: None,
        }
    }

    /// El grupo de una máscara y su matriz, o `None` si está roto, es circular
    /// o le falta algún trozo: una máscara a medias destaparía lo que oculta.
    pub(crate) fn whole_mask(
        &mut self,
        form: ObjRef,
        state: &GraphicsState,
        scope: ResourceScopeId,
        ctm: Matrix,
        depth: usize,
    ) -> Result<Option<(NodeId, Matrix)>, Error> {
        if let Some(known) = self.broken_masks.get(&form) {
            if let Some(error) = known.as_ref().map(Error::copy) {
                self.forgive(error)?;
            }
            return Ok(None);
        }
        let before = self.skips.count;
        let built = self.get_form_def(form).and_then(|def| {
            let placement = def.matrix.then(ctm);
            let node = self.build_form_node(&def, scope, state, placement, depth)?;
            Ok((node, placement))
        });
        match built {
            Ok(mask) if self.skips.count == before => Ok(Some(mask)),
            Ok(_) => {
                self.broken_masks.insert(form, None);
                Ok(None)
            }
            Err(error) => {
                self.broken_masks.insert(form, Some(error.copy()));
                self.forgive(error)?;
                Ok(None)
            }
        }
    }

    /// Como `forgive`, para un error de sintaxis al leer: además pasa del byte
    /// que lo dio, para no repetirlo.
    pub(crate) fn forgive_token<const B: bool>(
        &mut self,
        lex: &mut Lexer<'_, B>,
        error: Error,
    ) -> Result<(), Error> {
        if let Error::Syntax { offset, .. } = error
            && lex.offset() == offset
        {
            lex.advance(1);
        }
        self.forgive(error)
    }
}
