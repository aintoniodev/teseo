//! Contenido mal formado: lo que no se entiende se salta y la página sigue. Lo
//! que es válido y Teseo no sabe hacer sigue siendo un error.

use crate::content::builder::Builder;
use crate::content::lexer::Lexer;
use crate::content::resources::ResourceScopeId;
use crate::content::state::GraphicsState;
use crate::error::Error;
use crate::geom::Matrix;
use crate::scene::{Node, NodeId, Op, Scene, SoftMask};
use crate::syntax::ObjRef;

/// El recurso que falló.
#[derive(Debug, PartialEq, Eq, Hash)]
pub(crate) enum Failed {
    Object(ObjRef),
    Named(&'static str, ResourceScopeId, Vec<u8>),
}

/// Fallos que se perdonan como mucho. Acota lo que cuesta un fichero hostil,
/// como un formulario que se llama a sí mismo dos veces.
pub(crate) const MAX_SKIPPED: u32 = 100_000;

/// Si el error es del fichero y no de lo que Teseo no sabe hacer.
pub(crate) fn is_damage(error: &Error) -> bool {
    matches!(
        error,
        Error::Syntax { .. } | Error::Invalid(_) | Error::Missing(_)
    )
}

/// Lo que se ha saltado al interpretar una página.
#[derive(Debug, Default)]
pub(crate) struct Skips {
    count: u32,
    first: Option<Error>,
}

impl Skips {
    /// El error queda para cuando no hay nada que dibujar: entonces se
    /// devuelve el primero que se perdonó.
    pub(crate) fn check_something_drawn(&self, scene: &mut Scene) -> Result<(), Error> {
        scene.skipped = self.count;
        let mut ops = scene.nodes.iter().flat_map(|node| &node.ops);
        match &self.first {
            Some(first) if ops.all(|op| matches!(op, Op::Child { .. })) => Err(first.copy()),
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
        self.skips.first.get_or_insert(error);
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
