//! Contornos de Liberation Sans y tabla WinAnsi.
//!
//! La fuente va incluida en el ejecutable y se analiza una sola vez, cuando
//! hace falta un glifo.

use crate::error::Error;
use crate::geom::Point;
use crate::scene::{GlyphId, PathBuilder, PathData};
use std::sync::OnceLock;

const FONT_BYTES: &[u8] = include_bytes!("../assets/liberation-sans/LiberationSans-Regular.ttf");

const BULLET: u16 = 0x2022;

const MAX_DEPTH: usize = 16;
const MAX_POINTS: usize = 65_536;
const MAX_COMPONENTS: usize = 256;

const ARG_1_AND_2_ARE_WORDS: u16 = 0x0001;
const ARGS_ARE_XY_VALUES: u16 = 0x0002;
const WE_HAVE_A_SCALE: u16 = 0x0008;
const MORE_COMPONENTS: u16 = 0x0020;
const WE_HAVE_AN_X_AND_Y_SCALE: u16 = 0x0040;
const WE_HAVE_A_TWO_BY_TWO: u16 = 0x0080;
const SCALED_COMPONENT_OFFSET: u16 = 0x0800;
const UNSCALED_COMPONENT_OFFSET: u16 = 0x1000;

static FONT: OnceLock<Font<'static>> = OnceLock::new();

fn font() -> &'static Font<'static> {
    FONT.get_or_init(|| Font::parse(FONT_BYTES).expect("la fuente incluida no se puede leer"))
}

/// Devuelve el glifo correspondiente a un código WinAnsi.
pub fn glyph_for_code(code: u8) -> GlyphId {
    GlyphId(font().code_to_glyph[code as usize])
}

/// Tabla completa de glifos por código WinAnsi, ya inicializada.
pub fn code_to_glyph_table() -> &'static [u32; 256] {
    &font().code_to_glyph
}

/// Avance del glifo en milésimas de em.
pub fn advance(glyph: GlyphId) -> f64 {
    let index = glyph.0 as usize;
    font().advances.get(index).copied().unwrap_or(0.0)
}

/// Contorno del glifo en unidades de em.
pub fn outline(glyph: GlyphId) -> Result<PathData, Error> {
    font().outline_glyph(glyph.0)
}

/// Tabla WinAnsiEncoding del anexo D de ISO 32000, pasada a Unicode.
fn winansi_to_unicode(code: u8) -> u16 {
    match code {
        0x20..=0x7e => code as u16,
        0x80 => 0x20ac,
        0x82 => 0x201a,
        0x83 => 0x0192,
        0x84 => 0x201e,
        0x85 => 0x2026,
        0x86 => 0x2020,
        0x87 => 0x2021,
        0x88 => 0x02c6,
        0x89 => 0x2030,
        0x8a => 0x0160,
        0x8b => 0x2039,
        0x8c => 0x0152,
        0x8e => 0x017d,
        0x91 => 0x2018,
        0x92 => 0x2019,
        0x93 => 0x201c,
        0x94 => 0x201d,
        0x95 => 0x2022,
        0x96 => 0x2013,
        0x97 => 0x2014,
        0x98 => 0x02dc,
        0x99 => 0x2122,
        0x9a => 0x0161,
        0x9b => 0x203a,
        0x9c => 0x0153,
        0x9e => 0x017e,
        0x9f => 0x0178,
        0xa0 => 0x0020,
        0xa1..=0xac => code as u16,
        0xad => 0x002d,
        0xae..=0xff => code as u16,
        _ => BULLET,
    }
}

fn invalid(what: &str) -> Error {
    Error::Invalid(what.into())
}

fn need<T>(value: Option<T>, what: &str) -> Result<T, Error> {
    value.ok_or_else(|| invalid(what))
}

fn read_u8(data: &[u8], pos: usize) -> Option<u8> {
    data.get(pos).copied()
}

fn read_i8(data: &[u8], pos: usize) -> Option<i8> {
    read_u8(data, pos).map(|v| v as i8)
}

fn read_u16(data: &[u8], pos: usize) -> Option<u16> {
    let end = pos.checked_add(2)?;
    let bytes = data.get(pos..end)?;
    Some(u16::from_be_bytes([bytes[0], bytes[1]]))
}

fn read_i16(data: &[u8], pos: usize) -> Option<i16> {
    read_u16(data, pos).map(|v| v as i16)
}

