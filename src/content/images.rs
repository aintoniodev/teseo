//! Imágenes en línea y plantillas (`ImageMask`) vistas desde el intérprete.

use crate::color::Space;
use crate::content::builder::Builder;
use crate::content::inline::{self, Inline};
use crate::content::interp::{Exec, PaintMode, PathState};
use crate::content::lexer::Lexer;
use crate::content::resources::{ImageInput, ResourceScopeId, parse_image_source};
use crate::content::stencil;
use crate::error::Error;
use crate::scene::{FillRule, ImageData, ImageId, Op};
use crate::syntax::{Dict, ObjRef, Stream};

impl Builder<'_> {
    /// Cualquier operador, incluido `BI`, que además consume del flujo.
    pub(crate) fn operator<const SPEC: bool, const B: bool>(
        &mut self,
        exec: &mut Exec<'_>,
        lex: &mut Lexer<'_, B>,
        word: &[u8],
        offset: u64,
    ) -> Result<(), Error> {
        if word == b"BI" {
            return self.inline_image::<SPEC, B>(exec, lex);
        }
        self.handle_operator::<SPEC>(exec, word, offset)
    }

    /// Un XObject imagen. Si está roto (sin medidas, JPEG que no lo es) se
    /// omite y la página sigue; los topes de tamaño siguen siendo un error.
    pub(crate) fn image_xobject(
        &mut self,
        exec: &mut Exec<'_>,
        reference: ObjRef,
    ) -> Result<(), Error> {
        match self.get_image_id(reference) {
            Ok(image) => self.paint_image(exec, image),
            Err(Error::Missing(_)) => {}
            Err(Error::Invalid(why)) if !why.contains("demasiado") => {}
            Err(error) => return Err(error),
        }
        Ok(())
    }

    pub(crate) fn is_stencil(&self, stream: &Stream) -> Result<bool, Error> {
        stencil::is_mask(self.doc, &stream.dict)
    }

    /// `BI`: lee la imagen de detrás del operador y la pinta. En un trozo
    /// especulativo solo renuncia, para que se rehaga en serie.
    fn inline_image<const SPEC: bool, const B: bool>(
        &mut self,
        exec: &mut Exec<'_>,
        lex: &mut Lexer<'_, B>,
    ) -> Result<(), Error> {
        if SPEC {
            exec.renounce();
            return Ok(());
        }
        let rest = lex.rest();
        let scope = exec.scope();
        let Inline { dict, data, end } =
            inline::read(rest, |dict| self.resolve_inline_space(scope, dict))?;
        lex.advance(end);
        if exec.hidden() {
            return Ok(());
        }
        let data = &rest[data];
        if stencil::is_mask(self.doc, &dict)? {
            let decoded = stencil::inline_samples(self.doc, &dict, data)?;
            return self.paint_stencil(exec, &dict, &decoded);
        }
        let image = parse_image_source(self.doc, &dict, ImageInput::Inline(data))?;
        let image = self.scene.add_image(image);
        self.paint_image(exec, image);
        Ok(())
    }

    /// Pinta la imagen con el estado actual. Una `/SMask` propia sustituye a
    /// la máscara del estado (ISO 32000-1, tabla 89).
    pub(crate) fn paint_image(&mut self, exec: &mut Exec<'_>, image: ImageId) {
        let mut state = exec.graphics().scene_state();
        if let ImageData::Masked { alpha, .. } = &self.scene.images[image.index()].data
            && alpha.replaces_soft_mask
        {
            state.soft_mask = None;
        }
        let state = self.intern_state(state);
        let to_node = self.intern_matrix(exec.graphics().ctm);
        exec.push(Op::Image {
            image,
            to_node,
            state,
        });
    }

    /// `/CS` puede nombrar un recurso de la página. Devuelve las componentes
    /// del espacio, si se sabe, para medir los datos sin filtro.
    fn resolve_inline_space(
        &self,
        scope: ResourceScopeId,
        dict: &mut Dict,
    ) -> Result<Option<usize>, Error> {
        let Some(value) = dict.get(b"ColorSpace") else {
            return Ok(None);
        };
        if let Some(name) = value.as_name().filter(|n| !n.starts_with(b"Device"))
            && let Some(spaces) = self.category_dict(scope, b"ColorSpace")?
            && let Some(space) = spaces.get(name)
        {
            let space = self.doc.deref(space)?;
            dict.insert(b"ColorSpace".to_vec(), space);
        }
        let space = dict
            .get(b"ColorSpace")
            .map(|raw| Space::parse(self.doc, raw));
        Ok(space.and_then(Result::ok).map(|space| space.components()))
    }

    /// Un XObject `ImageMask`.
    pub(crate) fn stencil_xobject(
        &mut self,
        exec: &mut Exec<'_>,
        stream: &Stream,
    ) -> Result<(), Error> {
        let samples = stencil::stream_samples(self.doc, stream)?;
        self.paint_stencil(exec, &stream.dict, &samples)
    }

    /// Rellena con la pintura actual los píxeles que la plantilla deja pintar.
    fn paint_stencil(
        &mut self,
        exec: &mut Exec<'_>,
        dict: &Dict,
        samples: &[u8],
    ) -> Result<(), Error> {
        let builder = stencil::path(self.doc, dict, samples)?;
        if builder.verbs.is_empty() {
            return Ok(());
        }
        let mut path = PathState::new();
        path.builder = builder;
        path.has_path = true;
        path.path_ctm = exec.graphics().ctm;
        let pending = std::mem::replace(exec.path_mut(), path);
        let painted = self.finish_paint::<false>(exec, PaintMode::Fill, FillRule::NonZero);
        *exec.path_mut() = pending;
        painted
    }
}

#[cfg(test)]
pub(crate) mod tests;
