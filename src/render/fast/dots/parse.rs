//! Lector de un trozo de contenido formado por trazos sueltos. Los operandos
//! y la frase `x y m x y l S` se leen de una pasada; lo que no sea un
//! operador de los de esta ruta se rechaza y la página va por el camino
//! general (ISO 32000, 8.4 y 8.5).

use super::{quick, shapes};
use crate::content::state::DeviceSpace;

/// Cifras que caben exactas en un `f64`; con más, el número no se lee aquí.
const MAX_DIGITS: usize = 15;
/// Rachas y operadores por trozo: cada uno ocupa mucho más que su texto.
pub(super) const MAX_ITEMS: usize = 1 << 14;
/// Largo máximo de un nombre (ISO 32000, anexo C).
const MAX_NAME: usize = 127;
const POW10: [f64; 16] = [
    1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15,
];

/// Operador que no es un trazo suelto, en el orden en que aparece.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Op {
    Save,
    Restore,
    Concat([f64; 6]),
    Width(f64),
    Cap(u8),
    StrokeSpace(DeviceSpace),
    /// Componentes del color de trazo y cuántos son.
    StrokeColor([f32; 4], u8),
    StrokeDevice(DeviceSpace, [f32; 4]),
    FillSpace(DeviceSpace),
    FillColor([f32; 4], u8),
    FillDevice(DeviceSpace, [f32; 4]),
    /// Relleno del trazado; `true` con la regla par-impar.
    Fill(bool),
    Move(f64, f64),
    Line(f64, f64),
    Close,
    Rect(f64, f64, f64, f64),
    Clip,
    EndPath,
    Stroke,
}

/// Clase de figura suelta.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(super) enum Kind {
    /// Trazo de un segmento, `[x0, y0, x1, y1]`.
    #[default]
    Segment,
    /// Rectángulo relleno por dos esquinas opuestas.
    Box,
    /// Polígono relleno.
    Polygon,
}

/// Parte de un trozo: una racha de figuras sueltas o un operador.
#[derive(Debug, Clone, Copy)]
pub(super) enum Item {
    /// Figuras de una clase del índice `.1` al `.2`, sin incluirlo.
    Run(Kind, usize, usize),
    Op(Op),
}

#[derive(Default)]
pub(super) struct Parsed {
    pub(super) segments: Vec<[f64; 4]>,
    pub(super) boxes: Vec<[f64; 4]>,
    /// Vértices de todos los polígonos, seguidos.
    pub(super) vertices: Vec<[f64; 2]>,
    /// Por polígono, dónde acaban sus vértices y si usa la regla par-impar.
    pub(super) polygons: Vec<(usize, bool)>,
    pub(super) items: Vec<Item>,
}

impl Parsed {
    fn count(&self, kind: Kind) -> usize {
        match kind {
            Kind::Segment => self.segments.len(),
            Kind::Box => self.boxes.len(),
            Kind::Polygon => self.polygons.len(),
        }
    }

    /// Figuras sueltas leídas.
    pub(super) fn figures(&self) -> usize {
        self.segments.len() + self.boxes.len() + self.polygons.len()
    }
}

/// La racha de figuras abierta: su clase y dónde empezó.
#[derive(Default)]
pub(super) struct Runs {
    kind: Kind,
    start: usize,
}

impl Runs {
    /// Apunta la racha leída desde el último operador o cambio de clase.
    fn close(&mut self, out: &mut Parsed) {
        let end = out.count(self.kind);
        if end > self.start {
            out.items.push(Item::Run(self.kind, self.start, end));
            self.start = end;
        }
    }

    /// Antes de guardar una figura de la clase `kind`.
    #[inline(always)]
    pub(super) fn switch(&mut self, out: &mut Parsed, kind: Kind) {
        if self.kind != kind {
            self.close(out);
            self.kind = kind;
            self.start = out.count(kind);
        }
    }
}

/// El contenido usa algo que esta ruta no sabe leer.
#[derive(Debug)]
pub(super) struct Unsupported;

#[inline(always)]
pub(super) fn is_white(b: u8) -> bool {
    matches!(b, b' ' | b'\n' | b'\r' | b'\t' | b'\x0c' | 0)
}

#[inline(always)]
pub(super) fn is_delimiter(b: u8) -> bool {
    is_white(b)
        || matches!(
            b,
            b'/' | b'[' | b']' | b'(' | b')' | b'<' | b'>' | b'%' | b'{' | b'}'
        )
}

#[inline(always)]
pub(super) fn skip_white(data: &[u8], mut pos: usize) -> usize {
    while pos < data.len() && is_white(data[pos]) {
        pos += 1;
    }
    pos
}

