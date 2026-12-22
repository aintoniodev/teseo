//! Lectura de páginas desde PDF, JPEG o PPM, decodificando solo la pedida.

use crate::{Error, Result};
use std::fs::File;
use std::io::Read;
use std::path::Path;
use teseo::document::Document;
use teseo::image::Image;
use teseo::pages::{PageInfo, PageTree, Rotate};
use teseo::render::{Options, render};
use teseo::scene::{Blend, ImageData, Op, Scene};
use teseo::view::{View, page_size_pt};
use teseo::{Matrix, Point};

/// Píxeles como máximo de una página (400 megapíxeles).
pub const MAX_PIXELS: u64 = 400_000_000;

/// Resolución que se supone cuando el archivo no dice otra.
const DEFAULT_DPI: f64 = 300.0;

/// Una imagen que cubre al menos esta parte de la página la hace "un escaneo".
const SCAN_COVERAGE: f64 = 0.9;

/// Una imagen con un lado menor que esto no se toma como escaneo de la página.
const SCAN_MIN_SIDE: u32 = 100;

/// Formato del archivo de entrada, detectado por su contenido.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Pdf,
    Jpeg,
    /// PPM binario (P6).
    Ppm,
}

/// Una página decodificada.
#[derive(Debug, Clone)]
pub struct Page {
    pub image: Image,
    /// Tamaño físico en puntos PDF (1/72 de pulgada), para conservarlo al
    /// escribir la página de salida.
    pub width_pt: f64,
    pub height_pt: f64,
}

enum Content {
    Pdf { doc: Box<Document>, tree: PageTree },
    Raster { bytes: Vec<u8> },
}

/// Archivo de entrada con sus páginas por decodificar.
///
/// Abrir solo lee la estructura; cada [`Input::page`] decodifica una página y
/// no guarda nada, de modo que un libro entero no ocupa memoria a la vez.
pub struct Input {
    format: Format,
    content: Content,
    side: Option<u32>,
}

impl Input {
    /// Abre un archivo y detecta el formato por su contenido, no por la extensión.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let mut head = Vec::with_capacity(1024);
        File::open(path)?.take(1024).read_to_end(&mut head)?;
        match sniff(&head)? {
            Format::Pdf => {
                let doc = Document::open(path)?;
                Self::from_document(doc)
            }
            format => Self::raster(format, std::fs::read(path)?),
        }
    }

    /// Abre un archivo ya leído en memoria.
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self> {
        match sniff(&bytes)? {
            Format::Pdf => Self::from_document(Document::from_bytes(bytes)?),
            format => Self::raster(format, bytes),
        }
    }

    fn from_document(doc: Document) -> Result<Self> {
        let tree = PageTree::open(&doc)?;
        if tree.is_empty() {
            return Err(Error::new("el PDF no tiene páginas"));
        }
        Ok(Self {
            format: Format::Pdf,
            content: Content::Pdf {
                doc: Box::new(doc),
                tree,
            },
            side: None,
        })
    }

    fn raster(format: Format, bytes: Vec<u8>) -> Result<Self> {
        // Se decodifica la cabecera ya para que un archivo roto falle al abrir.
        match format {
            Format::Jpeg => {
                jpeg_header(&bytes)?;
            }
            _ => {
                ppm_header(&bytes)?;
            }
        }
        Ok(Self {
            format,
            content: Content::Raster { bytes },
            side: None,
        })
    }

    /// Fija el lado mayor, en píxeles, con que se dibujan las páginas de un
    /// PDF. Con `None` (lo normal) se elige solo: el de la imagen de un
    /// escaneo o 300 ppp. No afecta a JPEG ni PPM, que van a su tamaño.
    pub fn set_side(&mut self, side: Option<u32>) {
        self.side = side.filter(|&s| s > 0);
    }

    pub fn format(&self) -> Format {
        self.format
    }

    /// Número de páginas: las del PDF o 1 para una imagen.
    pub fn len(&self) -> usize {
        match &self.content {
            Content::Pdf { tree, .. } => tree.len() as usize,
            Content::Raster { .. } => 1,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Decodifica la página `index` (desde 0).
    pub fn page(&self, index: usize) -> Result<Page> {
        if index >= self.len() {
            return Err(Error::new(format!(
                "página {} fuera de rango (hay {})",
                index + 1,
                self.len()
            )));
        }
        match &self.content {
            Content::Pdf { doc, tree } => {
                let info = tree.page(doc, index as u32 + 1)?;
                let (width_pt, height_pt) = page_size_pt(&info);
                let image = render_page(doc, &info, self.side)?;
                Ok(Page {
                    image,
                    width_pt,
                    height_pt,
                })
            }
            Content::Raster { bytes } => {
                let (image, dpi) = match self.format {
                    Format::Jpeg => decode_jpeg(bytes)?,
                    _ => (decode_ppm(bytes)?, DEFAULT_DPI),
                };
                Ok(Page {
                    width_pt: f64::from(image.width) * 72.0 / dpi,
                    height_pt: f64::from(image.height) * 72.0 / dpi,
                    image,
                })
            }
        }
    }

    /// Tamaño en puntos de la página `index` sin decodificarla.
    pub fn size_pt(&self, index: usize) -> Result<(f64, f64)> {
        if index >= self.len() {
            return Err(Error::new(format!("página {} fuera de rango", index + 1)));
        }
        match &self.content {
            Content::Pdf { doc, tree } => Ok(page_size_pt(&tree.page(doc, index as u32 + 1)?)),
            Content::Raster { bytes } => {
                let (w, h, dpi) = match self.format {
                    Format::Jpeg => {
                        let (w, h, meta) = jpeg_header(bytes)?;
                        let (w, h) = if meta.orientation >= 5 {
                            (h, w)
                        } else {
                            (w, h)
                        };
                        (w, h, meta.dpi())
                    }
                    _ => {
                        let (w, h, _) = ppm_header(bytes)?;
                        (w, h, DEFAULT_DPI)
                    }
                };
                Ok((f64::from(w) * 72.0 / dpi, f64::from(h) * 72.0 / dpi))
            }
        }
    }
}

fn sniff(head: &[u8]) -> Result<Format> {
    if head.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Ok(Format::Jpeg)
    } else if head.starts_with(b"P6") {
        Ok(Format::Ppm)
    } else if head.windows(5).take(1024).any(|w| w == b"%PDF-") {
        Ok(Format::Pdf)
    } else {
        Err(Error::new(
            "formato no reconocido: se admiten PDF, JPEG y PPM (P6)",
        ))
    }
}

