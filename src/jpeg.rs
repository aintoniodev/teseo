//! Decodificador JPEG con Huffman (ITU-T T.81, SOF0, SOF1 y SOF2 de 8 bits)
//! con 1, 3 o 4 componentes, cualquier submuestreo e intervalos de reinicio.
//!
//! Se entrega fila a fila. Con un solo barrido entrelazado solo se guarda una
//! fila de MCU; con varios barridos, los planos enteros. La crominancia
//! submuestreada se repite (sin interpolar). La IDCT es en coma flotante y
//! redondea al entero más próximo. El progresivo está en `progressive`; el
//! aritmético no se admite.

mod entropy;
mod idct;
mod progressive;
#[cfg(test)]
mod progressive_tests;
#[cfg(test)]
mod tests;

use crate::error::Error;
use entropy::{BitReader, Huffman};

/// Píxeles como máximo de una imagen.
pub const MAX_PIXELS: u64 = 1 << 28;
const MAX_SCANS: usize = 16;

#[derive(Debug, Clone, Copy, Default)]
struct Component {
    id: u8,
    h: usize,
    v: usize,
    quant: usize,
    /// Bloques de 8x8 que cubren la imagen en cada dirección.
    wide: usize,
    high: usize,
}

struct Frame {
    width: usize,
    height: usize,
    count: usize,
    components: [Component; 4],
    h_max: usize,
    v_max: usize,
    mcus_wide: usize,
    mcus_high: usize,
}

/// Tablas y parámetros vigentes en un punto del fichero.
#[derive(Clone, Default)]
struct Tables {
    quant: [Option<[u16; 64]>; 4],
    dc: [Option<Huffman>; 4],
    ac: [Option<Huffman>; 4],
    restart: usize,
    adobe: Option<u8>,
}

/// Imagen con la cabecera leída hasta el primer barrido.
pub struct Decoder<'a> {
    data: &'a [u8],
    pos: usize,
    tables: Tables,
    frame: Frame,
    progressive: bool,
}

/// Componente dentro de un barrido.
#[derive(Clone, Copy)]
struct ScanComponent {
    index: usize,
    dc: usize,
    ac: usize,
}

/// Muestras decodificadas de un componente: `rows` filas que dan la vuelta.
struct Plane {
    samples: Vec<u8>,
    stride: usize,
    rows: usize,
}

impl Plane {
    /// Copia el bloque `(x, y)`; las filas dan la vuelta en múltiplos de 8.
    fn put(&mut self, x: usize, y: usize, pixels: &[u8; 64]) {
        let top = (y * 8) % self.rows;
        for (i, line) in pixels.as_chunks::<8>().0.iter().enumerate() {
            let start = (top + i) * self.stride + x * 8;
            if let Some(target) = self.samples.get_mut(start..start + 8) {
                target.copy_from_slice(line);
            }
        }
    }
}

impl<'a> Decoder<'a> {
    pub fn new(data: &'a [u8]) -> Result<Self, Error> {
        if data.get(..2) != Some(&[0xFF, 0xD8]) {
            return Err(bad("falta SOI"));
        }
        let mut pos = 2;
        let mut tables = Tables::default();
        let mut frame = None;
        let mut progressive = false;
        loop {
            let (marker, start) = next_marker(data, pos)?;
            if marker == 0xDA {
                let frame = frame.ok_or_else(|| bad("barrido sin marco"))?;
                return Ok(Decoder {
                    data,
                    pos: start,
                    tables,
                    frame,
                    progressive,
                });
            }
            let (body, end) = segment(data, start)?;
            match marker {
                0xC0..=0xC2 if frame.is_none() => {
                    progressive = marker == 0xC2;
                    frame = Some(parse_frame(body)?);
                }
                0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF => {
                    return Err(Error::Unsupported(format!("JPEG SOF 0x{marker:02X}")));
                }
                _ => tables.read(marker, body)?,
            }
            pos = end;
        }
    }

    pub fn width(&self) -> usize {
        self.frame.width
    }

    pub fn height(&self) -> usize {
        self.frame.height
    }

    pub fn components(&self) -> usize {
        self.frame.count
    }