fn read_u32(data: &[u8], pos: usize) -> Option<u32> {
    let end = pos.checked_add(4)?;
    let bytes = data.get(pos..end)?;
    Some(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn read_f2dot14(data: &[u8], pos: usize) -> Option<f64> {
    read_i16(data, pos).map(|v| f64::from(v) / 16384.0)
}

struct Table {
    offset: usize,
    length: usize,
}

struct CmapSegment {
    start: u16,
    end: u16,
    delta: i16,
    range_pos: usize,
    range_offset: u16,
}

struct GlyphPoint {
    x: f64,
    y: f64,
    on: bool,
}

struct Contour {
    points: Vec<GlyphPoint>,
}

struct Font<'a> {
    data: &'a [u8],
    units_per_em: f64,
    loca_offset: usize,
    loca_long: bool,
    glyf_offset: usize,
    num_glyphs: usize,
    advances: Vec<f64>,
    code_to_glyph: [u32; 256],
}

impl<'a> Font<'a> {
    fn parse(data: &'a [u8]) -> Result<Self, Error> {
        let version = need(read_u32(data, 0), "fuente truncada")?;
        if version != 0x0001_0000 && version != 0x7472_7565 {
            return Err(invalid("la fuente no es TrueType"));
        }
        let num_tables = need(read_u16(data, 4), "fuente truncada")? as usize;
        let dir_end = 12usize
            .checked_add(
                num_tables
                    .checked_mul(16)
                    .ok_or_else(|| invalid("tabla de la fuente"))?,
            )
            .ok_or_else(|| invalid("tabla de la fuente"))?;
        if dir_end > data.len() {
            return Err(invalid("directorio de tablas truncado"));
        }

        let mut head = None;
        let mut maxp = None;
        let mut loca = None;
        let mut glyf = None;
        let mut hhea = None;
        let mut hmtx = None;
        let mut cmap = None;
        for i in 0..num_tables {
            let rec = 12 + 16 * i;
            let tag = need(data.get(rec..rec + 4), "directorio de tablas truncado")?;
            let offset = need(read_u32(data, rec + 8), "tabla de la fuente")? as usize;
            let length = need(read_u32(data, rec + 12), "tabla de la fuente")? as usize;
            let end = offset
                .checked_add(length)
                .ok_or_else(|| invalid("tabla fuera del archivo"))?;
            if end > data.len() {
                return Err(invalid("tabla fuera del archivo"));
            }
            let table = Table { offset, length };
            match tag {
                b"head" => head = Some(table),
                b"maxp" => maxp = Some(table),
                b"loca" => loca = Some(table),
                b"glyf" => glyf = Some(table),
                b"hhea" => hhea = Some(table),
                b"hmtx" => hmtx = Some(table),
                b"cmap" => cmap = Some(table),
                _ => {}
            }
        }
        let head = need(head, "falta la tabla head")?;
        let maxp = need(maxp, "falta la tabla maxp")?;
        let loca = need(loca, "falta la tabla loca")?;
        let glyf = need(glyf, "falta la tabla glyf")?;
        let hhea = need(hhea, "falta la tabla hhea")?;
        let hmtx = need(hmtx, "falta la tabla hmtx")?;
        let cmap = need(cmap, "falta la tabla cmap")?;

        if head.length < 54 || maxp.length < 6 || hhea.length < 36 {
            return Err(invalid("tabla de cabecera truncada"));
        }
        let units_per_em = need(read_u16(data, head.offset + 18), "head truncada")?;
        if units_per_em == 0 {
            return Err(invalid("unitsPerEm es cero"));
        }
        let loca_long = match need(read_i16(data, head.offset + 50), "head truncada")? {
            0 => false,
            1 => true,
            _ => return Err(invalid("formato de loca desconocido")),
        };
        let num_glyphs = need(read_u16(data, maxp.offset + 4), "maxp truncada")? as usize;
        if num_glyphs == 0 {
            return Err(invalid("la fuente no tiene glifos"));
        }
        let num_hmetrics = need(read_u16(data, hhea.offset + 34), "hhea truncada")? as usize;
        if num_hmetrics == 0 || num_hmetrics > num_glyphs {
            return Err(invalid("número de métricas horizontales no válido"));
        }

        let entry_size = if loca_long { 4 } else { 2 };
        let loca_count = num_glyphs
            .checked_add(1)
            .ok_or_else(|| invalid("tabla loca"))?;
        let loca_needed = loca_count
            .checked_mul(entry_size)
            .ok_or_else(|| invalid("tabla loca"))?;
        if loca.length < loca_needed {
            return Err(invalid("tabla loca truncada"));
        }
        let mut previous = 0usize;
        for i in 0..loca_count {
            let pos = loca.offset + i * entry_size;
            let value = if loca_long {
                need(read_u32(data, pos), "loca truncada")? as usize
            } else {
                need(read_u16(data, pos), "loca truncada")? as usize * 2
            };
            if i > 0 && value < previous {
                return Err(invalid("loca no es creciente"));
            }
            if value > glyf.length {
                return Err(invalid("loca sale de glyf"));
            }
            previous = value;
        }

        let hmetrics_needed = num_hmetrics
            .checked_mul(4)
            .ok_or_else(|| invalid("tabla hmtx"))?;
        if hmtx.length < hmetrics_needed {
            return Err(invalid("tabla hmtx truncada"));
        }
        let last_metric = hmtx.offset + (num_hmetrics - 1) * 4;
        let last_width = need(read_u16(data, last_metric), "hmtx truncada")?;
        let mut advances = Vec::with_capacity(num_glyphs);
        let upem = f64::from(units_per_em);
        for gid in 0..num_glyphs {
            let width = if gid < num_hmetrics {
                need(read_u16(data, hmtx.offset + gid * 4), "hmtx truncada")?
            } else {
                last_width
            };
            advances.push((f64::from(width) * 1000.0 / upem).round());
        }

        let segments = parse_cmap(data, &cmap)?;
        let mut code_to_glyph = [0u32; 256];
        for (code, slot) in code_to_glyph.iter_mut().enumerate() {
            let unicode = winansi_to_unicode(code as u8);
            let gid = cmap_lookup(data, &segments, unicode) as usize;
            *slot = if gid < num_glyphs { gid as u32 } else { 0 };
        }

        Ok(Self {
            data,
            units_per_em: upem,
            loca_offset: loca.offset,
            loca_long,
            glyf_offset: glyf.offset,
            num_glyphs,
            advances,
            code_to_glyph,
        })
    }

    fn glyph_slice(&self, gid: usize) -> Result<&'a [u8], Error> {
        if gid >= self.num_glyphs {
            return Err(invalid("glifo fuera de rango"));
        }
        let (start, end) = if self.loca_long {
            let pos = self
                .loca_offset
                .checked_add(gid.checked_mul(4).ok_or_else(|| invalid("loca"))?)
                .ok_or_else(|| invalid("loca"))?;
            let start = need(read_u32(self.data, pos), "loca truncada")? as usize;
            let end = need(read_u32(self.data, pos + 4), "loca truncada")? as usize;
            (start, end)
        } else {
            let pos = self
                .loca_offset
                .checked_add(gid.checked_mul(2).ok_or_else(|| invalid("loca"))?)
                .ok_or_else(|| invalid("loca"))?;
            let start = need(read_u16(self.data, pos), "loca truncada")? as usize * 2;
            let end = need(read_u16(self.data, pos + 2), "loca truncada")? as usize * 2;
            (start, end)
        };
        if end < start {
            return Err(invalid("rango de glifo no válido"));
        }
        let start = self
            .glyf_offset
            .checked_add(start)
            .ok_or_else(|| invalid("glifo fuera de glyf"))?;
        let end = self
            .glyf_offset
            .checked_add(end)
            .ok_or_else(|| invalid("glifo fuera de glyf"))?;
        self.data
            .get(start..end)
            .ok_or_else(|| invalid("glifo fuera de glyf"))
    }

    fn outline_glyph(&self, gid: u32) -> Result<PathData, Error> {
        let glyphs = |g| self.glyph_slice(g);
        let scale = 1.0 / self.units_per_em;
        outline_from_glyf(&glyphs, gid as usize, scale, MAX_POINTS)
    }
}

