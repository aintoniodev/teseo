//! Informe HTML autocontenido para comparar cada página antes y después.

use crate::jpeg_out::probe;
use crate::{Error, Result};
use std::io::Write;

const HEAD: &str = r#"<!doctype html>
<html lang="es">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Pliego: antes y después</title>
<style>
:root {
  color-scheme: light dark;
  --fondo: #f4f3ef; --tarjeta: #fff; --texto: #1d1d1b; --tenue: #6b6a64; --acento: #2b6cb0;
}
@media (prefers-color-scheme: dark) {
  :root { --fondo: #161614; --tarjeta: #222220; --texto: #ecebe6; --tenue: #9b9a92; --acento: #7ab0e8; }
}
* { box-sizing: border-box; }
body { margin: 0; background: var(--fondo); color: var(--texto); font: 16px/1.4 system-ui, sans-serif; }
main { max-width: 60rem; margin: 0 auto; padding: 1.5rem 1rem 3rem; }
h1 { font-size: 1.4rem; margin: 0 0 .25rem; }
.ayuda { margin: 0 0 1.5rem; color: var(--tenue); }
section { background: var(--tarjeta); border-radius: .75rem; padding: 1rem; margin: 0 0 1.5rem; }
h2 { font-size: 1rem; margin: 0 0 .75rem; }
.cmp { --p: 50; position: relative; width: 100%; max-height: 90vh; margin: 0 auto; overflow: hidden;
  border-radius: .5rem; cursor: ew-resize; touch-action: pan-y; user-select: none; -webkit-user-select: none; }
.cmp:focus-visible { outline: 3px solid var(--acento); outline-offset: 2px; }
.cmp img { position: absolute; inset: 0; width: 100%; height: 100%; object-fit: contain; pointer-events: none; }
.antes { clip-path: inset(0 calc(100% - var(--p) * 1%) 0 0); }
.asa { position: absolute; top: 0; bottom: 0; left: calc(var(--p) * 1%); width: 3px; margin-left: -1.5px;
  background: #fff; box-shadow: 0 0 0 1px rgb(0 0 0 / .45); pointer-events: none; }
.asa::after { content: "\2194"; position: absolute; top: 50%; left: 50%; width: 2.5rem; height: 2.5rem;
  margin: -1.25rem 0 0 -1.25rem; border-radius: 50%; background: #fff; color: #222; display: grid;
  place-items: center; font-size: 1.25rem; box-shadow: 0 1px 6px rgb(0 0 0 / .5); }
.etiqueta { position: absolute; top: .5rem; padding: .15rem .5rem; border-radius: 1rem; font-size: .8rem;
  background: rgb(0 0 0 / .6); color: #fff; pointer-events: none; }
.etiqueta.izq { left: .5rem; } .etiqueta.der { right: .5rem; }
</style>
</head>
<body>
<main>
<h1>Antes y después</h1>
<p class="ayuda">Arrastra el divisor, o usa las flechas del teclado, para comparar el original (izquierda) con la página restaurada (derecha).</p>
"#;

const TAIL: &str = r#"</main>
<script>
for (const caja of document.querySelectorAll(".cmp")) {
  const poner = v => {
    v = Math.max(0, Math.min(100, v));
    caja.style.setProperty("--p", v);
    caja.setAttribute("aria-valuenow", Math.round(v));
    caja.setAttribute("aria-valuetext", "Original hasta el " + Math.round(v) + " %");
  };
  const en = e => {
    const r = caja.getBoundingClientRect();
    poner((e.clientX - r.left) / r.width * 100);
  };
  caja.addEventListener("pointerdown", e => { caja.setPointerCapture(e.pointerId); en(e); });
  caja.addEventListener("pointermove", e => { if (caja.hasPointerCapture(e.pointerId)) en(e); });
  caja.addEventListener("keydown", e => {
    const v = +caja.getAttribute("aria-valuenow");
    const paso = e.shiftKey ? 20 : 5;
    const nuevo = { ArrowLeft: v - paso, ArrowDown: v - paso, ArrowRight: v + paso, ArrowUp: v + paso,
      PageDown: v - 20, PageUp: v + 20, Home: 0, End: 100 }[e.key];
    if (nuevo !== undefined) { e.preventDefault(); poner(nuevo); }
  });
}
</script>
</body>
</html>
"#;

/// Escribe un informe de comparación página a página, sin guardarlas todas.
///
/// Cada página lleva sus dos JPEG incrustados en base64, así que el archivo no
/// necesita nada más para abrirse.
pub struct ReportWriter<W: Write> {
    out: W,
    count: usize,
}

impl<W: Write> ReportWriter<W> {
    /// Escribe la cabecera del documento.
    pub fn new(mut out: W) -> Result<Self> {
        out.write_all(HEAD.as_bytes())?;
        Ok(Self { out, count: 0 })
    }

    /// Añade una página con su `title` y los JPEG del original y del resultado.
    pub fn add(&mut self, title: &str, before: &[u8], after: &[u8]) -> Result<()> {
        let (width, height, _) = probe(after)?;
        probe(before)?;
        self.count += 1;
        let n = self.count;
        write!(
            self.out,
            "<section>\n<h2>{}</h2>\n<div class=\"cmp\" role=\"slider\" tabindex=\"0\" \
             aria-label=\"Original y restaurada, {}\" aria-valuemin=\"0\" aria-valuemax=\"100\" \
             aria-valuenow=\"50\" aria-valuetext=\"Original hasta el 50 %\" \
             style=\"aspect-ratio: {width} / {height}\">\n",
            escape(title),
            escape(&format!("página {n}"))
        )?;
        self.image("despues", "Restaurada", after)?;
        self.image("antes", "Original", before)?;
        self.out.write_all(
            b"<span class=\"asa\"></span><span class=\"etiqueta izq\">Original</span>\
              <span class=\"etiqueta der\">Restaurada</span>\n</div>\n</section>\n",
        )?;
        Ok(())
    }

    fn image(&mut self, class: &str, alt: &str, jpeg: &[u8]) -> Result<()> {
        write!(
            self.out,
            "<img class=\"{class}\" alt=\"{alt}\" draggable=\"false\" src=\"data:image/jpeg;base64,"
        )?;
        write_base64(&mut self.out, jpeg)?;
        self.out.write_all(b"\">\n")?;
        Ok(())
    }

    /// Cierra el documento y devuelve el destino. Falla si no hay páginas.
    pub fn finish(mut self) -> Result<W> {
        if self.count == 0 {
            return Err(Error::new("el informe necesita al menos una página"));
        }
        self.out.write_all(TAIL.as_bytes())?;
        self.out.flush()?;
        Ok(self.out)
    }
}

/// Escribe de una vez un informe con `(título, JPEG original, JPEG restaurado)`
/// por página.
pub fn write_report(out: &mut impl Write, pairs: &[(&str, &[u8], &[u8])]) -> Result<()> {
    let mut report = ReportWriter::new(out)?;
    for &(title, before, after) in pairs {
        report.add(title, before, after)?;
    }
    report.finish()?;
    Ok(())
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Base64 estándar con relleno, escrito por trozos para no duplicar los datos.
fn write_base64(out: &mut impl Write, data: &[u8]) -> std::io::Result<()> {
    // Múltiplo de 3 para que solo el último trozo lleve relleno.
    const CHUNK: usize = 3 * 4096;
    let mut buffer = Vec::with_capacity(CHUNK / 3 * 4);
    for chunk in data.chunks(CHUNK) {
        buffer.clear();
        for group in chunk.chunks(3) {
            let n = group.len();
            let v = (u32::from(group[0]) << 16)
                | (u32::from(*group.get(1).unwrap_or(&0)) << 8)
                | u32::from(*group.get(2).unwrap_or(&0));
            buffer.push(ALPHABET[(v >> 18) as usize & 63]);
            buffer.push(ALPHABET[(v >> 12) as usize & 63]);
            buffer.push(if n > 1 {
                ALPHABET[(v >> 6) as usize & 63]
            } else {
                b'='
            });
            buffer.push(if n > 2 {
                ALPHABET[v as usize & 63]
            } else {
                b'='
            });
        }
        out.write_all(&buffer)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jpeg_out::{JpegOptions, encode};
    use teseo::image::Image;

    fn jpeg(width: u32, height: u32, tone: u8) -> Vec<u8> {
        let image = Image::new(width, height, vec![tone; (width * height * 3) as usize]).unwrap();
        encode(&image, &JpegOptions::default()).unwrap()
    }

    fn decode_base64(text: &str) -> Vec<u8> {
        let value = |c: u8| ALPHABET.iter().position(|&a| a == c).unwrap() as u32;
        let mut out = Vec::new();
        for group in text.as_bytes().chunks(4) {
            let pad = group.iter().filter(|&&c| c == b'=').count();
            let v = group
                .iter()
                .filter(|&&c| c != b'=')
                .fold(0u32, |acc, &c| (acc << 6) | value(c))
                << (6 * pad);
            for i in 0..3 - pad {
                out.push((v >> (16 - 8 * i)) as u8);
            }
        }
        out
    }

    fn encoded(data: &[u8]) -> String {
        let mut out = Vec::new();
        write_base64(&mut out, data).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn base64_matches_rfc_4648_vectors() {
        for (plain, coded) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(encoded(plain.as_bytes()), coded);
        }
        // Un dato de más de un trozo, con todos los valores de byte.
        let data: Vec<u8> = (0..40_000u32).map(|i| (i * 7 + i / 256) as u8).collect();
        assert_eq!(decode_base64(&encoded(&data)), data);
    }

    #[test]
    fn report_has_a_slider_per_page_and_round_trips_the_images() {
        let pairs: Vec<(String, Vec<u8>, Vec<u8>)> = (0..3u8)
            .map(|i| {
                (
                    format!("Página {} <&\"x\">", i + 1),
                    jpeg(24 + u32::from(i), 18, 60 * i),
                    jpeg(20, 30 + u32::from(i), 200),
                )
            })
            .collect();
        let borrowed: Vec<(&str, &[u8], &[u8])> = pairs
            .iter()
            .map(|(t, b, a)| (t.as_str(), b.as_slice(), a.as_slice()))
            .collect();
        let mut out = Vec::new();
        write_report(&mut out, &borrowed).unwrap();
        let html = String::from_utf8(out).unwrap();

        assert!(html.starts_with("<!doctype html>"));
        assert!(html.trim_end().ends_with("</html>"));
        assert_eq!(html.matches("role=\"slider\"").count(), 3);
        assert_eq!(html.matches("tabindex=\"0\"").count(), 3);
        assert_eq!(html.matches("aria-valuenow=\"50\"").count(), 3);
        assert_eq!(
            html.matches("<section>").count(),
            html.matches("</section>").count()
        );
        assert!(html.contains("prefers-color-scheme: dark"));
        assert!(html.contains("pointerdown") && html.contains("ArrowLeft"));
        assert!(html.contains("Página 1 &lt;&amp;&quot;x&quot;&gt;"));
        for external in ["http://", "https://", "src=\"/", "<link"] {
            assert!(!html.contains(external), "recurso externo: {external}");
        }

        // Los URI de datos vuelven a ser los mismos bytes, en orden despues/antes.
        let prefix = "src=\"data:image/jpeg;base64,";
        let found: Vec<Vec<u8>> = html
            .split(prefix)
            .skip(1)
            .map(|rest| decode_base64(&rest[..rest.find('"').unwrap()]))
            .collect();
        assert_eq!(found.len(), 6);
        for (i, (_, before, after)) in pairs.iter().enumerate() {
            assert_eq!(&found[2 * i], after);
            assert_eq!(&found[2 * i + 1], before);
        }
        assert!(html.contains("aspect-ratio: 20 / 30"));
    }

    #[test]
    fn rejects_empty_report_and_non_jpeg() {
        let mut out = Vec::new();
        assert!(write_report(&mut out, &[]).is_err());
        let good = jpeg(8, 8, 1);
        let mut out = Vec::new();
        assert!(write_report(&mut out, &[("a", b"no", &good)]).is_err());
        assert!(write_report(&mut out, &[("a", &good, b"no")]).is_err());
    }
}
