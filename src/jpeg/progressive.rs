//! JPEG progresivo (T.81 anexo G): los barridos van completando los
//! coeficientes de toda la imagen y la IDCT se hace al final, fila de MCU a
//! fila de MCU.

use super::entropy::{BitReader, Huffman, ZIGZAG};
use super::{
    Decoder, Plane, ScanComponent, ScanHeader, bad, idct, next_marker, parse_scan_header, segment,
};
use crate::error::Error;

/// Barridos como máximo: la secuencia habitual usa unos 10, y una de un
/// coeficiente por barrido en color, unos 190.
const MAX_SCANS: usize = 256;
/// Bloques de coeficientes como máximo (512 MiB), además del límite que
/// imponen los datos.
const MAX_BLOCKS: u64 = 1 << 22;
/// Bloques de coeficientes que se guardan a la vez (128 MiB). Con más, los
/// barridos se recorren una vez por cada banda de filas de MCU.
const BAND_BLOCKS: u64 = 1 << 20;
/// Mayor desplazamiento de la aproximación sucesiva (T.81, tabla B.3).
const MAX_SHIFT: u8 = 13;
/// Coeficiente que ningún barrido ha traído todavía.
const UNSEEN: u8 = u8::MAX;

/// Coeficientes de un componente, sin descuantizar y en orden de zigzag.
struct Coefficients {
    blocks: Vec<[i16; 64]>,
    /// Bloques por fila, contando los de relleno de los MCU.
    stride: usize,
    /// Filas de bloques de la banda: `blocks` guarda solo estas.
    first: usize,
    end: usize,
    /// De los bloques de las filas anteriores, qué coeficientes no son cero:
    /// es lo que pide decodificar los refinamientos.
    nonzero: Vec<u64>,
    /// Por coeficiente, el `Al` del último barrido que lo trajo.
    shift: [u8; 64],
    /// Tabla vigente en el primer barrido del componente.
    quant: Option<[u16; 64]>,
}

/// Estado del descodificador de entropía dentro de un intervalo de reinicio.
#[derive(Default)]
struct Run {
    predictors: [i32; 4],
    /// Bloques que faltan de la racha de fin de banda.
    end_of_band: u32,
}