/// Número que empieza en `pos`: su valor y dónde acaba.
#[inline(always)]
pub(super) fn number(data: &[u8], pos: usize) -> Option<(f64, usize)> {
    let mut i = pos;
    let negative = match data.get(i) {
        Some(b'-') => true,
        Some(b'+') => false,
        Some(_) => false,
        None => return None,
    };
    if matches!(data[i], b'+' | b'-') {
        i += 1;
    }
    let mut mantissa = 0u64;
    let mut digits = 0usize;
    let mut fraction = 0usize;
    let mut dot = false;
    while let Some(&c) = data.get(i) {
        let d = c.wrapping_sub(b'0');
        if d <= 9 {
            mantissa = mantissa.wrapping_mul(10).wrapping_add(u64::from(d));
            digits += 1;
            fraction += usize::from(dot);
        } else if c == b'.' && !dot {
            dot = true;
        } else {
            break;
        }
        i += 1;
    }
    if digits == 0 || digits > MAX_DIGITS || data.get(i).is_some_and(|&c| !is_delimiter(c)) {
        return None;
    }
    let value = mantissa as f64 / POW10[fraction];
    Some((if negative { -value } else { value }, i))
}

/// Número precedido de blancos obligatorios.
#[inline(always)]
fn spaced_number(data: &[u8], pos: usize) -> Option<(f64, usize)> {
    let start = skip_white(data, pos);
    if start == pos {
        return None;
    }
    number(data, start)
}

/// El operador de una letra `op`, entre blancos; devuelve dónde acaba.
#[inline(always)]
fn spaced_word(data: &[u8], pos: usize, op: u8) -> Option<usize> {
    let start = skip_white(data, pos);
    let end = start + 1;
    (start > pos && data.get(start) == Some(&op) && data.get(end).is_none_or(|&c| is_delimiter(c)))
        .then_some(end)
}

/// Un trazo suelto `x y m x y l S` desde `pos`, sin blancos delante.
#[inline(always)]
pub(super) fn segment(data: &[u8], pos: usize) -> Option<([f64; 4], usize)> {
    let (x0, i) = number(data, pos)?;
    let (y0, i) = spaced_number(data, i)?;
    let i = spaced_word(data, i, b'm')?;
    let (x1, i) = spaced_number(data, i)?;
    let (y1, i) = spaced_number(data, i)?;
    let i = spaced_word(data, i, b'l')?;
    let i = spaced_word(data, i, b'S')?;
    Some(([x0, y0, x1, y1], i))
}

/// Operandos pendientes de su operador.
#[derive(Default)]
struct Operands<'a> {
    numbers: [f64; 6],
    count: usize,
    name: Option<&'a [u8]>,
    /// 0 sin lista, 1 abierta, 2 cerrada. Solo se admite la lista vacía.
    array: u8,
}

impl Operands<'_> {
    fn is_empty(&self) -> bool {
        self.count == 0 && self.name.is_none() && self.array == 0
    }

    fn push(&mut self, value: f64) -> Result<(), Unsupported> {
        let slot = self.numbers.get_mut(self.count).ok_or(Unsupported)?;
        *slot = value;
        self.count += 1;
        Ok(())
    }

    /// Los `n` números, si hay exactamente esos y nada más.
    fn exact<const N: usize>(&self) -> Result<[f64; N], Unsupported> {
        if self.count != N || self.name.is_some() || self.array != 0 {
            return Err(Unsupported);
        }
        let mut out = [0.0; N];
        out.copy_from_slice(&self.numbers[..N]);
        Ok(out)
    }

    fn components(&self) -> Result<([f32; 4], u8), Unsupported> {
        if self.count == 0 || self.count > 4 || self.name.is_some() || self.array != 0 {
            return Err(Unsupported);
        }
        let mut out = [0.0f32; 4];
        for (slot, &v) in out.iter_mut().zip(&self.numbers[..self.count]) {
            *slot = (v as f32).clamp(0.0, 1.0);
        }
        Ok((out, self.count as u8))
    }

    fn device_space(&self) -> Result<DeviceSpace, Unsupported> {
        match self.name {
            Some(b"DeviceGray") => Ok(DeviceSpace::Gray),
            Some(b"DeviceRGB") => Ok(DeviceSpace::Rgb),
            Some(b"DeviceCMYK") => Ok(DeviceSpace::Cmyk),
            _ => Err(Unsupported),
        }
    }

    fn device_color(&self, space: DeviceSpace) -> Result<[f32; 4], Unsupported> {
        let (comps, count) = self.components()?;
        if usize::from(count) != space.components() {
            return Err(Unsupported);
        }
        Ok(comps)
    }
}