/// Acceso a los datos `glyf` de un glifo, sea la fuente incluida o embebida.
type Glyphs<'f, 'a> = &'f dyn Fn(usize) -> Result<&'a [u8], Error>;

/// Contorno de un glifo `glyf`, escalado. El presupuesto acota los puntos y los
/// componentes, también en glifos compuestos que se repiten sin fin.
pub(crate) fn outline_from_glyf<'a>(
    glyphs: Glyphs<'_, 'a>,
    gid: usize,
    scale: f64,
    mut budget: usize,
) -> Result<PathData, Error> {
    let contours = glyph_contours(glyphs, gid, 0, &mut budget)?;
    let mut builder = PathBuilder::new();
    for contour in &contours {
        emit_contour(&mut builder, &contour.points, scale);
    }
    Ok(builder.finish())
}

fn glyph_contours<'a>(
    glyphs: Glyphs<'_, 'a>,
    gid: usize,
    depth: usize,
    budget: &mut usize,
) -> Result<Vec<Contour>, Error> {
    if depth > MAX_DEPTH {
        return Err(invalid("glifo compuesto demasiado profundo"));
    }
    let data = glyphs(gid)?;
    if data.is_empty() {
        return Ok(Vec::new());
    }
    let num_contours = need(read_i16(data, 0), "glifo truncado")?;
    if num_contours >= 0 {
        parse_simple_glyph(data, num_contours as usize, budget)
    } else if num_contours == -1 {
        parse_compound_glyph(glyphs, data, depth, budget)
    } else {
        Err(invalid("número de contornos no válido"))
    }
}