fn check_pixels(width: u64, height: u64) -> Result<()> {
    if width == 0 || height == 0 {
        return Err(Error::new("la imagen está vacía"));
    }
    if width * height > MAX_PIXELS {
        return Err(Error::new(format!(
            "imagen de {width}x{height} píxeles: pasa de {} megapíxeles",
            MAX_PIXELS / 1_000_000
        )));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// PDF

/// Dibuja la página al tamaño de su escaneo, al lado pedido o a 300 ppp.
fn render_page(doc: &Document, info: &PageInfo, side: Option<u32>) -> Result<Image> {
    let scene = teseo::content::build_scene(doc, info)?;
    // La resolución la decide el contenido: un sello no convierte un escaneo
    // en una página con dos imágenes.
    let bare = match info.annots {
        Some(_) => {
            let info = PageInfo {
                annots: None,
                ..info.clone()
            };
            Some(teseo::content::build_scene(doc, &info)?)
        }
        None => None,
    };
    let content = bare.as_ref().unwrap_or(&scene);
    // Con anotaciones puestas, los píxeles del escaneo ya no son la página.
    let annotated = content.nodes.len() != scene.nodes.len();
    let walk = Walk::new(content);
    let side = match side {
        Some(side) => f64::from(side),
        None => {
            let native = walk.as_ref().filter(|_| !annotated);
            if let Some(image) = native.and_then(|w| w.native_pixels(content, info)) {
                return Ok(image);
            }
            walk.as_ref()
                .and_then(|w| w.scan_side(content, info))
                .unwrap_or_else(|| {
                    let (w, h) = page_size_pt(info);
                    w.max(h) * DEFAULT_DPI / 72.0
                })
        }
    };
    // Un lado absurdo (página de millones de puntos) se rechaza antes de
    // calcular las dimensiones, que podrían desbordar.
    if !side.is_finite() || side > 1.0e6 {
        return Err(Error::new("el tamaño de la página no es razonable"));
    }
    let side = (side.round() as u32).max(1);
    let view = View::new(info, side);
    check_pixels(u64::from(view.width), u64::from(view.height))?;
    Ok(render(&scene, &view, &Options::default())?)
}

/// Lo que dibuja una escena: sus imágenes con la matriz de cada una a la
/// página, y cuántas operaciones de otra clase hay.
struct Walk {
    /// Índice de imagen, matriz al espacio de usuario y estado gráfico.
    images: Vec<(usize, Matrix, usize)>,
    others: usize,
}

impl Walk {
    /// Recorre la escena; `None` si es desmesurada.
    fn new(scene: &Scene) -> Option<Self> {
        let mut walk = Walk {
            images: Vec::new(),
            others: 0,
        };
        let mut stack = vec![(scene.root.index(), Matrix::identity(), 0usize)];
        let mut visited = 0usize;
        while let Some((node, to_page, depth)) = stack.pop() {
            visited += 1;
            // La escena no tiene ciclos, pero el límite protege de una
            // profundidad o una anchura desmesuradas.
            if visited > 100_000 || depth > 64 {
                return None;
            }
            for op in &scene.nodes.get(node)?.ops {
                match *op {
                    Op::Image {
                        image,
                        to_node,
                        state,
                    } => {
                        let m = scene.matrices.get(to_node.index())?.then(to_page);
                        walk.images.push((image.index(), m, state.index()));
                    }
                    Op::Child { node, to_node, .. } => {
                        let m = scene.matrices.get(to_node.index())?.then(to_page);
                        stack.push((node.index(), m, depth + 1));
                    }
                    _ => walk.others += 1,
                }
            }
        }
        Some(walk)
    }

    /// Lado mayor, en píxeles, que da a la página la resolución nativa de su
    /// única imagen, si la página es en esencia esa imagen.
    ///
    /// Es un escaneo si dibuja exactamente una imagen y esta cubre casi toda
    /// la página. Otros objetos (fondo blanco, texto invisible del OCR) se
    /// ignoran.
    fn scan_side(&self, scene: &Scene, info: &PageInfo) -> Option<f64> {
        let &[(image, m, _)] = self.images.as_slice() else {
            return None;
        };
        let source = scene.images.get(image)?;
        if source.width.min(source.height) < SCAN_MIN_SIDE {
            return None;
        }
        let media = info.media_box;
        let corners = [
            m.apply(Point::new(0.0, 0.0)),
            m.apply(Point::new(1.0, 0.0)),
            m.apply(Point::new(1.0, 1.0)),
            m.apply(Point::new(0.0, 1.0)),
        ];
        let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        for p in corners {
            x0 = x0.min(p.x);
            y0 = y0.min(p.y);
            x1 = x1.max(p.x);
            y1 = y1.max(p.y);
        }
        let overlap_w = (x1.min(media.x1()) - x0.max(media.x0())).max(0.0);
        let overlap_h = (y1.min(media.y1()) - y0.max(media.y0())).max(0.0);
        let area = media.width() * media.height();
        if area.is_nan() || area <= 0.0 || overlap_w * overlap_h < SCAN_COVERAGE * area {
            return None;
        }
        // Longitud en puntos de cada eje de la imagen, para sus píxeles.
        let along_x = m.a.hypot(m.b) * info.user_unit;
        let along_y = m.c.hypot(m.d) * info.user_unit;
        if along_x.is_nan() || along_y.is_nan() || along_x <= 0.0 || along_y <= 0.0 {
            return None;
        }
        let pixels_per_pt =
            (f64::from(source.width) / along_x).max(f64::from(source.height) / along_y);
        let (w, h) = page_size_pt(info);
        let side = (w.max(h) * pixels_per_pt).round();
        side.is_finite().then_some(side)
    }

    /// Los píxeles de la imagen tal cual, sin redibujar, cuando la página es
    /// solo esa imagen puesta derecha y ajustada a la `MediaBox`: dibujarla
    /// la remuestrearía sin necesidad y costaría varias veces más.
    fn native_pixels(&self, scene: &Scene, info: &PageInfo) -> Option<Image> {
        let &[(image, m, state)] = self.images.as_slice() else {
            return None;
        };
        let source = scene.images.get(image)?;
        let ImageData::Rgb(pixels) = &source.data else {
            return None;
        };
        let plain = scene.states.get(state)?;
        if self.others > 0
            || info.rotate != Rotate::Deg0
            || plain.clip.is_some()
            || plain.soft_mask.is_some()
            || plain.blend != Blend::Normal
            || plain.fill_alpha < 1.0
            || source.width.min(source.height) < SCAN_MIN_SIDE
        {
            return None;
        }
        // Derecha (sin giro ni espejo) y a menos de medio píxel de los bordes.
        let media = info.media_box;
        let tolerance = |len: f64, px: u32| 0.5 * len.abs() / f64::from(px);
        let fits = |origin: f64, len: f64, lo: f64, hi: f64, px: u32| {
            len > 0.0
                && (origin - lo).abs() <= tolerance(len, px)
                && (origin + len - hi).abs() <= tolerance(len, px)
        };
        let upright = m.b.abs() < 1e-9 && m.c.abs() < 1e-9;
        if !(upright
            && fits(m.e, m.a, media.x0(), media.x1(), source.width)
            && fits(m.f, m.d, media.y0(), media.y1(), source.height))
        {
            return None;
        }
        Image::new(source.width, source.height, pixels.to_vec()).ok()
    }
}

// ---------------------------------------------------------------------------
// JPEG

/// Lo que importa de los segmentos APPn de un JPEG.
#[derive(Debug, Default, Clone, Copy)]
struct JpegMeta {
    /// Puntos por pulgada del JFIF, si da unidades en pulgadas.
    jfif_dpi: Option<f64>,
    /// Orientación EXIF de 1 a 8 (0 si no hay).
    orientation: u8,
    /// Hay marcador de Adobe: los valores de CMYK van invertidos.
    adobe: bool,
}

impl JpegMeta {
    /// Densidad a usar: la del archivo si es verosímil. Las cámaras ponen 72
    /// o 96 sin significado y darían páginas de metros.
    fn dpi(&self) -> f64 {
        self.jfif_dpi
            .filter(|d| (100.0..=2400.0).contains(d))
            .unwrap_or(DEFAULT_DPI)
    }
}

/// Dimensiones y metadatos leídos de la cabecera, sin decodificar.
fn jpeg_header(data: &[u8]) -> Result<(u32, u32, JpegMeta)> {
    let (width, height, _) = crate::jpeg_out::probe(data)?;
    check_pixels(u64::from(width), u64::from(height))?;
    let mut meta = JpegMeta::default();
    let mut pos = 2;
    while pos + 4 <= data.len() && data[pos] == 0xFF {
        let marker = data[pos + 1];
        if marker == 0xFF {
            pos += 1;
            continue;
        }
        if marker == 0xDA || marker == 0xD9 {
            break;
        }
        let length = usize::from(u16::from_be_bytes([data[pos + 2], data[pos + 3]]));
        let Some(body) = data.get(pos + 4..pos + 2 + length) else {
            break;
        };
        match marker {
            0xE0 if body.starts_with(b"JFIF\0") && body.len() >= 12 => {
                let x = f64::from(u16::from_be_bytes([body[8], body[9]]));
                if body[7] == 1 && x > 0.0 {
                    meta.jfif_dpi = Some(x);
                }
            }
            0xE1 if body.starts_with(b"Exif\0\0") => {
                meta.orientation = exif_orientation(&body[6..]).unwrap_or(0);
            }
            0xEE if body.starts_with(b"Adobe") => meta.adobe = true,
            _ => {}
        }
        pos += 2 + length;
    }
    Ok((width, height, meta))
}

/// Etiqueta de orientación (0x0112) del primer IFD de un bloque TIFF.
fn exif_orientation(tiff: &[u8]) -> Option<u8> {
    let little = match tiff.get(..2)? {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let u16_at = |at: usize| -> Option<u16> {
        let b: [u8; 2] = tiff.get(at..at + 2)?.try_into().ok()?;
        Some(if little {
            u16::from_le_bytes(b)
        } else {
            u16::from_be_bytes(b)
        })
    };
    let u32_at = |at: usize| -> Option<u32> {
        let b: [u8; 4] = tiff.get(at..at + 4)?.try_into().ok()?;
        Some(if little {
            u32::from_le_bytes(b)
        } else {
            u32::from_be_bytes(b)
        })
    };
    let ifd = u32_at(4)? as usize;
    let entries = usize::from(u16_at(ifd)?);
    for i in 0..entries {
        let entry = ifd.checked_add(2 + i * 12)?;
        if u16_at(entry)? == 0x0112 {
            let value = u16_at(entry + 8)?;
            return u8::try_from(value).ok().filter(|v| (1..=8).contains(v));
        }
    }
    None
}

fn decode_jpeg(data: &[u8]) -> Result<(Image, f64)> {
    let (width, height, meta) = jpeg_header(data)?;
    let decoder = teseo::jpeg::Decoder::new(data)?;
    let (w, h) = (decoder.width(), decoder.height());
    if (w as u32, h as u32) != (width, height) {
        return Err(Error::new("JPEG corrupto: las dimensiones no coinciden"));
    }
    let components = decoder.components();
    let mut rgb = vec![0u8; w * h * 3];
    decoder.decode(None, &mut |y, row| {
        let Some(out) = rgb.get_mut(y * w * 3..(y + 1) * w * 3) else {
            return;
        };
        match components {
            1 => {
                for (dst, &v) in out.as_chunks_mut::<3>().0.iter_mut().zip(row) {
                    dst.fill(v);
                }
            }
            3 => out.copy_from_slice(row),
            _ => {
                for (dst, p) in out
                    .as_chunks_mut::<3>()
                    .0
                    .iter_mut()
                    .zip(row.as_chunks::<4>().0)
                {
                    // Los CMYK de Adobe guardan 255 como "sin tinta".
                    let (c, m, yy, k) = if meta.adobe {
                        (p[0], p[1], p[2], p[3])
                    } else {
                        (255 - p[0], 255 - p[1], 255 - p[2], 255 - p[3])
                    };
                    let mul = |a: u8, b: u8| ((u32::from(a) * u32::from(b) + 127) / 255) as u8;
                    dst.copy_from_slice(&[mul(c, k), mul(m, k), mul(yy, k)]);
                }
            }
        }
    })?;
    let image = Image::new(w as u32, h as u32, rgb)?;
    Ok((orient(image, meta.orientation), meta.dpi()))
}

/// Gira o voltea la imagen según la orientación EXIF (1 a 8).
fn orient(image: Image, orientation: u8) -> Image {
    if !(2..=8).contains(&orientation) {
        return image;
    }
    let (w, h) = (image.width as usize, image.height as usize);
    let (dw, dh) = if orientation >= 5 { (h, w) } else { (w, h) };
    let mut rgb = Vec::with_capacity(dw * dh * 3);
    for y in 0..dh {
        for x in 0..dw {
            let (sx, sy) = match orientation {
                2 => (w - 1 - x, y),
                3 => (w - 1 - x, h - 1 - y),
                4 => (x, h - 1 - y),
                5 => (y, x),
                6 => (y, h - 1 - x),
                7 => (w - 1 - y, h - 1 - x),
                _ => (w - 1 - y, x),
            };
            let at = (sy * w + sx) * 3;
            rgb.extend_from_slice(&image.rgb[at..at + 3]);
        }
    }
    Image {
        width: dw as u32,
        height: dh as u32,
        rgb,
    }
}

// ---------------------------------------------------------------------------
// PPM

/// Ancho, alto y desplazamiento de los píxeles de un P6 de 8 bits.
fn ppm_header(data: &[u8]) -> Result<(u32, u32, usize)> {
    let bad = |what: &str| Error::new(format!("PPM no válido: {what}"));
    if !data.starts_with(b"P6") {
        return Err(bad("falta P6"));
    }
    let mut pos = 2;
    let mut fields = [0u64; 3];
    for field in &mut fields {
        // Comentarios con `#` hasta el fin de línea y espacios entre campos.
        loop {
            match data.get(pos) {
                Some(b'#') => {
                    while data.get(pos).is_some_and(|&c| c != b'\n') {
                        pos += 1;
                    }
                }
                Some(c) if c.is_ascii_whitespace() => pos += 1,
                _ => break,
            }
        }
        let start = pos;
        let mut value = 0u64;
        while let Some(&c) = data.get(pos).filter(|c| c.is_ascii_digit()) {
            value = value * 10 + u64::from(c - b'0');
            if value > u64::from(u32::MAX) {
                return Err(bad("número desmesurado"));
            }
            pos += 1;
        }
        if pos == start {
            return Err(bad("cabecera incompleta"));
        }
        *field = value;
    }
    // Un único espacio separa la cabecera de los píxeles.
    if !data.get(pos).is_some_and(|c| c.is_ascii_whitespace()) {
        return Err(bad("cabecera incompleta"));
    }
    pos += 1;
    let [width, height, max] = fields;
    if max != 255 {
        return Err(Error::new(
            "PPM no admitido: solo se admiten 8 bits por canal",
        ));
    }
    check_pixels(width, height)?;
    let needed = (width * height * 3) as usize;
    if data.len() - pos < needed {
        return Err(bad("datos truncados"));
    }
    Ok((width as u32, height as u32, pos))
}

fn decode_ppm(data: &[u8]) -> Result<Image> {
    let (width, height, start) = ppm_header(data)?;
    let len = width as usize * height as usize * 3;
    Ok(Image::new(
        width,
        height,
        data[start..start + len].to_vec(),
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jpeg_out::{JpegOptions, encode};
    use crate::pdf_out::PdfWriter;

    pub(crate) fn gradient(width: u32, height: u32) -> Image {
        let mut rgb = Vec::new();
        for y in 0..height {
            for x in 0..width {
                rgb.extend([
                    (x * 255 / width.max(1)) as u8,
                    (y * 255 / height.max(1)) as u8,
                    128,
                ]);
            }
        }
        Image::new(width, height, rgb).unwrap()
    }

    fn mean_error(a: &Image, b: &Image) -> f64 {
        assert_eq!((a.width, a.height), (b.width, b.height));
        let sum: u64 = a
            .rgb
            .iter()
            .zip(&b.rgb)
            .map(|(&x, &y)| u64::from(x.abs_diff(y)))
            .sum();
        sum as f64 / a.rgb.len() as f64
    }

    fn ppm_bytes(image: &Image) -> Vec<u8> {
        let mut out = format!("P6\n# nota\n{} {}\n255\n", image.width, image.height).into_bytes();
        out.extend_from_slice(&image.rgb);
        out
    }

    #[test]
    fn sniffs_by_content() {
        assert_eq!(sniff(b"P6\n1 1\n255\n").unwrap(), Format::Ppm);
        assert_eq!(sniff(&[0xFF, 0xD8, 0xFF, 0xE0]).unwrap(), Format::Jpeg);
        assert_eq!(sniff(b"%PDF-1.4\n").unwrap(), Format::Pdf);
        assert_eq!(sniff(b"\n\n%PDF-1.7\n").unwrap(), Format::Pdf);
        assert!(sniff(b"GIF89a").is_err());
        assert!(sniff(b"").is_err());
    }

    #[test]
    fn reads_ppm_and_sizes_it_at_300_dpi() {
        let image = gradient(30, 20);
        let input = Input::from_bytes(ppm_bytes(&image)).unwrap();
        assert_eq!((input.format(), input.len()), (Format::Ppm, 1));
        let page = input.page(0).unwrap();
        assert_eq!(page.image, image);
        assert!((page.width_pt - 30.0 * 72.0 / 300.0).abs() < 1e-9);
        assert_eq!(input.size_pt(0).unwrap(), (page.width_pt, page.height_pt));
        assert!(input.page(1).is_err());
    }

    #[test]
    fn rejects_broken_ppm_without_panicking() {
        for data in [
            &b"P6"[..],
            b"P6\n10",
            b"P6\n10 10\n255",
            b"P6\n10 10\n255\nabc",
            b"P6\n10 10\n65535\n",
            b"P6\n99999999999 99999999999\n255\n",
            b"P6\n30000 30000\n255\n",
            b"P6\n0 5\n255\n",
            b"P6\n#",
        ] {
            assert!(Input::from_bytes(data.to_vec()).is_err(), "{data:?}");
        }
    }

    #[test]
    fn reads_jpeg_files() {
        let image = gradient(50, 37);
        let jpeg = encode(&image, &JpegOptions::default()).unwrap();
        let input = Input::from_bytes(jpeg).unwrap();
        assert_eq!(input.format(), Format::Jpeg);
        let page = input.page(0).unwrap();
        assert_eq!((page.image.width, page.image.height), (50, 37));
        assert!(mean_error(&image, &page.image) < 4.0);
    }

    #[test]
    fn rejects_truncated_jpeg() {
        let jpeg = encode(&gradient(40, 40), &JpegOptions::default()).unwrap();
        assert!(Input::from_bytes(jpeg[..30].to_vec()).is_err());
        let input = Input::from_bytes(jpeg[..jpeg.len() / 2].to_vec());
        if let Ok(input) = input {
            // Puede decodificar a medias o fallar, pero sin entrar en pánico.
            let _ = input.page(0);
        }
    }

    /// Inserta un APP1 con EXIF de la orientación dada tras el SOI.
    fn with_orientation(jpeg: &[u8], orientation: u16) -> Vec<u8> {
        let mut tiff = b"MM\0\x2A\0\0\0\x08".to_vec();
        tiff.extend([0, 1, 0x01, 0x12, 0, 3, 0, 0, 0, 1]);
        tiff.extend(orientation.to_be_bytes());
        tiff.extend([0, 0, 0, 0, 0, 0]);
        let mut body = b"Exif\0\0".to_vec();
        body.extend(tiff);
        let mut out = jpeg[..2].to_vec();
        out.extend([0xFF, 0xE1]);
        out.extend((body.len() as u16 + 2).to_be_bytes());
        out.extend(body);
        out.extend(&jpeg[2..]);
        out
    }

    #[test]
    fn applies_exif_orientation() {
        // 4x2 con la esquina superior izquierda roja.
        let mut rgb = vec![255u8; 4 * 2 * 3];
        rgb[..3].copy_from_slice(&[255, 0, 0]);
        let image = Image::new(4, 2, rgb).unwrap();
        let rotated = orient(image.clone(), 6);
        assert_eq!((rotated.width, rotated.height), (2, 4));
        // Girar 90° en sentido horario lleva la esquina superior izquierda a la superior derecha.
        assert_eq!(&rotated.rgb[3..6], &[255, 0, 0]);
        assert_eq!(&rotated.rgb[..3], &[255, 255, 255]);
        let flipped = orient(image.clone(), 2);
        assert_eq!(&flipped.rgb[9..12], &[255, 0, 0]);
        assert_eq!(orient(image.clone(), 1), image);
        for o in 2..=8 {
            let n = orient(image.clone(), o);
            assert_eq!(n.rgb.len(), image.rgb.len());
        }
        let jpeg = encode(&gradient(32, 16), &JpegOptions::default()).unwrap();
        let input = Input::from_bytes(with_orientation(&jpeg, 6)).unwrap();
        let page = input.page(0).unwrap();
        assert_eq!((page.image.width, page.image.height), (16, 32));
        let (w, h) = input.size_pt(0).unwrap();
        assert!(h > w);
    }

    #[test]
    fn exif_parser_survives_garbage() {
        assert_eq!(exif_orientation(b""), None);
        assert_eq!(exif_orientation(b"II"), None);
        assert_eq!(exif_orientation(b"II*\0\xFF\xFF\xFF\xFF"), None);
        assert_eq!(exif_orientation(b"MM\0*\0\0\0\x08\xFF\xFF"), None);
    }

    /// PDF de una sola imagen que ocupa la página; la página mide `pt` puntos.
    fn scan_pdf(image: &Image, pt: (f64, f64)) -> Vec<u8> {
        let jpeg = encode(
            image,
            &JpegOptions {
                quality: 95,
                ..JpegOptions::default()
            },
        )
        .unwrap();
        let mut writer = PdfWriter::new(Vec::new()).unwrap();
        writer.add_jpeg_page(&jpeg, pt.0, pt.1).unwrap();
        writer.finish().unwrap()
    }

    /// Un escaneo de 412 × 583 a 200 ppp con un sello que es otra imagen.
    fn stamped_scan() -> Vec<u8> {
        let stream = |entries: &str, data: &[u8]| {
            let mut out = format!("<< {entries} /Length {} >>\nstream\n", data.len()).into_bytes();
            out.extend_from_slice(data);
            out.extend_from_slice(b"\nendstream");
            out
        };
        let image = |w: u32, h: u32, rgb: &[u8]| {
            let entries = format!(
                "/Subtype /Image /Width {w} /Height {h} /ColorSpace /DeviceRGB /BitsPerComponent 8"
            );
            stream(&entries, rgb)
        };
        let (w, h) = (412.0 * 72.0 / 200.0, 583.0 * 72.0 / 200.0);
        let page = format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w} {h}] /Contents 4 0 R \
             /Resources << /XObject << /I 5 0 R >> >> /Annots [6 0 R] >>"
        );
        let form = "/Subtype /Form /BBox [0 0 1 1] /Resources << /XObject << /S 8 0 R >> >>";
        let objects = [
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            page.into_bytes(),
            stream("", format!("{w} 0 0 {h} 0 0 cm /I Do").as_bytes()),
            image(412, 583, &gradient(412, 583).rgb),
            b"<< /Subtype /Stamp /Rect [0 0 36 36] /AP << /N 7 0 R >> >>".to_vec(),
            stream(form, b"/S Do"),
            image(1, 1, &[255, 0, 0]),
        ];
        let mut pdf = b"%PDF-1.7\n".to_vec();
        let mut offsets = Vec::new();
        for (i, body) in objects.iter().enumerate() {
            offsets.push(pdf.len());
            pdf.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
            pdf.extend_from_slice(body);
            pdf.extend_from_slice(b"\nendobj\n");
        }
        let xref = pdf.len();
        pdf.extend_from_slice(b"xref\n0 9\n0000000000 65535 f \n");
        for offset in offsets {
            pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        let trailer = format!("trailer\n<< /Size 9 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n");
        pdf.extend_from_slice(trailer.as_bytes());
        pdf
    }

    #[test]
    fn a_stamp_does_not_change_the_scan_resolution() {
        let page = Input::from_bytes(stamped_scan()).unwrap().page(0).unwrap();
        assert_eq!((page.image.width, page.image.height), (412, 583));
        // Y el sello está, abajo a la izquierda.
        let corner = (582 - 10) * 412 * 3 + 10 * 3;
        assert_eq!(page.image.rgb[corner..corner + 3], [255, 0, 0]);
    }

    #[test]
    fn scanned_pdf_gives_the_image_pixels_untouched() {
        let image = gradient(412, 583);
        // La página mide lo que ocuparía a 200 ppp.
        let bytes = scan_pdf(&image, (412.0 * 72.0 / 200.0, 583.0 * 72.0 / 200.0));
        let input = Input::from_bytes(bytes).unwrap();
        assert_eq!((input.format(), input.len()), (Format::Pdf, 1));
        let page = input.page(0).unwrap();
        // Sin redibujar: son exactamente los píxeles que decodifica el JPEG.
        let jpeg = encode(
            &image,
            &JpegOptions {
                quality: 95,
                ..JpegOptions::default()
            },
        )
        .unwrap();
        assert_eq!(page.image, decode_jpeg(&jpeg).unwrap().0);
        assert!((page.width_pt - 412.0 * 72.0 / 200.0).abs() < 0.01);
        assert!((page.height_pt - 583.0 * 72.0 / 200.0).abs() < 0.01);
    }

    /// PDF de una página con la `MediaBox` y el contenido dados, que dibuja
    /// el JPEG como `/Im0`.
    fn custom_pdf(jpeg: &[u8], media: [f64; 4], content: &str) -> Vec<u8> {
        let (w, h, _) = crate::jpeg_out::probe(jpeg).unwrap();
        let mut out = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        let mut object = |out: &mut Vec<u8>, body: Vec<u8>| {
            offsets.push(out.len());
            out.extend(format!("{} 0 obj\n", offsets.len()).into_bytes());
            out.extend(body);
            out.extend(b"\nendobj\n");
        };
        object(&mut out, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
        object(
            &mut out,
            b"<< /Type /Pages /Count 1 /Kids [3 0 R] >>".to_vec(),
        );
        object(
            &mut out,
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [{} {} {} {}] /Contents 4 0 R \
                 /Resources << /XObject << /Im0 5 0 R >> >> >>",
                media[0], media[1], media[2], media[3]
            )
            .into_bytes(),
        );
        object(
            &mut out,
            format!(
                "<< /Length {} >>\nstream\n{content}\nendstream",
                content.len()
            )
            .into_bytes(),
        );
        let mut image = format!(
            "<< /Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace /DeviceRGB \
             /BitsPerComponent 8 /Filter /DCTDecode /Length {} >>\nstream\n",
            jpeg.len()
        )
        .into_bytes();
        image.extend(jpeg);
        image.extend(b"\nendstream");
        object(&mut out, image);
        let xref = out.len();
        out.extend(format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len() + 1).into_bytes());
        for offset in &offsets {
            out.extend(format!("{offset:010} 00000 n \n").into_bytes());
        }
        out.extend(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                offsets.len() + 1
            )
            .into_bytes(),
        );
        out
    }

    #[test]
    fn scan_with_margin_is_rendered_at_its_native_resolution() {
        // 400x600 píxeles en 190x285 puntos de una página de 200x300 (el 90,25 %).
        let jpeg = encode(&gradient(400, 600), &JpegOptions::default()).unwrap();
        let pdf = custom_pdf(
            &jpeg,
            [0.0, 0.0, 200.0, 300.0],
            "q 190 0 0 285 5 7 cm /Im0 Do Q",
        );
        let page = Input::from_bytes(pdf).unwrap().page(0).unwrap();
        // 400 px / 190 pt de ancho y 600 / 285 de alto: 2,105 px por punto; la
        // página de 300 pt de alto mide 632 px.
        assert_eq!(page.image.height, 632);
        assert_eq!(page.image.width, 421);
        assert_eq!((page.width_pt, page.height_pt), (200.0, 300.0));
    }

    #[test]
    fn page_with_other_drawing_is_rendered_not_copied() {
        let jpeg = encode(&gradient(300, 300), &JpegOptions::default()).unwrap();
        // Un rectángulo negro encima del escaneo: no se puede copiar sin más.
        let pdf = custom_pdf(
            &jpeg,
            [0.0, 0.0, 150.0, 150.0],
            "q 150 0 0 150 0 0 cm /Im0 Do Q 0 g 0 0 50 50 re f",
        );
        let page = Input::from_bytes(pdf).unwrap().page(0).unwrap();
        assert_eq!((page.image.width, page.image.height), (300, 300));
        // El rectángulo cubre la esquina inferior izquierda.
        let at = (280 * 300 + 10) * 3;
        assert!(page.image.rgb[at] < 20, "{}", page.image.rgb[at]);
    }

    #[test]
    fn explicit_side_overrides_scan_size() {
        let bytes = scan_pdf(&gradient(412, 583), (300.0, 400.0));
        let mut input = Input::from_bytes(bytes).unwrap();
        input.set_side(Some(200));
        let page = input.page(0).unwrap();
        assert_eq!(page.image.height, 200);
        assert_eq!(page.image.width, 150);
    }

    #[test]
    fn page_without_image_uses_300_dpi() {
        let mut writer = PdfWriter::new(Vec::new()).unwrap();
        // Una imagen diminuta no cuenta como escaneo: se cae a 300 ppp.
        let tiny = encode(&gradient(8, 8), &JpegOptions::default()).unwrap();
        writer.add_jpeg_page(&tiny, 72.0, 144.0).unwrap();
        let input = Input::from_bytes(writer.finish().unwrap()).unwrap();
        let page = input.page(0).unwrap();
        assert_eq!((page.image.width, page.image.height), (300, 600));
    }

    #[test]
    fn huge_page_is_rejected_not_allocated() {
        let tiny = encode(&gradient(8, 8), &JpegOptions::default()).unwrap();
        let mut writer = PdfWriter::new(Vec::new()).unwrap();
        writer.add_jpeg_page(&tiny, 14400.0, 14400.0).unwrap();
        let input = Input::from_bytes(writer.finish().unwrap()).unwrap();
        // 14400 pt a 300 ppp son 60000 px por lado: 3600 megapíxeles.
        let err = input.page(0).unwrap_err();
        assert!(err.message().contains("megapíxeles"), "{err}");
    }

    #[test]
    fn open_reads_from_disk_and_corrupt_pdf_fails() {
        let dir = std::env::temp_dir().join(format!("pliego-es-input-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.bin");
        std::fs::write(&path, ppm_bytes(&gradient(5, 5))).unwrap();
        assert_eq!(Input::open(&path).unwrap().page(0).unwrap().image.width, 5);
        std::fs::write(&path, b"%PDF-1.4\nbasura").unwrap();
        assert!(Input::open(&path).is_err());
        assert!(Input::open(dir.join("no-existe")).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