impl Decoder<'_> {
    pub(super) fn decode_progressive(
        mut self,
        transform: bool,
        sink: &mut dyn FnMut(usize, &[u8]),
    ) -> Result<(), Error> {
        let rows = self.band_rows()?;
        if rows >= self.frame.mcus_high {
            return self.decode_band((0, rows), transform, sink);
        }
        let (pos, tables) = (self.pos, self.tables.clone());
        for first in (0..self.frame.mcus_high).step_by(rows) {
            (self.pos, self.tables) = (pos, tables.clone());
            self.decode_band((first, rows), transform, sink)?;
        }
        Ok(())
    }

    /// Recorre los barridos y entrega las filas de MCU `first..first + rows`.
    pub(super) fn decode_band(
        &mut self,
        (first, rows): (usize, usize),
        transform: bool,
        sink: &mut dyn FnMut(usize, &[u8]),
    ) -> Result<(), Error> {
        let end = self.frame.mcus_high.min(first.saturating_add(rows));
        let mut coefficients = self.coefficients(first, end);
        let mut header = parse_scan_header(&self.frame, self.data, self.pos)?;
        for _ in 0..MAX_SCANS {
            self.admit(&header, &mut coefficients)?;
            let at = self.progressive_scan(&header, &mut coefficients)?;
            match self.next_progressive_scan(at) {
                Ok(Some(next)) => header = next,
                Ok(None) => return self.render(&coefficients, (first, end), transform, sink),
                // Sin EOI solo vale si no quedaba nada por llegar.
                Err(error) => {
                    let complete = coefficients.iter().all(|c| c.shift == [0; 64]);
                    if !complete {
                        return Err(error);
                    }
                    return self.render(&coefficients, (first, end), transform, sink);
                }
            }
        }
        Err(bad("demasiados barridos"))
    }

    /// Filas de MCU por banda, si los datos justifican las dimensiones.
    fn band_rows(&self) -> Result<usize, Error> {
        let frame = &self.frame;
        let components = &frame.components[..frame.count];
        let total: u64 = components
            .iter()
            .map(|c| (frame.mcus_wide * c.h) as u64 * (frame.mcus_high * c.v) as u64)
            .sum();
        // El primer barrido DC gasta al menos un bit por bloque visible.
        let visible: u64 = components
            .iter()
            .map(|c| c.wide as u64 * c.high as u64)
            .sum();
        if visible > self.data.len() as u64 * 8 {
            return Err(bad("datos truncados"));
        }
        if total > MAX_BLOCKS {
            return Err(Error::Unsupported(
                "JPEG progresivo demasiado grande".into(),
            ));
        }
        let per_row = total / frame.mcus_high.max(1) as u64;
        Ok(if total <= BAND_BLOCKS {
            frame.mcus_high
        } else {
            (BAND_BLOCKS / per_row.max(1)).max(1) as usize
        })
    }

    /// Los coeficientes de las filas de MCU `first..end`, a cero.
    fn coefficients(&self, first: usize, end: usize) -> Vec<Coefficients> {
        let frame = &self.frame;
        frame.components[..frame.count]
            .iter()
            .map(|c| {
                let wide = frame.mcus_wide * c.h;
                Coefficients {
                    blocks: vec![[0; 64]; wide * (end - first) * c.v],
                    stride: wide,
                    first: first * c.v,
                    end: end * c.v,
                    nonzero: vec![0; wide * first * c.v],
                    shift: [UNSEEN; 64],
                    quant: None,
                }
            })
            .collect()
    }

    /// Comprueba que el barrido sigue la progresión (T.81 §G.1.1.1) y la anota.
    fn admit(&self, header: &ScanHeader, all: &mut [Coefficients]) -> Result<(), Error> {
        let &ScanHeader { ss, se, ah, al, .. } = header;
        let band = if ss == 0 {
            se == 0
        } else {
            ss <= se && se < 64 && header.components.len() == 1
        };
        if !band || al > MAX_SHIFT || (ah != 0 && ah != al + 1) {
            return Err(bad("barrido progresivo no válido"));
        }
        let expected = if ah == 0 { UNSEEN } else { ah };
        for part in &header.components {
            let c = &mut all[part.index];
            let band = usize::from(ss)..=usize::from(se);
            if (ss != 0 && c.shift[0] == UNSEEN)
                || c.shift[band.clone()].iter().any(|&s| s != expected)
            {
                return Err(bad("barrido fuera de la progresión"));
            }
            c.shift[band].fill(al);
            if c.quant.is_none() {
                let index = self.frame.components[part.index].quant;
                c.quant = Some(self.tables.quant[index].ok_or_else(|| bad("falta una tabla"))?);
            }
        }
        Ok(())
    }

    /// Cabecera del barrido siguiente, o nada si llega EOI.
    fn next_progressive_scan(&mut self, mut pos: usize) -> Result<Option<ScanHeader>, Error> {
        loop {
            let (marker, start) = next_marker(self.data, pos)?;
            match marker {
                0xDA => return parse_scan_header(&self.frame, self.data, start).map(Some),
                0xD9 => return Ok(None),
                _ => {
                    let (body, end) = segment(self.data, start)?;
                    self.tables.read(marker, body)?;
                    pos = end;
                }
            }
        }
    }

    /// Decodifica un barrido y devuelve dónde sigue el fichero.
    fn progressive_scan(
        &self,
        header: &ScanHeader,
        all: &mut [Coefficients],
    ) -> Result<usize, Error> {
        let frame = &self.frame;
        let single = header.components.len() == 1;
        let (wide, high) = if single {
            let c = &frame.components[header.components[0].index];
            (c.wide, c.high)
        } else {
            (frame.mcus_wide, frame.mcus_high)
        };
        let mut reader = BitReader::new(self.data, header.start);
        let mut run = Run::default();
        let restart = self.tables.restart;
        for mcu in 0..wide * high {
            if restart != 0 && mcu != 0 && mcu.is_multiple_of(restart) {
                reader.restart()?;
                run = Run::default();
            }
            let (mcu_col, mcu_row) = (mcu % wide, mcu / wide);
            for &part in &header.components {
                let c = &frame.components[part.index];
                let (h, v) = if single { (1, 1) } else { (c.h, c.v) };
                let target = &mut all[part.index];
                for block in 0..h * v {
                    let x = mcu_col * h + block % h;
                    let y = mcu_row * v + block / h;
                    // Lo de debajo de la banda no hace falta: el barrido
                    // siguiente se busca por su marcador.
                    if y >= target.end {
                        if single {
                            return Ok(header.start);
                        }
                        continue;
                    }
                    if y >= target.first {
                        let at = (y - target.first) * target.stride + x;
                        let block = &mut target.blocks[at];
                        self.progressive_block(&mut reader, header, part, &mut run, block)?;
                        continue;
                    }
                    let mask = &mut target.nonzero[y * target.stride + x];
                    let mut block = [0i16; 64];
                    for (k, value) in block.iter_mut().enumerate() {
                        *value = i16::from(*mask >> k & 1 != 0);
                    }
                    self.progressive_block(&mut reader, header, part, &mut run, &mut block)?;
                    *mask = block
                        .iter()
                        .enumerate()
                        .fold(0, |mask, (k, &v)| mask | u64::from(v != 0) << k);
                }
            }
        }
        reader.finish()
    }

    fn progressive_block(
        &self,
        reader: &mut BitReader<'_>,
        header: &ScanHeader,
        part: ScanComponent,
        run: &mut Run,
        block: &mut [i16; 64],
    ) -> Result<(), Error> {
        let missing = || bad("falta una tabla");
        match (header.ss, header.ah) {
            (0, 0) => {
                let table = self.tables.dc[part.dc].as_ref().ok_or_else(missing)?;
                let predictor = &mut run.predictors[part.index];
                first_dc(reader, table, predictor, header.al, block)
            }
            (0, _) => {
                if reader.bit()? {
                    block[0] |= 1 << header.al;
                }
                Ok(())
            }
            (_, ah) => {
                let table = self.tables.ac[part.ac].as_ref().ok_or_else(missing)?;
                let band = usize::from(header.ss)..usize::from(header.se) + 1;
                if ah != 0 {
                    refine_ac(reader, table, band, header.al, &mut run.end_of_band, block)
                } else {
                    first_ac(reader, table, band, header.al, &mut run.end_of_band, block)
                }
            }
        }
    }

    /// Descuantiza, transforma y entrega, fila de MCU a fila de MCU.
    fn render(
        &self,
        all: &[Coefficients],
        (first, end): (usize, usize),
        transform: bool,
        sink: &mut dyn FnMut(usize, &[u8]),
    ) -> Result<(), Error> {
        let frame = &self.frame;
        // Un componente sin ningún barrido no se puede pintar.
        if all.iter().any(|c| c.quant.is_none()) {
            return Err(bad("faltan barridos"));
        }
        let mut planes = self.planes(true);
        let mut row = vec![0u8; frame.width * frame.count];
        let mut emitted = first * frame.v_max * 8;
        for mcu_row in first..end {
            for ((c, source), plane) in frame.components.iter().zip(all).zip(&mut planes) {
                render_row(source, plane, mcu_row * c.v, c.v);
            }
            let limit = frame.height.min((mcu_row + 1) * frame.v_max * 8);
            while emitted < limit {
                self.row(&planes, emitted, transform, &mut row);
                sink(emitted, &row);
                emitted += 1;
            }
        }
        Ok(())
    }
}