/// Matriz 2×2 de un componente y posición que le sigue.
fn component_scale(data: &[u8], mut pos: usize, flags: u16) -> Result<([f64; 4], usize), Error> {
    let mut m = [1.0, 0.0, 0.0, 1.0];
    let mut read = || {
        let value = need(read_f2dot14(data, pos), "escala del glifo truncada");
        pos += 2;
        value
    };
    if flags & WE_HAVE_A_SCALE != 0 {
        let s = read()?;
        m = [s, 0.0, 0.0, s];
    } else if flags & WE_HAVE_AN_X_AND_Y_SCALE != 0 {
        m[0] = read()?;
        m[3] = read()?;
    } else if flags & WE_HAVE_A_TWO_BY_TWO != 0 {
        m = [read()?, read()?, read()?, read()?];
    }
    Ok((m, pos))
}

/// Desplazamiento que hace coincidir un punto ya colocado con otro del
/// componente.
fn match_points(
    placed: &[Contour],
    child: &[Contour],
    m: [f64; 4],
    (parent, own): (f64, f64),
) -> Result<(f64, f64), Error> {
    let [xx, xy, yx, yy] = m;
    let at = |contours: &[Contour], index: f64| {
        let points = contours.iter().flat_map(|c| &c.points);
        let found = points.map(|p| (p.x, p.y)).nth(index as u16 as usize);
        need(found, "punto de unión inexistente")
    };
    let (px, py) = at(placed, parent)?;
    let (x, y) = at(child, own)?;
    Ok((px - (xx * x + yx * y), py - (xy * x + yy * y)))
}

fn parse_compound_glyph<'a>(
    glyphs: Glyphs<'_, 'a>,
    data: &[u8],
    depth: usize,
    budget: &mut usize,
) -> Result<Vec<Contour>, Error> {
    let mut pos = 10usize;
    let mut contours = Vec::new();
    let mut components = 0usize;
    loop {
        components += 1;
        if components > MAX_COMPONENTS || *budget == 0 {
            return Err(invalid("demasiados componentes"));
        }
        *budget -= 1;
        let flags = need(read_u16(data, pos), "glifo compuesto truncado")?;
        let component_gid = need(read_u16(data, pos + 2), "glifo compuesto truncado")? as usize;
        pos += 4;
        let (arg1, arg2) = if flags & ARG_1_AND_2_ARE_WORDS != 0 {
            let a = need(read_i16(data, pos), "glifo compuesto truncado")?;
            let b = need(read_i16(data, pos + 2), "glifo compuesto truncado")?;
            pos += 4;
            (f64::from(a), f64::from(b))
        } else {
            let a = need(read_i8(data, pos), "glifo compuesto truncado")?;
            let b = need(read_i8(data, pos + 1), "glifo compuesto truncado")?;
            pos += 2;
            (f64::from(a), f64::from(b))
        };
        let (m, next) = component_scale(data, pos, flags)?;
        let [xx, xy, yx, yy] = m;
        pos = next;
        let child = glyph_contours(glyphs, component_gid, depth + 1, budget)?;

        let (mut dx, mut dy) = (arg1, arg2);
        if flags & ARGS_ARE_XY_VALUES == 0 {
            // Aquí los argumentos son índices de punto, sin signo.
            let range = if flags & ARG_1_AND_2_ARE_WORDS != 0 {
                65536.0
            } else {
                256.0
            };
            let indices = (arg1.rem_euclid(range), arg2.rem_euclid(range));
            (dx, dy) = match_points(&contours, &child, m, indices)?;
        } else if flags & SCALED_COMPONENT_OFFSET != 0 && flags & UNSCALED_COMPONENT_OFFSET == 0 {
            (dx, dy) = (xx * dx + yx * dy, xy * dx + yy * dy);
        }
        for contour in child {
            let mut points = Vec::with_capacity(contour.points.len());
            for p in contour.points {
                points.push(GlyphPoint {
                    x: xx * p.x + yx * p.y + dx,
                    y: xy * p.x + yy * p.y + dy,
                    on: p.on,
                });
            }
            contours.push(Contour { points });
        }
        if flags & MORE_COMPONENTS == 0 {
            break;
        }
    }
    Ok(contours)
}

