//! Cabeceras del flujo de código (ISO/IEC 15444-1, anexo A): principal y de
//! cada parte de tesela.

use super::bad;
use super::reader::Reader;
use crate::error::Error;

pub(crate) const SOC: u16 = 0xFF4F;
pub(crate) const SIZ: u16 = 0xFF51;
const COD: u16 = 0xFF52;
const COC: u16 = 0xFF53;
const QCD: u16 = 0xFF5C;
const QCC: u16 = 0xFF5D;
const RGN: u16 = 0xFF5E;
const POC: u16 = 0xFF5F;
const PPM: u16 = 0xFF60;
const PPT: u16 = 0xFF61;
pub(crate) const SOT: u16 = 0xFF90;
pub(crate) const SOD: u16 = 0xFF93;
pub(crate) const EOC: u16 = 0xFFD9;

/// Componentes como mucho: PDF no usa más de 32.
const MAX_COMPONENTS: usize = 32;
/// Cambios de progresión como mucho por cabecera.
const MAX_CHANGES: usize = 256;

#[derive(Debug, Clone, Copy)]
pub(crate) struct Component {
    /// Bits por muestra. Con o sin signo, se entregan desplazadas igual.
    pub depth: u8,
    pub dx: u32,
    pub dy: u32,
}

/// Marcador `SIZ`.
#[derive(Debug)]
pub(crate) struct Size {
    pub x1: u32,
    pub y1: u32,
    pub x0: u32,
    pub y0: u32,
    pub tile_width: u32,
    pub tile_height: u32,
    pub tile_x0: u32,
    pub tile_y0: u32,
    pub components: Vec<Component>,
}

impl Size {
    pub(crate) fn tiles_across(&self) -> u32 {
        (self.x1 - self.tile_x0).div_ceil(self.tile_width)
    }

    pub(crate) fn tiles_down(&self) -> u32 {
        (self.y1 - self.tile_y0).div_ceil(self.tile_height)
    }
}

/// Estilo de codificación de un componente (`SPcod`/`SPcoc`).
#[derive(Debug, Clone)]
pub(crate) struct Style {
    pub levels: u8,
    /// Exponentes del ancho y alto de bloque.
    pub block: (u8, u8),
    pub modes: u8,
    pub reversible: bool,
    /// Exponentes de recinto por resolución; vacío si son los máximos.
    pub precincts: Vec<(u8, u8)>,
}