/// Transforma `count` filas de bloques desde `first`.
fn render_row(source: &Coefficients, plane: &mut Plane, first: usize, count: usize) {
    let Some(quant) = &source.quant else {
        return;
    };
    for y in first..first + count {
        let blocks = &source.blocks[(y - source.first) * source.stride..][..source.stride];
        for (x, coefficients) in blocks.iter().enumerate() {
            let mut block = [0i32; 64];
            for ((&position, &value), &step) in ZIGZAG.iter().zip(coefficients).zip(quant) {
                block[usize::from(position)] = i32::from(value).saturating_mul(i32::from(step));
            }
            plane.put(x, y, &idct::transform(&block));
        }
    }
}

/// Valor desplazado `al` bits, saturado a lo que cabe en un coeficiente.
fn scaled(value: i32, al: u8) -> i16 {
    (value << al).clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16
}

fn first_dc(
    reader: &mut BitReader<'_>,
    table: &Huffman,
    predictor: &mut i32,
    al: u8,
    block: &mut [i16; 64],
) -> Result<(), Error> {
    reader.fill();
    let size = u32::from(reader.symbol(table)?);
    if size > 15 {
        return Err(bad("categoría DC"));
    }
    *predictor = predictor
        .saturating_add(reader.signed(size)?)
        .clamp(-32768, 32767);
    block[0] = scaled(*predictor, al);
    Ok(())
}