/// Traduce un operador; `None` si no cambia nada de lo que se dibuja aquí.
fn operator(word: &[u8], args: &Operands<'_>) -> Result<Option<Op>, Unsupported> {
    Ok(Some(match word {
        b"q" => Op::Save,
        b"Q" => Op::Restore,
        b"cm" => Op::Concat(args.exact()?),
        b"w" => Op::Width(args.exact::<1>()?[0].abs()),
        b"J" => match args.exact::<1>()?[0] {
            v @ (0.0 | 1.0 | 2.0) => Op::Cap(v as u8),
            _ => return Err(Unsupported),
        },
        b"RG" => Op::StrokeDevice(DeviceSpace::Rgb, args.device_color(DeviceSpace::Rgb)?),
        b"G" => Op::StrokeDevice(DeviceSpace::Gray, args.device_color(DeviceSpace::Gray)?),
        b"K" => Op::StrokeDevice(DeviceSpace::Cmyk, args.device_color(DeviceSpace::Cmyk)?),
        b"rg" => Op::FillDevice(DeviceSpace::Rgb, args.device_color(DeviceSpace::Rgb)?),
        b"g" => Op::FillDevice(DeviceSpace::Gray, args.device_color(DeviceSpace::Gray)?),
        b"k" => Op::FillDevice(DeviceSpace::Cmyk, args.device_color(DeviceSpace::Cmyk)?),
        b"cs" => Op::FillSpace(args.device_space()?),
        b"sc" | b"scn" => {
            let (comps, count) = args.components()?;
            Op::FillColor(comps, count)
        }
        b"f" | b"F" => Op::Fill(false),
        b"f*" => Op::Fill(true),
        b"CS" => Op::StrokeSpace(args.device_space()?),
        b"SC" | b"SCN" => {
            let (comps, count) = args.components()?;
            Op::StrokeColor(comps, count)
        }
        b"m" => {
            let [x, y] = args.exact()?;
            Op::Move(x, y)
        }
        b"l" => {
            let [x, y] = args.exact()?;
            Op::Line(x, y)
        }
        b"h" => Op::Close,
        b"re" => {
            let [x, y, w, h] = args.exact()?;
            Op::Rect(x, y, w, h)
        }
        b"W" | b"W*" => Op::Clip,
        b"n" => Op::EndPath,
        b"S" => Op::Stroke,
        // La unión, el inglete y el contenido marcado no cambian un trazo
        // de un solo segmento ni un relleno.
        b"j" | b"M" | b"i" => {
            args.exact::<1>()?;
            return Ok(None);
        }
        b"d" => {
            if args.array != 2 || args.count != 1 {
                return Err(Unsupported);
            }
            return Ok(None);
        }
        b"ri" | b"BMC" | b"BDC" | b"EMC" => return Ok(None),
        _ => return Err(Unsupported),
    }))
}

/// Las figuras sueltas que empiecen en `pos`: una, o la racha entera de las
/// que vienen como las escriben los productores. Devuelve dónde sigue.
#[inline(always)]
fn figures(
    data: &[u8],
    mut pos: usize,
    out: &mut Parsed,
    runs: &mut Runs,
    max_items: usize,
) -> Option<usize> {
    if let Some((seg, end)) = quick::segment(data, pos) {
        runs.switch(out, Kind::Segment);
        out.segments.push(seg);
        pos = skip_white(data, end);
        while let Some((seg, end)) = quick::segment(data, pos) {
            out.segments.push(seg);
            pos = skip_white(data, end);
        }
        return Some(pos);
    }
    if let Some(mut pos) = shapes::quick_fill(data, pos, out, runs) {
        // Alternar cajas y polígonos abre rachas: también cuentan.
        while out.items.len() < max_items
            && let Some(end) = shapes::quick_fill(data, pos, out, runs)
        {
            pos = end;
        }
        return Some(pos);
    }
    if let Some((seg, end)) = segment(data, pos) {
        runs.switch(out, Kind::Segment);
        out.segments.push(seg);
        return Some(skip_white(data, end));
    }
    shapes::any_fill(data, pos, out, runs)
}

/// Lee un texto que empieza y acaba en frontera de operador.
pub(super) fn parse(data: &[u8]) -> Result<Parsed, Unsupported> {
    let (parsed, used) = parse_up_to(data, usize::MAX)?;
    (used == data.len()).then_some(parsed).ok_or(Unsupported)
}