/// Cuantización de un componente (`Sqcd` y `SPqcd`).
#[derive(Debug, Clone)]
pub(crate) struct Quant {
    pub style: u8,
    pub guard: u8,
    /// Exponente y mantisa de cada sub-banda.
    pub steps: Vec<(u8, u16)>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Coding {
    /// `Scod`: recintos, `SOP` y `EPH`.
    pub flags: u8,
    pub order: u8,
    pub layers: u16,
    pub transform: bool,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Change {
    pub resolutions: (u8, u8),
    pub components: (usize, usize),
    pub layers: u16,
    pub order: u8,
}

/// Los marcadores de codificación de una cabecera.
#[derive(Debug, Default)]
pub(crate) struct Markers {
    pub coding: Option<(Coding, Style)>,
    pub styles: Vec<(usize, Style)>,
    pub quant: Option<Quant>,
    pub quants: Vec<(usize, Quant)>,
    pub roi: Vec<(usize, u8)>,
    pub changes: Vec<Change>,
    /// Cabeceras de paquete empaquetadas (`PPM` o `PPT`), por índice.
    pub packed: Vec<(u8, Vec<u8>)>,
}

impl Markers {
    /// Las cabeceras empaquetadas, en el orden de su índice.
    pub(crate) fn packed_data(&mut self) -> Vec<u8> {
        self.packed.sort_by_key(|(index, _)| *index);
        self.packed.iter().flat_map(|(_, d)| d.clone()).collect()
    }

    /// Añade el marcador `code` de cuerpo `body`. Los desconocidos se saltan.
    pub(crate) fn read(&mut self, code: u16, body: &[u8], count: usize) -> Result<(), Error> {
        let mut r = Reader::new(body);
        match code {
            COD => {
                let flags = r.u8()?;
                let coding = Coding {
                    flags,
                    order: r.u8()?,
                    layers: r.u16()?,
                    transform: r.u8()? != 0,
                };
                self.coding = Some((coding, style(&mut r, flags & 1 != 0)?));
            }
            COC => {
                let component = r.component(count)?;
                let precincts = r.u8()? & 1 != 0;
                self.styles.push((component, style(&mut r, precincts)?));
            }
            QCD => self.quant = Some(quant(&mut r)?),
            QCC => {
                let component = r.component(count)?;
                self.quants.push((component, quant(&mut r)?));
            }
            RGN => {
                let component = r.component(count)?;
                r.u8()?;
                self.roi.push((component, r.u8()?));
            }
            POC => self.changes(&mut r, count)?,
            PPM | PPT => {
                let index = r.u8()?;
                self.packed.push((index, r.rest().to_vec()));
            }
            _ => {}
        }
        Ok(())
    }

    fn changes(&mut self, r: &mut Reader<'_>, count: usize) -> Result<(), Error> {
        while r.remaining() >= 7 && self.changes.len() < MAX_CHANGES {
            let first_resolution = r.u8()?;
            let first = r.component(count)?;
            let layers = r.u16()?;
            let end_resolution = r.u8()?;
            let mut end = r.component(count)?;
            if end == 0 {
                end = 256;
            }
            self.changes.push(Change {
                resolutions: (first_resolution, end_resolution),
                components: (first, end),
                layers,
                order: r.u8()?,
            });
        }
        Ok(())
    }
}

fn style(r: &mut Reader<'_>, precincts: bool) -> Result<Style, Error> {
    let levels = r.u8()?;
    let (width, height) = ((r.u8()? & 0xF) + 2, (r.u8()? & 0xF) + 2);
    let modes = r.u8()?;
    let reversible = r.u8()? == 1;
    if levels > 32 || width > 10 || height > 10 || width + height > 12 {
        return Err(bad("estilo de codificación no válido"));
    }
    let mut sizes = Vec::new();
    if precincts {
        for resolution in 0..=levels {
            let byte = r.u8()?;
            let size = (byte & 0xF, byte >> 4);
            if resolution > 0 && (size.0 == 0 || size.1 == 0) {
                return Err(bad("recinto no válido"));
            }
            sizes.push(size);
        }
    }
    Ok(Style {
        levels,
        block: (width, height),
        modes,
        reversible,
        precincts: sizes,
    })
}

fn quant(r: &mut Reader<'_>) -> Result<Quant, Error> {
    let byte = r.u8()?;
    let style = byte & 0x1F;
    let mut steps = Vec::new();
    while steps.len() < 97 {
        if style == 0 {
            let Ok(value) = r.u8() else { break };
            steps.push((value >> 3, 0));
        } else {
            let Ok(value) = r.u16() else { break };
            steps.push(((value >> 11) as u8, value & 0x7FF));
        }
    }
    if steps.is_empty() || style > 2 {
        return Err(bad("cuantización no válida"));
    }
    Ok(Quant {
        style,
        guard: byte >> 5,
        steps,
    })
}

pub(crate) fn size(body: &[u8]) -> Result<Size, Error> {
    let mut r = Reader::new(body);
    r.u16()?;
    let (x1, y1, x0, y0) = (r.u32()?, r.u32()?, r.u32()?, r.u32()?);
    let (tile_width, tile_height) = (r.u32()?, r.u32()?);
    let (tile_x0, tile_y0) = (r.u32()?, r.u32()?);
    let count = usize::from(r.u16()?);
    if count == 0 || count > MAX_COMPONENTS {
        return Err(bad("número de componentes no admitido"));
    }
    let mut components = Vec::with_capacity(count);
    for _ in 0..count {
        let depth = r.u8()?;
        let component = Component {
            depth: (depth & 0x7F) + 1,
            dx: u32::from(r.u8()?),
            dy: u32::from(r.u8()?),
        };
        if component.depth > 38 || component.dx == 0 || component.dy == 0 {
            return Err(bad("componente no válido"));
        }
        components.push(component);
    }
    let size = Size {
        x1,
        y1,
        x0,
        y0,
        tile_width,
        tile_height,
        tile_x0,
        tile_y0,
        components,
    };
    check_size(&size)?;
    Ok(size)
}

/// Lado de la rejilla de referencia como mucho.
const MAX_SIDE: u32 = 1 << 24;
const MAX_TILES: u64 = 65_535;

fn check_size(s: &Size) -> Result<(), Error> {
    if s.x1 <= s.x0 || s.y1 <= s.y0 || s.x1 > MAX_SIDE || s.y1 > MAX_SIDE {
        return Err(bad("tamaño de imagen no válido"));
    }
    let first_tile_covers = |start: u32, size: u32, origin: u32| {
        start <= origin && u64::from(start) + u64::from(size) > u64::from(origin)
    };
    if !first_tile_covers(s.tile_x0, s.tile_width, s.x0)
        || !first_tile_covers(s.tile_y0, s.tile_height, s.y0)
        || u64::from(s.tiles_across()) * u64::from(s.tiles_down()) > MAX_TILES
    {
        return Err(bad("teselas no válidas"));
    }
    Ok(())
}