    /// Decodifica y entrega cada fila de arriba abajo, con las componentes
    /// entrelazadas y ya convertidas (YCbCr a RGB, YCCK a CMYK).
    /// `transform` es `/ColorTransform`; el marcador de Adobe manda sobre él.
    pub fn decode(
        mut self,
        transform: Option<bool>,
        sink: &mut dyn FnMut(usize, &[u8]),
    ) -> Result<(), Error> {
        let transform = self.uses_transform(transform);
        if self.progressive {
            return self.decode_progressive(transform, sink);
        }
        // Cada bloque gasta al menos dos bits: así las dimensiones de la
        // cabecera no obligan a reservar más de lo que los datos justifican.
        let blocks: u64 = self.frame.components[..self.frame.count]
            .iter()
            .map(|c| c.wide as u64 * c.high as u64)
            .sum();
        if blocks > self.data.len() as u64 * 4 {
            return Err(bad("datos truncados"));
        }
        let mut scan = parse_scan(&self.frame, self.data, self.pos)?;
        let strips = scan.0.len() == self.frame.count;
        let mut planes = self.planes(strips);
        let mut pending = self.frame.count;
        let mut row = vec![0u8; self.frame.width * self.frame.count];
        let mut emitted = 0;
        for _ in 0..MAX_SCANS {
            let (components, start) = scan;
            let mut emit = |planes: &[Plane], limit: usize| {
                while emitted < limit {
                    self.row(planes, emitted, transform, &mut row);
                    sink(emitted, &row);
                    emitted += 1;
                }
            };
            let end = self.scan(&components, start, &mut planes, strips, &mut emit)?;
            pending = pending.saturating_sub(components.len());
            if pending == 0 {
                emit(&planes, self.frame.height);
                return Ok(());
            }
            scan = self.next_scan(end)?;
        }
        Err(bad("demasiados barridos"))
    }

    fn next_scan(&mut self, mut pos: usize) -> Result<(Vec<ScanComponent>, usize), Error> {
        loop {
            let (marker, start) = next_marker(self.data, pos)?;
            if marker == 0xDA {
                return parse_scan(&self.frame, self.data, start);
            }
            if marker == 0xD9 {
                return Err(bad("faltan barridos"));
            }
            let (body, end) = segment(self.data, start)?;
            self.tables.read(marker, body)?;
            pos = end;
        }
    }

    fn uses_transform(&self, parameter: Option<bool>) -> bool {
        let count = self.frame.count;
        if count < 3 {
            return false;
        }
        match self.tables.adobe {
            Some(kind) => kind != 0,
            None => parameter.unwrap_or_else(|| {
                let ids = [0, 1, 2].map(|i| self.frame.components[i].id);
                count == 3 && ids != *b"RGB"
            }),
        }
    }

    fn planes(&self, strips: bool) -> Vec<Plane> {
        self.frame.components[..self.frame.count]
            .iter()
            .map(|c| {
                let stride = self.frame.mcus_wide * c.h * 8;
                let rows = if strips {
                    c.v * 8
                } else {
                    self.frame.mcus_high * c.v * 8
                };
                Plane {
                    samples: vec![0; stride * rows],
                    stride,
                    rows,
                }
            })
            .collect()
    }

    /// Decodifica un barrido y devuelve dónde sigue el fichero. Con `strips`,
    /// entrega las filas tras cada fila de MCU.
    fn scan(
        &self,
        components: &[ScanComponent],
        start: usize,
        planes: &mut [Plane],
        strips: bool,
        emit: &mut dyn FnMut(&[Plane], usize),
    ) -> Result<usize, Error> {
        let frame = &self.frame;
        let single = components.len() == 1;
        let (wide, high) = if single {
            let c = &frame.components[components[0].index];
            (c.wide, c.high)
        } else {
            (frame.mcus_wide, frame.mcus_high)
        };
        let mut reader = BitReader::new(self.data, start);
        let mut predictors = [0i32; 4];
        let mut done = 0usize;
        for mcu_row in 0..high {
            for mcu_col in 0..wide {
                if self.tables.restart != 0 && done != 0 && done.is_multiple_of(self.tables.restart)
                {
                    reader.restart()?;
                    predictors = [0; 4];
                }
                done += 1;
                for &part in components {
                    let c = &frame.components[part.index];
                    let (h, v) = if single { (1, 1) } else { (c.h, c.v) };
                    for block in 0..h * v {
                        let x = mcu_col * h + block % h;
                        let y = mcu_row * v + block / h;
                        let predictor = &mut predictors[part.index];
                        self.block(&mut reader, part, predictor, &mut planes[part.index], x, y)?;
                    }
                }
            }
            if strips {
                let rows = if single { 8 } else { frame.v_max * 8 };
                emit(planes, frame.height.min((mcu_row + 1) * rows));
            }
        }
        reader.finish()
    }

    /// Decodifica, descuantiza y transforma el bloque `(x, y)` de un plano.
    fn block(
        &self,
        reader: &mut BitReader<'_>,
        part: ScanComponent,
        predictor: &mut i32,
        plane: &mut Plane,
        x: usize,
        y: usize,
    ) -> Result<(), Error> {
        let quant_index = self.frame.components[part.index].quant;
        let (Some(dc), Some(ac), Some(quant)) = (
            &self.tables.dc[part.dc],
            &self.tables.ac[part.ac],
            &self.tables.quant[quant_index],
        ) else {
            return Err(bad("falta una tabla"));
        };
        let mut block = [0i32; 64];
        reader.coefficients(dc, ac, predictor, quant, &mut block)?;
        plane.put(x, y, &idct::transform(&block));
        Ok(())
    }