fn parse_cmap(data: &[u8], cmap: &Table) -> Result<Vec<CmapSegment>, Error> {
    let table_end = cmap
        .offset
        .checked_add(cmap.length)
        .ok_or_else(|| invalid("tabla cmap"))?;
    if table_end > data.len() || cmap.length < 4 {
        return Err(invalid("tabla cmap truncada"));
    }
    let num_subtables = need(read_u16(data, cmap.offset + 2), "cmap truncada")? as usize;
    let records_end = 4usize
        .checked_add(
            num_subtables
                .checked_mul(8)
                .ok_or_else(|| invalid("cmap"))?,
        )
        .ok_or_else(|| invalid("cmap"))?;
    if cmap.offset + records_end > table_end {
        return Err(invalid("cmap truncada"));
    }
    let mut chosen: Option<(u8, usize)> = None;
    for i in 0..num_subtables {
        let rec = cmap.offset + 4 + 8 * i;
        let platform = need(read_u16(data, rec), "cmap truncada")?;
        let encoding = need(read_u16(data, rec + 2), "cmap truncada")?;
        let sub_offset = need(read_u32(data, rec + 4), "cmap truncada")? as usize;
        let sub_abs = cmap
            .offset
            .checked_add(sub_offset)
            .ok_or_else(|| invalid("cmap fuera de la tabla"))?;
        if sub_abs + 2 > table_end {
            continue;
        }
        if read_u16(data, sub_abs) != Some(4) {
            continue;
        }
        let priority = if platform == 3 && (encoding == 1 || encoding == 0) {
            0
        } else if platform == 0 {
            1
        } else {
            2
        };
        if chosen.is_none_or(|(best, _)| priority < best) {
            chosen = Some((priority, sub_abs));
        }
    }
    let sub_abs = need(chosen.map(|(_, pos)| pos), "cmap sin formato 4")?;
    let sub_length = need(read_u16(data, sub_abs + 2), "cmap truncada")? as usize;
    if sub_length < 16 {
        return Err(invalid("subtabla cmap truncada"));
    }
    let sub_end = sub_abs
        .checked_add(sub_length)
        .ok_or_else(|| invalid("subtabla cmap"))?;
    if sub_end > table_end || sub_end > data.len() {
        return Err(invalid("subtabla cmap fuera de la tabla"));
    }
    let seg_count_x2 = need(read_u16(data, sub_abs + 6), "cmap truncada")? as usize;
    if seg_count_x2 == 0 || !seg_count_x2.is_multiple_of(2) {
        return Err(invalid("segmentos cmap no válidos"));
    }
    let seg_count = seg_count_x2 / 2;
    let needed = 16usize
        .checked_add(seg_count.checked_mul(8).ok_or_else(|| invalid("cmap"))?)
        .ok_or_else(|| invalid("cmap"))?;
    if needed > sub_length {
        return Err(invalid("subtabla cmap truncada"));
    }
    let ends = sub_abs + 14;
    let starts = sub_abs + 16 + 2 * seg_count;
    let deltas = sub_abs + 16 + 4 * seg_count;
    let offsets = sub_abs + 16 + 6 * seg_count;
    let mut segments = Vec::with_capacity(seg_count);
    for i in 0..seg_count {
        let end = need(read_u16(data, ends + 2 * i), "cmap truncada")?;
        let start = need(read_u16(data, starts + 2 * i), "cmap truncada")?;
        let delta = need(read_i16(data, deltas + 2 * i), "cmap truncada")?;
        let range_offset = need(read_u16(data, offsets + 2 * i), "cmap truncada")?;
        if start > end {
            return Err(invalid("segmento cmap invertido"));
        }
        segments.push(CmapSegment {
            start,
            end,
            delta,
            range_pos: offsets + 2 * i,
            range_offset,
        });
    }
    Ok(segments)
}