/// Longitud de una racha de fin de banda (T.81 §G.1.2.2), con este bloque.
fn band_run(reader: &mut BitReader<'_>, bits: u32) -> Result<u32, Error> {
    reader.fill();
    Ok((1 << bits) + reader.take(bits)?)
}

fn first_ac(
    reader: &mut BitReader<'_>,
    table: &Huffman,
    band: std::ops::Range<usize>,
    al: u8,
    end_of_band: &mut u32,
    block: &mut [i16; 64],
) -> Result<(), Error> {
    if *end_of_band > 0 {
        *end_of_band -= 1;
        return Ok(());
    }
    let mut k = band.start;
    while k < band.end {
        reader.fill();
        let symbol = reader.symbol(table)?;
        let (run, size) = (usize::from(symbol >> 4), u32::from(symbol & 15));
        if size == 0 {
            if run != 15 {
                *end_of_band = band_run(reader, run as u32)? - 1;
                break;
            }
            k += 16;
            continue;
        }
        k += run;
        if k >= band.end {
            return Err(bad("coeficiente fuera de la banda"));
        }
        block[k] = scaled(reader.signed(size)?, al);
        k += 1;
    }
    Ok(())
}

/// Bit de corrección de un coeficiente que ya no era cero (T.81 §G.1.2.3).
fn correct(reader: &mut BitReader<'_>, value: &mut i16, al: u8) -> Result<(), Error> {
    let step = 1i16 << al;
    if reader.bit()? && *value & step == 0 {
        *value = value.saturating_add(if *value < 0 { -step } else { step });
    }
    Ok(())
}

fn refine_ac(
    reader: &mut BitReader<'_>,
    table: &Huffman,
    band: std::ops::Range<usize>,
    al: u8,
    end_of_band: &mut u32,
    block: &mut [i16; 64],
) -> Result<(), Error> {
    let mut k = band.start;
    while *end_of_band == 0 && k < band.end {
        reader.fill();
        let symbol = reader.symbol(table)?;
        let (mut run, size) = (symbol >> 4, symbol & 15);
        let new = match size {
            0 if run != 15 => {
                *end_of_band = band_run(reader, u32::from(run))?;
                break;
            }
            0 => 0,
            1 if reader.bit()? => 1i16 << al,
            1 => -(1i16 << al),
            _ => return Err(bad("coeficiente de refinamiento")),
        };
        // Salta `run` coeficientes a cero, corrigiendo los demás al pasar.
        while k < band.end {
            if block[k] != 0 {
                correct(reader, &mut block[k], al)?;
            } else if run == 0 {
                break;
            } else {
                run -= 1;
            }
            k += 1;
        }
        if new != 0 {
            if k >= band.end {
                return Err(bad("coeficiente fuera de la banda"));
            }
            block[k] = new;
        }
        k += 1;
    }
    if *end_of_band > 0 {
        for value in block.iter_mut().take(band.end).skip(k) {
            if *value != 0 {
                correct(reader, value, al)?;
            }
        }
        *end_of_band -= 1;
    }
    Ok(())
}