    /// Junta la fila `y` de todos los planos y convierte el color.
    fn row(&self, planes: &[Plane], y: usize, transform: bool, out: &mut [u8]) {
        let frame = &self.frame;
        let count = frame.count;
        for (i, (c, plane)) in frame.components.iter().zip(planes).enumerate() {
            let line = (y * c.v / frame.v_max) % plane.rows;
            let samples = &plane.samples[line * plane.stride..][..plane.stride];
            let pixels = out.iter_mut().skip(i).step_by(count);
            if c.h == frame.h_max {
                for (slot, &sample) in pixels.zip(samples) {
                    *slot = sample;
                }
            } else {
                for (x, slot) in pixels.enumerate() {
                    *slot = samples[x * c.h / frame.h_max];
                }
            }
        }
        if transform {
            let inverted = count == 4;
            for pixel in out.chunks_exact_mut(count) {
                let rgb = ycbcr_to_rgb(pixel[0], pixel[1], pixel[2]);
                for (slot, value) in pixel.iter_mut().zip(rgb) {
                    *slot = if inverted { 255 - value } else { value };
                }
            }
        }
    }
}

impl Tables {
    /// Lee un segmento de tablas; los demás se ignoran.
    fn read(&mut self, marker: u8, body: &[u8]) -> Result<(), Error> {
        match marker {
            0xDB => self.read_quant(body),
            0xC4 => self.read_huffman(body),
            0xDD => {
                let bytes: [u8; 2] = body.try_into().map_err(|_| bad("DRI"))?;
                self.restart = usize::from(u16::from_be_bytes(bytes));
                Ok(())
            }
            0xEE if body.len() >= 12 && body.starts_with(b"Adobe") => {
                self.adobe = Some(body[11]);
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn read_quant(&mut self, mut body: &[u8]) -> Result<(), Error> {
        while let Some((&head, rest)) = body.split_first() {
            let wide = match head >> 4 {
                0 => 1,
                1 => 2,
                _ => return Err(bad("precisión de DQT")),
            };
            let values = rest.get(..64 * wide).ok_or_else(|| bad("DQT truncado"))?;
            let mut table = [0u16; 64];
            for (slot, value) in table.iter_mut().zip(values.chunks_exact(wide)) {
                *slot = value.iter().fold(0, |total, &b| total << 8 | u16::from(b));
            }
            *self
                .quant
                .get_mut(usize::from(head & 15))
                .ok_or_else(|| bad("identificador de DQT"))? = Some(table);
            body = &rest[64 * wide..];
        }
        Ok(())
    }

    fn read_huffman(&mut self, mut body: &[u8]) -> Result<(), Error> {
        while let Some((&head, rest)) = body.split_first() {
            let counts: &[u8; 16] = rest.first_chunk().ok_or_else(|| bad("DHT truncado"))?;
            let total: usize = counts.iter().map(|&c| usize::from(c)).sum();
            let symbols = rest
                .get(16..16 + total)
                .ok_or_else(|| bad("DHT truncado"))?;
            let tables = match head >> 4 {
                0 => &mut self.dc,
                1 => &mut self.ac,
                _ => return Err(bad("clase de DHT")),
            };
            *tables
                .get_mut(usize::from(head & 15))
                .ok_or_else(|| bad("identificador de DHT"))? = Some(Huffman::new(counts, symbols)?);
            body = &rest[16 + total..];
        }
        Ok(())
    }
}

fn bad(what: &str) -> Error {
    Error::Invalid(format!("JPEG: {what}"))
}

/// Busca el siguiente marcador desde `pos` y devuelve dónde empieza su cuerpo.
fn next_marker(data: &[u8], mut pos: usize) -> Result<(u8, usize), Error> {
    loop {
        match data.get(pos..pos + 2) {
            Some(&[0xFF, marker]) if marker != 0xFF && marker != 0 => {
                if !matches!(marker, 0x01 | 0xD0..=0xD8) {
                    return Ok((marker, pos + 2));
                }
                pos += 2;
            }
            Some(_) => pos += 1,
            None => return Err(bad("datos truncados")),
        }
    }
}

/// Cuerpo de un segmento con longitud y posición que le sigue.
fn segment(data: &[u8], start: usize) -> Result<(&[u8], usize), Error> {
    let length = data
        .get(start..start + 2)
        .map(|b| usize::from(u16::from_be_bytes([b[0], b[1]])))
        .filter(|&l| l >= 2)
        .ok_or_else(|| bad("segmento sin longitud"))?;
    let body = data
        .get(start + 2..start + length)
        .ok_or_else(|| bad("segmento truncado"))?;
    Ok((body, start + length))
}

fn parse_frame(body: &[u8]) -> Result<Frame, Error> {
    let [precision, h1, h0, w1, w0, count, rest @ ..] = body else {
        return Err(bad("SOF truncado"));
    };
    if *precision != 8 {
        return Err(Error::Unsupported(format!("JPEG de {precision} bits")));
    }
    let width = usize::from(u16::from_be_bytes([*w1, *w0]));
    let height = usize::from(u16::from_be_bytes([*h1, *h0]));
    let count = usize::from(*count);
    if width == 0 || height == 0 || width as u64 * height as u64 > MAX_PIXELS {
        return Err(bad("dimensiones no admitidas"));
    }
    if !matches!(count, 1 | 3 | 4) || rest.len() < count * 3 {
        return Err(bad("número de componentes no admitido"));
    }
    let mut components = [Component::default(); 4];
    for (slot, spec) in components
        .iter_mut()
        .zip(rest.as_chunks::<3>().0.iter().take(count))
    {
        let (h, v) = (usize::from(spec[1] >> 4), usize::from(spec[1] & 15));
        if !(1..=4).contains(&h) || !(1..=4).contains(&v) || spec[2] > 3 {
            return Err(bad("componente no válido"));
        }
        // Con un solo componente los bloques van en orden de fila.
        let (h, v) = if count == 1 { (1, 1) } else { (h, v) };
        *slot = Component {
            id: spec[0],
            h,
            v,
            quant: usize::from(spec[2]),
            ..Component::default()
        };
    }
    let h_max = components[..count].iter().map(|c| c.h).max().unwrap_or(1);
    let v_max = components[..count].iter().map(|c| c.v).max().unwrap_or(1);
    for c in &mut components[..count] {
        c.wide = (width * c.h).div_ceil(h_max).div_ceil(8);
        c.high = (height * c.v).div_ceil(v_max).div_ceil(8);
    }
    Ok(Frame {
        width,
        height,
        count,
        components,
        h_max,
        v_max,
        mcus_wide: width.div_ceil(8 * h_max),
        mcus_high: height.div_ceil(8 * v_max),
    })
}

/// Cabecera SOS: componentes, banda espectral (`ss..=se`), aproximación
/// sucesiva (`ah`, `al`) y dónde empiezan los datos.
struct ScanHeader {
    components: Vec<ScanComponent>,
    ss: u8,
    se: u8,
    ah: u8,
    al: u8,
    start: usize,
}

/// Lee la cabecera de un barrido secuencial.
fn parse_scan(
    frame: &Frame,
    data: &[u8],
    start: usize,
) -> Result<(Vec<ScanComponent>, usize), Error> {
    let header = parse_scan_header(frame, data, start)?;
    let count = header.components.len();
    // Con varios barridos solo se admiten los de un componente.
    if count != 1 && count != frame.count {
        return Err(Error::Unsupported("JPEG con barridos parciales".into()));
    }
    Ok((header.components, header.start))
}

fn parse_scan_header(frame: &Frame, data: &[u8], start: usize) -> Result<ScanHeader, Error> {
    let (body, end) = segment(data, start)?;
    let (&count, rest) = body.split_first().ok_or_else(|| bad("SOS vacío"))?;
    let count = usize::from(count);
    if count == 0 || count > frame.count || rest.len() < count * 2 + 3 {
        return Err(bad("SOS no válido"));
    }
    let mut out = Vec::with_capacity(count);
    for spec in rest.as_chunks::<2>().0.iter().take(count) {
        let index = frame.components[..frame.count]
            .iter()
            .position(|c| c.id == spec[0])
            .ok_or_else(|| bad("componente desconocido en SOS"))?;
        let (dc, ac) = (usize::from(spec[1] >> 4), usize::from(spec[1] & 15));
        if dc > 3 || ac > 3 || out.iter().any(|s: &ScanComponent| s.index == index) {
            return Err(bad("SOS no válido"));
        }
        out.push(ScanComponent { index, dc, ac });
    }
    Ok(ScanHeader {
        components: out,
        ss: rest[count * 2],
        se: rest[count * 2 + 1],
        ah: rest[count * 2 + 2] >> 4,
        al: rest[count * 2 + 2] & 15,
        start: end,
    })
}

fn ycbcr_to_rgb(y: u8, cb: u8, cr: u8) -> [u8; 3] {
    let y = f32::from(y);
    let cb = f32::from(cb) - 128.0;
    let cr = f32::from(cr) - 128.0;
    // La conversión a `u8` satura y el 0,5 redondea.
    [
        (y + 1.402 * cr + 0.5) as u8,
        (y - 0.344_136 * cb - 0.714_136 * cr + 0.5) as u8,
        (y + 1.772 * cb + 0.5) as u8,
    ]
}