fn cmap_lookup(data: &[u8], segments: &[CmapSegment], code: u16) -> u32 {
    for segment in segments {
        if code < segment.start || code > segment.end {
            continue;
        }
        if segment.range_offset == 0 {
            return u32::from(code.wrapping_add(segment.delta as u16));
        }
        let index = usize::from(code - segment.start) * 2;
        let pos = segment
            .range_pos
            .checked_add(usize::from(segment.range_offset))
            .and_then(|p| p.checked_add(index));
        let Some(glyph) = pos.and_then(|p| read_u16(data, p)) else {
            return 0;
        };
        if glyph == 0 {
            return 0;
        }
        return u32::from(glyph.wrapping_add(segment.delta as u16));
    }
    0
}

fn parse_simple_glyph(
    data: &[u8],
    num_contours: usize,
    budget: &mut usize,
) -> Result<Vec<Contour>, Error> {
    if num_contours == 0 {
        return Ok(Vec::new());
    }
    let mut pos = 10usize;
    let mut end_points = Vec::with_capacity(num_contours);
    for _ in 0..num_contours {
        end_points.push(need(read_u16(data, pos), "glifo truncado")?);
        pos += 2;
    }
    let mut previous_end: Option<usize> = None;
    for &end in &end_points {
        let end = usize::from(end);
        if let Some(prev) = previous_end
            && end <= prev
        {
            return Err(invalid("contornos del glifo invertidos"));
        }
        previous_end = Some(end);
    }
    let num_points = usize::from(
        *end_points
            .last()
            .ok_or_else(|| invalid("glifo sin puntos"))?,
    ) + 1;
    if num_points > MAX_POINTS || num_points > *budget {
        return Err(invalid("demasiados puntos en el glifo"));
    }
    *budget -= num_points;

    let instruction_len = usize::from(need(read_u16(data, pos), "glifo truncado")?);
    pos = pos
        .checked_add(2)
        .and_then(|p| p.checked_add(instruction_len))
        .ok_or_else(|| invalid("glifo truncado"))?;
    if pos > data.len() {
        return Err(invalid("glifo truncado"));
    }

    let mut flags = Vec::with_capacity(num_points);
    while flags.len() < num_points {
        let flag = need(read_u8(data, pos), "glifo truncado")?;
        pos += 1;
        let repeat = if flag & 0x08 != 0 {
            let count = need(read_u8(data, pos), "glifo truncado")?;
            pos += 1;
            usize::from(count) + 1
        } else {
            1
        };
        if flags.len() + repeat > num_points {
            return Err(invalid("repetición de banderas fuera de rango"));
        }
        flags.resize(flags.len() + repeat, flag);
    }

    let mut xs = Vec::with_capacity(num_points);
    let mut current_x = 0i32;
    for &flag in &flags {
        let delta = if flag & 0x02 != 0 {
            let value = i32::from(need(read_u8(data, pos), "glifo truncado")?);
            pos += 1;
            if flag & 0x10 != 0 { value } else { -value }
        } else if flag & 0x10 != 0 {
            0
        } else {
            let value = i32::from(need(read_i16(data, pos), "glifo truncado")?);
            pos += 2;
            value
        };
        current_x += delta;
        xs.push(current_x);
    }

    let mut ys = Vec::with_capacity(num_points);
    let mut current_y = 0i32;
    for &flag in &flags {
        let delta = if flag & 0x04 != 0 {
            let value = i32::from(need(read_u8(data, pos), "glifo truncado")?);
            pos += 1;
            if flag & 0x20 != 0 { value } else { -value }
        } else if flag & 0x20 != 0 {
            0
        } else {
            let value = i32::from(need(read_i16(data, pos), "glifo truncado")?);
            pos += 2;
            value
        };
        current_y += delta;
        ys.push(current_y);
    }

    let mut contours = Vec::with_capacity(num_contours);
    let mut start = 0usize;
    for &end in &end_points {
        let end = usize::from(end);
        let mut points = Vec::with_capacity(end - start + 1);
        for i in start..=end {
            points.push(GlyphPoint {
                x: f64::from(xs[i]),
                y: f64::from(ys[i]),
                on: flags[i] & 0x01 != 0,
            });
        }
        contours.push(Contour { points });
        start = end + 1;
    }
    Ok(contours)
}

