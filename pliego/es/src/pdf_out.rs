//! Escritor de PDF por flujo: una página a la vez, cada una una imagen JPEG.

use crate::{Error, Result};
use std::io::Write;

/// Número de objeto del catálogo, del árbol de páginas y de `/Info`: se
/// reservan al principio porque el árbol solo se puede escribir al final.
const CATALOG: usize = 1;
const PAGES: usize = 2;
const INFO: usize = 3;
const FIRST_PAGE_OBJECT: usize = 4;

/// Lado máximo de una página en puntos: el que admite Acrobat (200 pulgadas).
const MAX_SIDE_PT: f64 = 14400.0;

/// Escribe un PDF página a página en cualquier `Write`.
///
/// Solo guarda en memoria las posiciones de los objetos y los números de las
/// páginas, nunca sus datos. Cada página es un XObject de imagen `/DCTDecode`
/// que llena la `MediaBox`. Si el destino es un archivo conviene envolverlo
/// en un `BufWriter`.
///
/// ```
/// use pliego_es::PdfWriter;
/// # let jpeg = pliego_es::encode(
/// #     &teseo::image::Image::new(2, 2, vec![255; 12]).unwrap(),
/// #     &Default::default(),
/// # ).unwrap();
/// let mut writer = PdfWriter::new(Vec::new()).unwrap();
/// writer.add_jpeg_page(&jpeg, 595.0, 842.0).unwrap();
/// let pdf: Vec<u8> = writer.finish().unwrap();
/// assert!(pdf.starts_with(b"%PDF-"));
/// ```
pub struct PdfWriter<W: Write> {
    out: W,
    written: u64,
    /// Posición de cada objeto; el índice es el número de objeto menos uno.
    offsets: Vec<u64>,
    pages: Vec<usize>,
}