/// Lee el principio de `data` hasta juntar `max_items` elementos o acabarlo.
/// Devuelve también hasta dónde llegan los operadores completos: lo que
/// sigue se lee en otra llamada, sin haber perdido nada.
pub(super) fn parse_up_to(data: &[u8], max_items: usize) -> Result<(Parsed, usize), Unsupported> {
    let mut out = Parsed {
        segments: Vec::with_capacity(data.len() / 24),
        ..Parsed::default()
    };
    let mut args = Operands::default();
    let mut runs = Runs::default();
    let mut pos = skip_white(data, 0);
    // Principio de la frase con operandos aún sin operador. La vía corta de
    // las figuras no lo toca: es el bucle caliente.
    let mut phrase = pos;
    while pos < data.len() {
        if args.is_empty()
            && let Some(end) = figures(data, pos, &mut out, &mut runs, max_items)
        {
            pos = end;
            // Las rachas de figuras también cuentan, haya o no operador.
            if out.items.len() >= max_items {
                break;
            }
            continue;
        }
        let start = pos;
        if args.is_empty() {
            phrase = pos;
        }
        match data[pos] {
            b'0'..=b'9' | b'+' | b'-' | b'.' => {
                let (value, end) = number(data, pos).ok_or(Unsupported)?;
                args.push(value)?;
                pos = end;
            }
            b'/' => {
                pos += 1;
                while pos < data.len() && !is_delimiter(data[pos]) {
                    pos += 1;
                }
                let name = &data[start + 1..pos];
                if name.len() > MAX_NAME || args.name.replace(name).is_some() {
                    return Err(Unsupported);
                }
            }
            b'[' if args.array == 0 && args.count == 0 => {
                args.array = 1;
                pos += 1;
            }
            b']' if args.array == 1 && args.count == 0 => {
                args.array = 2;
                pos += 1;
            }
            b => {
                if is_delimiter(b) {
                    return Err(Unsupported);
                }
                while pos < data.len() && !is_delimiter(data[pos]) {
                    pos += 1;
                }
                if let Some(op) = operator(&data[start..pos], &args)? {
                    runs.close(&mut out);
                    out.items.push(Item::Op(op));
                    if out.items.len() >= max_items {
                        args = Operands::default();
                        pos = skip_white(data, pos);
                        break;
                    }
                }
                args = Operands::default();
            }
        }
        pos = skip_white(data, pos);
    }
    runs.close(&mut out);
    Ok((out, if args.is_empty() { pos } else { phrase }))
}

/// Posiciones justo después del primer y del último operador que pinta (`S`,
/// `f`, `F` o `f*`) rodeado de blancos: ahí se puede cortar, porque no queda
/// operando ni trazado abierto.
pub(super) fn split_points(data: &[u8]) -> Option<(usize, usize)> {
    let cut = |i: usize| {
        let len = match data[i] {
            b'S' | b'F' => 1,
            b'f' if data.get(i + 1) == Some(&b'*') => 2,
            b'f' => 1,
            _ => return None,
        };
        (i > 0 && is_white(data[i - 1]) && data.get(i + len).is_some_and(|&c| is_white(c)))
            .then_some(i + len)
    };
    let first = (0..data.len()).find_map(cut)?;
    let last = (0..data.len()).rev().find_map(cut)?;
    Some((first, last))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segments_read_every_spelling_of_a_number() {
        let text = b"1 2 m 1 2 l S\n+1. -2.50 m\n.5 7.0 l\nS 3 4 m 5 6 l S";
        let parsed = parse(text).unwrap();
        assert_eq!(
            parsed.segments,
            vec![
                [1.0, 2.0, 1.0, 2.0],
                [1.0, -2.5, 0.5, 7.0],
                [3.0, 4.0, 5.0, 6.0]
            ]
        );
        assert!(matches!(parsed.items[..], [Item::Run(Kind::Segment, 0, 3)]));
    }

    #[test]
    fn reading_by_parts_loses_nothing() {
        let text = "q Q 1 2 m 1 2 l S 3 w ".repeat(50);
        let whole = parse(text.as_bytes()).unwrap();
        for max in [1, 2, 7, 1000] {
            let (mut at, mut segments, mut items) = (0, 0, 0);
            while at < text.len() {
                let (part, used) = parse_up_to(&text.as_bytes()[at..], max).unwrap();
                // Los trazos sueltos cierran cada parte con un elemento más.
                assert!(part.items.len() <= max + 1 && used > 0, "{max}");
                (at, segments) = (at + used, segments + part.segments.len());
                items += part.items.len();
            }
            assert_eq!(segments, whole.segments.len(), "{max}");
            assert!(items >= whole.items.len(), "{max}");
        }
        let long = format!("/{} CS", "a".repeat(MAX_NAME + 1));
        assert!(parse(long.as_bytes()).is_err());
    }

    #[test]
    fn anything_else_is_rejected() {
        for text in [
            &b"(a) Tj"[..],
            b"% c\n1 2 m 1 2 l S",
            b"[3 1] 0 d",
            b"/GS0 gs",
            b"1 2 m 1 2 l",
            b"1e3 2 m 1 2 l S 4",
        ] {
            let result = parse(text);
            assert!(result.is_err() || text == b"1 2 m 1 2 l", "{text:?}");
        }
    }

    #[test]
    fn split_points_skip_names_and_colour_operators() {
        let text = b"2 l S 1 CS /S x S 3";
        assert_eq!(split_points(text), Some((5, 17)));
        assert_eq!(split_points(b"1 CS /S "), None);
    }
}