fn emit_contour(builder: &mut PathBuilder, points: &[GlyphPoint], scale: f64) {
    let n = points.len();
    if n == 0 {
        return;
    }
    let scaled = |i: usize| Point::new(points[i].x * scale, points[i].y * scale);
    if let Some(k) = points.iter().position(|p| p.on) {
        let start = scaled(k);
        builder.move_to(start);
        let mut current = start;
        let mut control: Option<Point> = None;
        for step in 1..n {
            let index = (k + step) % n;
            let point = scaled(index);
            if points[index].on {
                match control.take() {
                    Some(ctrl) => {
                        quad_to_cubic(builder, current, ctrl, point);
                    }
                    None => {
                        builder.line_to(point);
                    }
                }
                current = point;
            } else if let Some(prev_ctrl) = control {
                let mid = Point::new((prev_ctrl.x + point.x) * 0.5, (prev_ctrl.y + point.y) * 0.5);
                quad_to_cubic(builder, current, prev_ctrl, mid);
                current = mid;
                control = Some(point);
            } else {
                control = Some(point);
            }
        }
        if let Some(ctrl) = control {
            quad_to_cubic(builder, current, ctrl, start);
        }
        builder.close();
    } else {
        let first = scaled(0);
        let last = scaled(n - 1);
        let start = Point::new((last.x + first.x) * 0.5, (last.y + first.y) * 0.5);
        builder.move_to(start);
        let mut current = start;
        for index in 0..n {
            let control = scaled(index);
            let next = scaled((index + 1) % n);
            let mid = Point::new((control.x + next.x) * 0.5, (control.y + next.y) * 0.5);
            quad_to_cubic(builder, current, control, mid);
            current = mid;
        }
        builder.close();
    }
}