impl<W: Write> PdfWriter<W> {
    /// Escribe la cabecera y deja el documento listo para recibir páginas.
    pub fn new(out: W) -> Result<Self> {
        let mut writer = Self {
            out,
            written: 0,
            offsets: vec![0; FIRST_PAGE_OBJECT - 1],
            pages: Vec::new(),
        };
        // Los bytes altos del comentario avisan de que el archivo es binario.
        writer.put(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n")?;
        Ok(writer)
    }

    /// Número de páginas escritas hasta ahora.
    pub fn len(&self) -> usize {
        self.pages.len()
    }

    pub fn is_empty(&self) -> bool {
        self.pages.is_empty()
    }

    /// Añade una página con un JPEG, que debe ser de 1 o 3 componentes. La
    /// página mide `width_pt` por `height_pt` puntos (1/72 de pulgada) y la
    /// imagen la cubre entera.
    pub fn add_jpeg_page(&mut self, jpeg: &[u8], width_pt: f64, height_pt: f64) -> Result<()> {
        let valid = |v: f64| v.is_finite() && v > 0.0 && v <= MAX_SIDE_PT;
        if !valid(width_pt) || !valid(height_pt) {
            return Err(Error::new(format!(
                "tamaño de página no válido: {width_pt}x{height_pt} puntos"
            )));
        }
        let (width, height, components) = crate::jpeg_out::probe(jpeg)?;
        let color_space = match components {
            1 => "DeviceGray",
            3 => "DeviceRGB",
            n => {
                return Err(Error::new(format!(
                    "JPEG de {n} componentes no admitido en la salida"
                )));
            }
        };
        let page = self.offsets.len() + 1;
        let (content, image) = (page + 1, page + 2);
        let (w, h) = (number(width_pt), number(height_pt));

        self.begin_object()?;
        self.put(
            format!(
                "{page} 0 obj\n<< /Type /Page /Parent {PAGES} 0 R /MediaBox [0 0 {w} {h}] \
                 /Resources << /XObject << /Im0 {image} 0 R >> >> /Contents {content} 0 R >>\n\
                 endobj\n"
            )
            .as_bytes(),
        )?;

        let draw = format!("q {w} 0 0 {h} 0 0 cm /Im0 Do Q\n");
        self.begin_object()?;
        self.put(
            format!(
                "{content} 0 obj\n<< /Length {} >>\nstream\n{draw}endstream\nendobj\n",
                draw.len()
            )
            .as_bytes(),
        )?;

        self.begin_object()?;
        self.put(
            format!(
                "{image} 0 obj\n<< /Type /XObject /Subtype /Image /Width {width} /Height {height} \
                 /ColorSpace /{color_space} /BitsPerComponent 8 /Filter /DCTDecode \
                 /Length {} >>\nstream\n",
                jpeg.len()
            )
            .as_bytes(),
        )?;
        self.put(jpeg)?;
        self.put(b"\nendstream\nendobj\n")?;
        self.pages.push(page);
        Ok(())
    }

    /// Escribe el árbol de páginas, `/Info`, la tabla xref y el final, y
    /// devuelve el destino. Falla si no se añadió ninguna página.
    pub fn finish(mut self) -> Result<W> {
        if self.pages.is_empty() {
            return Err(Error::new("un PDF necesita al menos una página"));
        }
        self.offsets[CATALOG - 1] = self.written;
        self.put(
            format!("{CATALOG} 0 obj\n<< /Type /Catalog /Pages {PAGES} 0 R >>\nendobj\n")
                .as_bytes(),
        )?;

        self.offsets[PAGES - 1] = self.written;
        let kids: Vec<String> = self.pages.iter().map(|p| format!("{p} 0 R")).collect();
        self.put(
            format!(
                "{PAGES} 0 obj\n<< /Type /Pages /Count {} /Kids [{}] >>\nendobj\n",
                self.pages.len(),
                kids.join(" ")
            )
            .as_bytes(),
        )?;

        self.offsets[INFO - 1] = self.written;
        self.put(format!("{INFO} 0 obj\n<< /Producer (Pliego) >>\nendobj\n").as_bytes())?;

        let xref = self.written;
        let count = self.offsets.len() + 1;
        let mut table = format!("xref\n0 {count}\n0000000000 65535 f \n");
        for offset in &self.offsets {
            table.push_str(&format!("{offset:010} 00000 n \n"));
        }
        table.push_str(&format!(
            "trailer\n<< /Size {count} /Root {CATALOG} 0 R /Info {INFO} 0 R >>\nstartxref\n{xref}\n%%EOF\n"
        ));
        self.put(table.as_bytes())?;
        self.out.flush()?;
        Ok(self.out)
    }

    fn begin_object(&mut self) -> Result<()> {
        self.offsets.push(self.written);
        Ok(())
    }

    fn put(&mut self, bytes: &[u8]) -> Result<()> {
        self.out.write_all(bytes)?;
        self.written += bytes.len() as u64;
        Ok(())
    }
}

/// Número PDF con hasta tres decimales y sin ceros sobrantes.
fn number(value: f64) -> String {
    let text = format!("{value:.3}");
    text.trim_end_matches('0').trim_end_matches('.').to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jpeg_out::{JpegOptions, encode};
    use teseo::document::Document;
    use teseo::image::Image;
    use teseo::pages::PageTree;
    use teseo::render::{Options, render};
    use teseo::view::{View, page_size_pt};

    fn picture(width: u32, height: u32, seed: u32) -> Image {
        let mut rgb = Vec::new();
        for y in 0..height {
            for x in 0..width {
                let (fx, fy) = (x as f32 / width as f32, y as f32 / height as f32);
                rgb.extend([
                    (30.0 + 190.0 * fx) as u8,
                    (40.0 + 150.0 * fy + seed as f32 * 7.0) as u8,
                    (220.0 - 100.0 * fx * fy) as u8,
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

    #[test]
    fn number_formatting() {
        assert_eq!(number(595.0), "595");
        assert_eq!(number(841.8898), "841.89");
        assert_eq!(number(0.5), "0.5");
        assert_eq!(number(12.0004), "12");
    }

    #[test]
    fn writes_pages_of_different_sizes_that_teseo_reads_back() {
        let sizes = [(120u32, 160u32), (200, 90), (33, 47), (64, 64)];
        let points = [
            (300.0, 400.0),
            (500.5, 225.25),
            (100.0, 142.0),
            (72.0, 72.0),
        ];
        let mut writer = PdfWriter::new(Vec::new()).unwrap();
        let sources: Vec<Image> = sizes
            .iter()
            .enumerate()
            .map(|(i, &(w, h))| picture(w, h, i as u32))
            .collect();
        for (image, &(w, h)) in sources.iter().zip(&points) {
            let jpeg = encode(
                image,
                &JpegOptions {
                    quality: 95,
                    ..JpegOptions::default()
                },
            )
            .unwrap();
            writer.add_jpeg_page(&jpeg, w, h).unwrap();
        }
        assert_eq!(writer.len(), 4);
        let bytes = writer.finish().unwrap();
        assert!(bytes.ends_with(b"%%EOF\n"));
        assert!(bytes.windows(15).any(|w| w == b"/Producer (Plie"));

        let doc = Document::from_bytes(bytes).unwrap();
        let tree = PageTree::open(&doc).unwrap();
        assert_eq!(tree.len(), 4);
        for (k, (source, &(w, h))) in sources.iter().zip(&points).enumerate() {
            let page = tree.page(&doc, k as u32 + 1).unwrap();
            let (pw, ph) = page_size_pt(&page);
            assert!((pw - w).abs() < 0.01 && (ph - h).abs() < 0.01, "página {k}");
            let side = source.width.max(source.height);
            let view = View::new(&page, side);
            assert_eq!((view.width, view.height), (source.width, source.height));
            let scene = teseo::content::build_scene(&doc, &page).unwrap();
            let rendered = render(&scene, &view, &Options::default()).unwrap();
            let error = mean_error(source, &rendered);
            assert!(error < 4.0, "página {k}: error medio {error:.2}");
        }
    }

    #[test]
    fn xref_offsets_point_at_their_objects() {
        let jpeg = encode(&picture(16, 16, 0), &JpegOptions::default()).unwrap();
        let mut writer = PdfWriter::new(Vec::new()).unwrap();
        writer.add_jpeg_page(&jpeg, 100.0, 100.0).unwrap();
        writer.add_jpeg_page(&jpeg, 50.0, 80.0).unwrap();
        let bytes = writer.finish().unwrap();
        let text = String::from_utf8_lossy(&bytes);
        let start: usize = text
            .rsplit("startxref\n")
            .next()
            .unwrap()
            .lines()
            .next()
            .unwrap()
            .parse()
            .unwrap();
        assert!(bytes[start..].starts_with(b"xref\n0 10\n"));
        let entries = &bytes[start + b"xref\n0 10\n".len()..];
        for (n, entry) in entries.chunks(20).take(10).enumerate().skip(1) {
            assert_eq!(entry.len(), 20);
            let offset: usize = std::str::from_utf8(&entry[..10]).unwrap().parse().unwrap();
            assert!(
                bytes[offset..].starts_with(format!("{n} 0 obj").as_bytes()),
                "objeto {n}"
            );
        }
    }

    #[test]
    fn rejects_bad_pages() {
        let jpeg = encode(&picture(8, 8, 0), &JpegOptions::default()).unwrap();
        let mut writer = PdfWriter::new(Vec::new()).unwrap();
        assert!(writer.add_jpeg_page(&jpeg, 0.0, 10.0).is_err());
        assert!(writer.add_jpeg_page(&jpeg, f64::NAN, 10.0).is_err());
        assert!(writer.add_jpeg_page(&jpeg, 10.0, 99999.0).is_err());
        assert!(writer.add_jpeg_page(b"no es jpeg", 10.0, 10.0).is_err());
        assert!(writer.is_empty());
        assert!(writer.finish().is_err());
    }

    #[test]
    fn io_errors_are_reported() {
        struct Full;
        impl Write for Full {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("disco lleno"))
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        assert!(PdfWriter::new(Full).is_err());
    }
}
