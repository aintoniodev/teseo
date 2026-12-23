//! Contenido mal formado: lo que no se entiende se salta y la página sigue. Lo
//! que es válido y Teseo no sabe hacer sigue siendo un error.

use crate::content::builder::Builder;
use crate::content::lexer::Lexer;
use crate::error::Error;
use crate::scene::Op;

/// Fallos que se perdonan como mucho. Acota lo que cuesta un fichero hostil,
/// como un formulario que se llama a sí mismo dos veces.
pub(crate) const MAX_SKIPPED: u32 = 100_000;

impl Builder<'_> {
    /// Deja pasar un error de un fichero mal escrito, o lo devuelve.
    pub(crate) fn forgive(&mut self, error: Error) -> Result<(), Error> {
        let damaged = matches!(
            error,
            Error::Syntax { .. } | Error::Invalid(_) | Error::Missing(_)
        );
        if !damaged || self.skipped >= MAX_SKIPPED {
            return Err(error);
        }
        self.skipped += 1;
        self.first_skipped.get_or_insert(error);
        Ok(())
    }

    /// El error queda para cuando no hay nada que dibujar: entonces se
    /// devuelve el primero que se perdonó.
    pub(crate) fn check_something_drawn(&mut self) -> Result<(), Error> {
        let mut ops = self.scene.nodes.iter().flat_map(|node| &node.ops);
        if ops.all(|op| matches!(op, Op::Child { .. })) {
            return self.first_skipped.take().map_or(Ok(()), Err);
        }
        Ok(())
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