/// Convierte una cuadrática en cúbica exacta.
fn quad_to_cubic(builder: &mut PathBuilder, from: Point, control: Point, to: Point) {
    let c1 = Point::new(
        from.x + 2.0 / 3.0 * (control.x - from.x),
        from.y + 2.0 / 3.0 * (control.y - from.y),
    );
    let c2 = Point::new(
        to.x + 2.0 / 3.0 * (control.x - to.x),
        to.y + 2.0 / 3.0 * (control.y - to.y),
    );
    builder.cubic_to(c1, c2, to);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::Segment;

    fn next_random(state: &mut u64) -> u64 {
        let mut x = *state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        *state = x;
        x
    }

    #[test]
    fn all_winansi_codes_have_glyph_and_width() {
        for code in 32u8..=255 {
            let glyph = glyph_for_code(code);
            assert_ne!(glyph, GlyphId(0), "código {code:#x} sin glifo");
            assert!(advance(glyph) > 0.0, "código {code:#x} sin ancho");
        }
    }

    #[test]
    fn winansi_space_and_hyphen() {
        assert_eq!(glyph_for_code(0xa0), glyph_for_code(0x20));
        assert_eq!(glyph_for_code(0xad), glyph_for_code(0x2d));
        assert_eq!(advance(glyph_for_code(0xa0)), 278.0);
        assert_eq!(advance(glyph_for_code(0xad)), 333.0);
    }

    #[test]
    fn unassigned_codes_give_bullet() {
        let bullet = glyph_for_code(0x95);
        for code in [0x7f, 0x81, 0x8d, 0x8f, 0x90, 0x9d] {
            assert_eq!(glyph_for_code(code), bullet, "código {code:#x}");
        }
    }

    #[test]
    fn helvetica_widths_for_ascii() {
        let ascii = concat!(
            " !\"#$%&'()*+,-./0123456789:;<=>?@",
            "ABCDEFGHIJKLMNOPQRSTUVWXYZ[\\]^_`",
            "abcdefghijklmnopqrstuvwxyz{|}~"
        );
        let widths = [
            278, 278, 355, 556, 556, 889, 667, 191, 333, 333, 389, 584, 278, 333, 278, 278, 556,
            556, 556, 556, 556, 556, 556, 556, 556, 556, 278, 278, 584, 584, 584, 556, 1015, 667,
            667, 722, 722, 667, 611, 778, 722, 278, 500, 667, 556, 833, 722, 778, 667, 778, 722,
            667, 611, 722, 667, 944, 667, 667, 611, 278, 278, 278, 469, 556, 333, 556, 556, 500,
            556, 556, 278, 556, 556, 222, 222, 500, 222, 833, 556, 556, 556, 556, 333, 500, 278,
            556, 500, 722, 500, 500, 500, 334, 260, 334, 584,
        ];
        assert_eq!(ascii.len(), widths.len());
        for (ch, &expected) in ascii.bytes().zip(&widths) {
            let width = advance(glyph_for_code(ch));
            assert_eq!(width, f64::from(expected), "ancho de {:?}", ch as char);
        }
    }

    fn count_contours(path: &PathData) -> (usize, bool) {
        let mut contours = 0usize;
        let mut open = false;
        let mut closed = true;
        for segment in path.segments() {
            match segment {
                Segment::Move(_) => {
                    if open {
                        closed = false;
                    }
                    open = true;
                    contours += 1;
                }
                Segment::Close => {
                    if !open {
                        closed = false;
                    }
                    open = false;
                }
                _ => {
                    if !open {
                        closed = false;
                    }
                }
            }
        }
        if open {
            closed = false;
        }
        (contours, closed)
    }

    #[test]
    fn contours_of_i_o_and_accented_e() {
        let i = outline(glyph_for_code(b'I')).unwrap();
        let (n, closed) = count_contours(&i);
        assert_eq!(n, 1);
        assert!(closed);
        let box_i = i.bbox().unwrap();
        assert!((0.05..0.15).contains(&box_i.x0()));
        assert!((0.15..0.25).contains(&box_i.x1()));
        assert!((-0.02..0.02).contains(&box_i.y0()));
        assert!((0.65..0.72).contains(&box_i.y1()));

        let o = outline(glyph_for_code(b'o')).unwrap();
        let (n, closed) = count_contours(&o);
        assert_eq!(n, 2);
        assert!(closed);
        let box_o = o.bbox().unwrap();
        assert!((0.02..0.08).contains(&box_o.x0()));
        assert!((0.48..0.56).contains(&box_o.x1()));
        assert!((-0.03..0.0).contains(&box_o.y0()));
        assert!((0.52..0.56).contains(&box_o.y1()));

        let e = outline(glyph_for_code(0xe9)).unwrap();
        let (n, closed) = count_contours(&e);
        assert_eq!(n, 3);
        assert!(closed);
        let box_e = e.bbox().unwrap();
        assert!((0.02..0.08).contains(&box_e.x0()));
        assert!((0.48..0.56).contains(&box_e.x1()));
        assert!((-0.03..0.0).contains(&box_e.y0()));
        assert!((0.72..0.77).contains(&box_e.y1()));
    }

    #[test]
    fn all_winansi_contours_close() {
        for code in 32u8..=255 {
            let path = outline(glyph_for_code(code)).unwrap();
            if path.is_empty() {
                continue;
            }
            let (_, closed) = count_contours(&path);
            assert!(closed, "código {code:#x} con contorno abierto");
        }
    }

    #[test]
    fn truncated_or_altered_ttf_does_not_panic() {
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        for case in 0..4000u64 {
            let mut data = FONT_BYTES.to_vec();
            match case % 4 {
                0 => {
                    let cut = (next_random(&mut state) as usize) % (data.len() + 1);
                    data.truncate(cut);
                }
                1 => {
                    let flips = 1 + (next_random(&mut state) % 4) as usize;
                    for _ in 0..flips {
                        let pos = (next_random(&mut state) as usize) % data.len().max(1);
                        if let Some(byte) = data.get_mut(pos) {
                            *byte ^= (next_random(&mut state) & 0xff) as u8;
                        }
                    }
                }
                2 => {
                    let pos = (next_random(&mut state) as usize) % data.len().max(1);
                    let value = (next_random(&mut state) & 0xffff) as u16;
                    if pos + 1 < data.len() {
                        data[pos] = (value >> 8) as u8;
                        data[pos + 1] = value as u8;
                    }
                }
                _ => {
                    let pos = (next_random(&mut state) as usize) % 1024;
                    let flips = 1 + (next_random(&mut state) % 8) as usize;
                    for _ in 0..flips {
                        let p = (pos + next_random(&mut state) as usize) % data.len().max(1);
                        if let Some(byte) = data.get_mut(p) {
                            *byte = (next_random(&mut state) & 0xff) as u8;
                        }
                    }
                }
            }
            if let Ok(font) = Font::parse(&data) {
                for gid in 0..font.num_glyphs.min(64) {
                    let mut budget = 1024;
                    let glyphs = |g| font.glyph_slice(g);
                    glyph_contours(&glyphs, gid, 0, &mut budget).ok();
                }
                for &gid in &font.code_to_glyph {
                    if gid != 0 {
                        let _ = font.outline_glyph(gid);
                    }
                }
            }
        }
    }
}
