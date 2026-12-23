//! Documento PDF: tabla de referencias cruzadas, flujos de objetos y caché.

mod recover;

use crate::content::image_mask::MaskCache;
use crate::crypt::Decryption;
use crate::error::Error;
use crate::filters::{self, Cap};
use crate::pool::{parallel_chunks, parallel_map};
use crate::source::Source;
use crate::syntax::{Dict, Lexer, Obj, ObjRef, Stream, Token};
use crate::sys::Advice;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

const MAX_OBJSTM_CACHE: usize = 256 * 1024 * 1024;
const MAX_RESOLVE_DEPTH: usize = 256;
/// Mantiene viva la tabla densa solo si no supera este tamaño de entradas.
const MAX_DENSE_XREF: u64 = 16_000_000;
/// Entradas por trozo al repartir la lectura de una xref en flujo.
const XREF_CHUNK: usize = 1 << 16;

/// Entrada de la tabla xref empaquetada en 8 bytes: un millón de páginas son
/// cuatro millones de entradas.
///
/// Los dos bits bajos son la etiqueta: 0 ausente, 1 en uso, 2 comprimido, 3
/// libre. En uso siguen la generación (16 bits) y la posición (46); comprimido,
/// el object stream (32) y el índice (30). Lo que no cabe se satura: una
/// posición así cae fuera del archivo y un índice así, fuera del object stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct XrefEntry(u64);

const MAX_PACKED_OFFSET: u64 = (1 << 46) - 1;
const MAX_PACKED_INDEX: u64 = (1 << 30) - 1;

impl XrefEntry {
    const ABSENT: Self = Self(0);
    const FREE: Self = Self(3);

    fn in_use(offset: u64, generation: u16) -> Self {
        Self((offset.min(MAX_PACKED_OFFSET) << 18) | (u64::from(generation) << 2) | 1)
    }

    fn compressed(stream: u32, index: u32) -> Self {
        let index = u64::from(index).min(MAX_PACKED_INDEX);
        Self((index << 34) | (u64::from(stream) << 2) | 2)
    }

    fn tag(self) -> u8 {
        (self.0 & 3) as u8
    }

    fn offset(self) -> u64 {
        self.0 >> 18
    }

    fn generation(self) -> u16 {
        (self.0 >> 2) as u16
    }

    fn stream(self) -> u32 {
        (self.0 >> 2) as u32
    }

    fn index(self) -> u32 {
        (self.0 >> 34) as u32
    }
}

/// Tramo contiguo de entradas xref que empieza en el número `first`.
struct XrefRun {
    first: u32,
    entries: Vec<XrefEntry>,
}

const COMPACT_STREAM_BITS: u32 = 15;
const COMPACT_STREAM_LIMIT: usize = 1 << COMPACT_STREAM_BITS;
const COMPACT_INDEX_LIMIT: u32 = 1 << 15;
const COMPACT_OFFSET_LIMIT: u64 = 1 << 30;
const COMPACT_OVERFLOW_LIMIT: usize = (1 << 30) - 1;
const COMPACT_EMPTY_SLOT: u16 = u16::MAX;

/// Tabla xref densa desde 0 empaquetada en 4 bytes por entrada.
///
/// Etiqueta en los dos bits bajos: 0 ausente, 1 en uso (generación 0 y
/// desplazamiento < 1 GiB), 2 comprimido (índice de `streams` en 15 bits e
/// índice en el object stream en 15 bits), 3 libre si el valor es 3 o índice
/// en `overflow` (más 1) en otro caso.
struct CompactXref {
    entries: Vec<u32>,
    streams: Vec<u32>,
    overflow: Vec<XrefEntry>,
    count: usize,
    max_num: u32,
}

impl CompactXref {
    fn get(&self, num: u32) -> XrefEntry {
        let Some(&raw) = self.entries.get(num as usize) else {
            return XrefEntry::ABSENT;
        };
        match raw & 3 {
            0 => XrefEntry::ABSENT,
            1 => XrefEntry::in_use(u64::from(raw >> 2), 0),
            2 => {
                let slot = ((raw >> 2) & ((1 << COMPACT_STREAM_BITS) - 1)) as usize;
                let index = raw >> (2 + COMPACT_STREAM_BITS);
                XrefEntry::compressed(self.streams[slot], index)
            }
            _ if raw == 3 => XrefEntry::FREE,
            _ => self.overflow[(raw >> 2) as usize - 1],
        }
    }

    fn compressed_streams(&self) -> Vec<u32> {
        let mut out = self.streams.clone();
        for entry in &self.overflow {
            if entry.tag() == 2 {
                out.push(entry.stream());
            }
        }
        out.sort_unstable();
        out.dedup();
        out
    }
}

/// Constructor en flujo de `CompactXref` con tabla abierta pequeña para
/// asignar ranuras a los object streams sin pagar SipHash.
struct CompactBuilder {
    streams: Vec<u32>,
    stream_table: Vec<(u32, u16)>,
    overflow: Vec<XrefEntry>,
    count: usize,
}

impl CompactBuilder {
    fn new() -> Self {
        Self {
            streams: Vec::new(),
            stream_table: vec![(0, COMPACT_EMPTY_SLOT); 4096],
            overflow: Vec::new(),
            count: 0,
        }
    }

    fn stream_slot(&mut self, stream: u32) -> Option<u16> {
        let mask = self.stream_table.len() - 1;
        let mut pos = (stream.wrapping_mul(0x9E37_79B1) as usize) & mask;
        loop {
            let (key, slot) = self.stream_table[pos];
            if slot == COMPACT_EMPTY_SLOT {
                break;
            }
            if key == stream {
                return Some(slot);
            }
            pos = (pos + 1) & mask;
        }
        if self.streams.len() >= COMPACT_STREAM_LIMIT {
            return None;
        }
        let slot = self.streams.len() as u16;
        self.streams.push(stream);
        self.stream_table[pos] = (stream, slot);
        if self.streams.len() * 2 >= self.stream_table.len()
            && self.stream_table.len() < COMPACT_STREAM_LIMIT * 2
        {
            self.grow_table();
        }
        Some(slot)
    }

    fn grow_table(&mut self) {
        let new_len = self.stream_table.len() * 2;
        let mask = new_len - 1;
        let mut next = vec![(0, COMPACT_EMPTY_SLOT); new_len];
        for &(key, slot) in &self.stream_table {
            if slot == COMPACT_EMPTY_SLOT {
                continue;
            }
            let mut pos = (key.wrapping_mul(0x9E37_79B1) as usize) & mask;
            while next[pos].1 != COMPACT_EMPTY_SLOT {
                pos = (pos + 1) & mask;
            }
            next[pos] = (key, slot);
        }
        self.stream_table = next;
    }

    fn push_overflow(&mut self, entry: XrefEntry) -> Result<u32, Error> {
        if self.overflow.len() >= COMPACT_OVERFLOW_LIMIT {
            return Err(Error::Invalid("demasiadas entradas xref".into()));
        }
        self.overflow.push(entry);
        Ok(((self.overflow.len() as u32) << 2) | 3)
    }

    fn parse_entries(
        &mut self,
        bytes: &[u8],
        widths: [usize; 3],
        out: &mut [u32],
    ) -> Result<usize, Error> {
        let entry_size = widths[0] + widths[1] + widths[2];
        for (entry, slot) in bytes.chunks_exact(entry_size).zip(out.iter_mut()) {
            let mut pos = 0usize;
            let ty = read_xref_field(entry, &mut pos, widths[0], 1);
            let f2 = read_xref_field(entry, &mut pos, widths[1], 0);
            let f3 = read_xref_field(entry, &mut pos, widths[2], 0);
            *slot = match ty {
                0 => {
                    self.count += 1;
                    3
                }
                1 => {
                    let generation = u16::try_from(f3)
                        .map_err(|_| Error::Invalid("generación xref fuera de rango".into()))?;
                    self.count += 1;
                    if generation == 0 && f2 < COMPACT_OFFSET_LIMIT {
                        ((f2 as u32) << 2) | 1
                    } else {
                        self.push_overflow(XrefEntry::in_use(f2, generation))?
                    }
                }
                2 => {
                    let stream = u32::try_from(f2)
                        .map_err(|_| Error::Invalid("object stream fuera de rango".into()))?;
                    let index = u32::try_from(f3).map_err(|_| {
                        Error::Invalid("índice de object stream fuera de rango".into())
                    })?;
                    self.count += 1;
                    if index < COMPACT_INDEX_LIMIT
                        && let Some(sid) = self.stream_slot(stream)
                    {
                        (index << (2 + COMPACT_STREAM_BITS)) | (u32::from(sid) << 2) | 2
                    } else {
                        self.push_overflow(XrefEntry::compressed(stream, index))?
                    }
                }
                _ => 0,
            };
        }
        Ok((bytes.len() / entry_size).min(out.len()))
    }

    fn finish(self, entries: Vec<u32>) -> CompactXref {
        let max_num = entries
            .iter()
            .rposition(|&e| e != 0)
            .map_or(0, |i| i as u32);
        CompactXref {
            entries,
            streams: self.streams,
            overflow: self.overflow,
            count: self.count,
            max_num,
        }
    }
}

enum XrefStorage {
    Compact(CompactXref),
    Dense(Vec<XrefEntry>),
    Sparse(Vec<(u32, XrefEntry)>),
}

/// Object streams citados por una tabla densa. Con millones de entradas la
/// lectura (8 bytes por entrada) se reparte entre hilos sobre un mapa de bits
/// compartido; cada palabra se escribe solo la primera vez que aparece su
/// flujo, así que los hilos casi no compiten.
fn dense_compressed_streams(entries: &[XrefEntry], max_num: u32) -> Vec<u32> {
    let words = (max_num as usize / 64 + 1).max(1);
    let bits: Vec<AtomicU64> = (0..words).map(|_| AtomicU64::new(0)).collect();
    let extra = Mutex::new(Vec::new());
    parallel_chunks(entries.len(), XREF_CHUNK, |_, range| {
        let mut local_extra = Vec::new();
        for entry in &entries[range] {
            if entry.tag() != 2 {
                continue;
            }
            let stream = entry.stream();
            if stream > max_num {
                local_extra.push(stream);
                continue;
            }
            let word = &bits[stream as usize / 64];
            let bit = 1u64 << (stream % 64);
            if word.load(Ordering::Relaxed) & bit == 0 {
                word.fetch_or(bit, Ordering::Relaxed);
            }
        }
        if !local_extra.is_empty() {
            extra.lock().unwrap().append(&mut local_extra);
        }
    });
    let mut out = Vec::new();
    for (word_index, word) in bits.into_iter().enumerate() {
        let mut word = word.into_inner();
        while word != 0 {
            let bit = word.trailing_zeros() as usize;
            out.push((word_index * 64 + bit) as u32);
            word &= word - 1;
        }
    }
    out.extend(extra.into_inner().unwrap());
    out.sort_unstable();
    out.dedup();
    out
}

/// Tabla xref compacta: densa por número de objeto o dispersa ordenada.
struct XrefTable {
    storage: XrefStorage,
    count: usize,
    max_num: u32,
}

impl XrefTable {
    fn get(&self, num: u32) -> XrefEntry {
        match &self.storage {
            XrefStorage::Compact(compact) => compact.get(num),
            XrefStorage::Dense(entries) => entries
                .get(num as usize)
                .copied()
                .unwrap_or(XrefEntry::ABSENT),
            XrefStorage::Sparse(entries) => entries
                .binary_search_by_key(&num, |(n, _)| *n)
                .map(|i| entries[i].1)
                .unwrap_or(XrefEntry::ABSENT),
        }
    }

    fn len(&self) -> usize {
        self.count
    }

    fn max_object_number(&self) -> u32 {
        self.max_num
    }

    /// Números de object stream distintos citados por entradas comprimidas.
    fn compressed_streams(&self) -> Vec<u32> {
        match &self.storage {
            XrefStorage::Compact(compact) => compact.compressed_streams(),
            XrefStorage::Dense(entries) => dense_compressed_streams(entries, self.max_num),
            XrefStorage::Sparse(entries) => {
                let mut out: Vec<u32> = entries
                    .iter()
                    .filter(|(_, entry)| entry.tag() == 2)
                    .map(|(_, entry)| entry.stream())
                    .collect();
                out.sort_unstable();
                out.dedup();
                out
            }
        }
    }
}

/// Atajo para una xref de una sola sección con tramos contiguos desde 0: evita
/// el pase previo para hallar el máximo y la puesta a cero de la tabla densa.
/// Con un solo tramo, además, la tabla es ese vector, sin copiarlo.
fn build_single_dense(section: &mut Section) -> Option<XrefTable> {
    let first = section.runs.first()?;
    if first.first != 0 || first.entries.is_empty() {
        return None;
    }
    let mut total_len = 0usize;
    for run in &section.runs {
        if run.first as usize != total_len || run.entries.is_empty() {
            return None;
        }
        total_len = total_len.checked_add(run.entries.len())?;
    }
    if total_len == 0 || total_len > u32::MAX as usize + 1 {
        return None;
    }
    let last = section.runs.last()?.entries.last()?;
    if last.tag() == 0 {
        return None;
    }
    let max_num = (total_len - 1) as u32;
    let dense_limit = total_len as u64;
    if dense_limit > MAX_DENSE_XREF || dense_limit > 64 * 1024 * 1024 {
        return None;
    }
    let mut count = 0usize;
    for run in &section.runs {
        for entry in &run.entries {
            if entry.tag() != 0 {
                count += 1;
            }
        }
    }
    let mut runs = std::mem::take(&mut section.runs).into_iter();
    let mut table = runs.next()?.entries;
    table.reserve_exact(total_len - table.len());
    for run in runs {
        table.extend_from_slice(&run.entries);
    }
    Some(XrefTable {
        storage: XrefStorage::Dense(table),
        count,
        max_num,
    })
}

/// Tabla de una sección xref ya leída en formato compacto, si lo tiene.
fn build_compact(section: &mut Section) -> Option<XrefTable> {
    let compact = section.compact.take()?;
    Some(XrefTable {
        count: compact.count,
        max_num: compact.max_num,
        storage: XrefStorage::Compact(compact),
    })
}

fn build_xref(mut sections: Vec<Section>) -> XrefTable {
    if sections.len() == 1
        && let Some(table) =
            build_compact(&mut sections[0]).or_else(|| build_single_dense(&mut sections[0]))
    {
        return table;
    }
    let mut max_num = 0u32;
    let mut slots = 0u64;
    for section in &sections {
        for run in &section.runs {
            slots = slots.saturating_add(run.entries.len() as u64);
            for (i, entry) in run.entries.iter().enumerate() {
                if entry.tag() == 0 {
                    continue;
                }
                let num = run.first as u64 + i as u64;
                if num > u64::from(u32::MAX) {
                    continue;
                }
                let num = num as u32;
                if num > max_num {
                    max_num = num;
                }
            }
        }
    }
    let dense_limit = u64::from(max_num) + 1;
    let dense = dense_limit <= MAX_DENSE_XREF
        && dense_limit <= slots.max(1).saturating_mul(8)
        && dense_limit <= 64 * 1024 * 1024;
    if dense {
        let mut table = vec![XrefEntry::ABSENT; dense_limit as usize];
        let mut count = 0usize;
        for section in &sections {
            for run in &section.runs {
                for (i, &entry) in run.entries.iter().enumerate() {
                    if entry.tag() == 0 {
                        continue;
                    }
                    let num = run.first as usize + i;
                    if table[num].tag() == 0 {
                        table[num] = entry;
                        count += 1;
                    }
                }
            }
        }
        return XrefTable {
            storage: XrefStorage::Dense(table),
            count,
            max_num,
        };
    }
    let mut entries: Vec<(u32, XrefEntry)> = Vec::new();
    for section in &sections {
        for run in &section.runs {
            for (i, &entry) in run.entries.iter().enumerate() {
                if entry.tag() == 0 {
                    continue;
                }
                let num = run.first as u64 + i as u64;
                if num <= u64::from(u32::MAX) {
                    entries.push((num as u32, entry));
                }
            }
        }
    }
    entries.sort_by_key(|(num, _)| *num);
    let mut write = 0usize;
    let mut last: Option<u32> = None;
    for read in 0..entries.len() {
        let item = entries[read];
        if Some(item.0) != last {
            entries[write] = item;
            write += 1;
            last = Some(item.0);
        }
    }
    entries.truncate(write);
    let count = entries.len();
    XrefTable {
        storage: XrefStorage::Sparse(entries),
        count,
        max_num,
    }
}

pub(crate) struct CachedObjStream {
    pub(crate) data: Arc<[u8]>,
    pub(crate) first: usize,
    /// Número de objeto y desplazamiento relativo a `first` de cada entrada.
    pub(crate) pairs: Vec<(u32, usize)>,
    size: usize,
}

struct CacheEntry {
    stream: Arc<CachedObjStream>,
    last_used: u64,
}

struct ObjStreamCache {
    map: HashMap<u32, CacheEntry>,
    total: usize,
    tick: u64,
}

/// Documento PDF abierto y listo para resolver objetos.
pub struct Document {
    source: Source,
    xref: XrefTable,
    trailer: Dict,
    objstm_cache: Mutex<ObjStreamCache>,
    incremental: bool,
    /// `None` si el fichero no está cifrado.
    crypt: Option<Box<Decryption>>,
    pub(crate) image_masks: MaskCache,
    /// Fuentes sustituidas vivas, para acotar su memoria.
    pub(crate) substitutes: Arc<std::sync::atomic::AtomicUsize>,
    /// Índice reconstruido: la generación de una referencia no se exige.
    lenient: bool,
    /// El mismo fichero con el índice reconstruido, cuando un objeto no
    /// cuadra con su xref.
    repair: OnceLock<Option<Box<Document>>>,
    /// Dónde hay un `endstream` o un `endobj`, para los flujos sin `/Length`
    /// que valga. Se busca todo de una vez: lo que se encuentra no depende
    /// del orden en que se pidan.
    stream_marks: OnceLock<Vec<usize>>,
    /// Flujos que solo se han podido descomprimir en parte.
    partial: Mutex<HashSet<u64>>,
    /// Páginas bajo cada nodo del árbol sin `/Count`.
    page_counts: Mutex<HashMap<ObjRef, u32>>,
}

struct Section {
    runs: Vec<XrefRun>,
    compact: Option<CompactXref>,
    trailer: Dict,
    prev: Option<u64>,
    xref_stm: Option<u64>,
}

fn syntax(offset: usize, what: &'static str) -> Error {
    Error::Syntax {
        offset: offset as u64,
        what,
    }
}

fn find_startxref(data: &[u8]) -> Result<u64, Error> {
    let tail_len = data.len().min(65536);
    let tail_start = data.len() - tail_len;
    let needle = b"startxref";
    let rel = data[tail_start..]
        .windows(needle.len())
        .rposition(|w| w == needle)
        .ok_or(Error::Missing("startxref"))?;
    let mut pos = tail_start + rel + needle.len();
    while pos < data.len() && matches!(data[pos], b' ' | b'\t' | b'\r' | b'\n' | 0x0c | 0x00) {
        pos += 1;
    }
    let digits_start = pos;
    let mut value: u64 = 0;
    while pos < data.len() && data[pos].is_ascii_digit() {
        value = value
            .checked_mul(10)
            .and_then(|v| v.checked_add(u64::from(data[pos] - b'0')))
            .ok_or_else(|| syntax(pos, "offset de startxref fuera de rango"))?;
        pos += 1;
    }
    if pos == digits_start {
        return Err(syntax(pos, "falta el offset de startxref"));
    }
    Ok(value)
}

fn parse_optional_offset(dict: &Dict, key: &[u8]) -> Result<Option<u64>, Error> {
    match dict.get(key) {
        None | Some(Obj::Null) => Ok(None),
        Some(Obj::Int(n)) if *n >= 0 => Ok(Some(*n as u64)),
        Some(_) => Err(Error::Invalid(format!(
            "/{} no es un entero no negativo",
            String::from_utf8_lossy(key)
        ))),
    }
}

fn parse_section(data: &[u8], offset: u64) -> Result<Section, Error> {
    let start =
        usize::try_from(offset).map_err(|_| syntax(0, "offset de xref demasiado grande"))?;
    if start >= data.len() {
        return Err(syntax(start, "offset de xref fuera del archivo"));
    }
    let mut lex = Lexer::new(data, start);
    match lex.next()? {
        Token::Keyword(word) if word.as_ref() == b"xref" => parse_classic(lex),
        Token::Int(num) => parse_xref_stream(data, lex, num),
        Token::Eof => Err(syntax(start, "falta la tabla xref")),
        _ => Err(syntax(start, "tabla xref no reconocida")),
    }
}

fn parse_classic(mut lex: Lexer<'_>) -> Result<Section, Error> {
    let mut runs: Vec<XrefRun> = Vec::new();
    let mut numbered_from_one = false;
    loop {
        match lex.next()? {
            Token::Keyword(word) if word.as_ref() == b"trailer" => {
                return read_trailer(lex, runs, numbered_from_one);
            }
            Token::Int(start) => {
                let start = u32::try_from(start)
                    .map_err(|_| syntax(lex.pos(), "número de objeto xref no válido"))?;
                let count = match lex.next()? {
                    Token::Int(n) if n >= 0 => n,
                    _ => return Err(syntax(lex.pos(), "cabecera de subsección xref no válida")),
                };
                let mut entries =
                    Vec::with_capacity(usize::try_from(count).unwrap_or(usize::MAX).min(1 << 16));
                let mut zero_first = false;
                let mut i: i64 = 0;
                while i < count {
                    let offset = match lex.next()? {
                        Token::Int(n) if n >= 0 => n as u64,
                        _ => return Err(syntax(lex.pos(), "offset xref no válido")),
                    };
                    let generation = match lex.next()? {
                        Token::Int(n) if n >= 0 => n,
                        _ => return Err(syntax(lex.pos(), "generación xref no válida")),
                    };
                    let flag = match lex.next()? {
                        Token::Keyword(word) => word,
                        _ => return Err(syntax(lex.pos(), "entrada xref no válida")),
                    };
                    let num64 = u64::from(start) + i as u64;
                    let _num = u32::try_from(num64)
                        .map_err(|_| syntax(lex.pos(), "número de objeto xref fuera de rango"))?;
                    match flag.as_ref() {
                        // La de una entrada libre no se usa: algunos
                        // escriben 65536.
                        b"n" => {
                            let generation = u16::try_from(generation)
                                .map_err(|_| syntax(lex.pos(), "generación xref no válida"))?;
                            entries.push(XrefEntry::in_use(offset, generation));
                        }
                        b"f" => {
                            zero_first |= i == 0 && generation == i64::from(u16::MAX);
                            entries.push(XrefEntry::FREE);
                        }
                        _ => return Err(syntax(lex.pos(), "tipo de entrada xref no válido")),
                    }
                    i += 1;
                }
                if !entries.is_empty() {
                    numbered_from_one |= start == 1 && runs.is_empty() && zero_first;
                    runs.push(XrefRun {
                        first: start,
                        entries,
                    });
                }
            }
            Token::Eof => return Err(syntax(lex.pos(), "tabla xref incompleta")),
            _ => return Err(syntax(lex.pos(), "subsección xref no válida")),
        }
    }
}

/// El trailer que cierra una tabla clásica. `numbered_from_one`: la entrada 0
/// encabeza un tramo que dice empezar en 1.
fn read_trailer(
    mut lex: Lexer<'_>,
    mut runs: Vec<XrefRun>,
    numbered_from_one: bool,
) -> Result<Section, Error> {
    let dict = match lex.parse_object()? {
        Obj::Dict(d) => (*d).clone(),
        _ => return Err(syntax(lex.pos(), "trailer no es diccionario")),
    };
    let prev = parse_optional_offset(&dict, b"Prev")?;
    // La entrada 0 es la única libre de generación 65535: si pasa eso, la tabla
    // está numerada con uno de más. Una actualización, con `/Prev`, puede
    // liberar el objeto 1 así.
    if numbered_from_one && prev.is_none() {
        runs[0].first = 0;
    }
    let xref_stm = parse_optional_offset(&dict, b"XRefStm")?;
    Ok(Section {
        runs,
        compact: None,
        trailer: dict,
        prev,
        xref_stm,
    })
}

/// Dónde empiezan los datos tras la palabra `stream`. Se toleran blancos antes
/// del fin de línea, y que falte.
fn stream_eol(data: &[u8], mut pos: usize) -> usize {
    let keyword_end = pos;
    while matches!(data.get(pos), Some(b' ' | b'\t')) {
        pos += 1;
    }
    match data.get(pos) {
        Some(b'\r') if data.get(pos + 1) == Some(&b'\n') => pos + 2,
        Some(b'\r' | b'\n') => pos + 1,
        _ => keyword_end,
    }
}

fn read_xref_field(bytes: &[u8], pos: &mut usize, width: usize, default: u64) -> u64 {
    if width == 0 {
        return default;
    }
    let mut value = 0u64;
    for &b in &bytes[*pos..*pos + width] {
        value = (value << 8) | u64::from(b);
    }
    *pos += width;
    value
}

fn parse_xref_entries(
    bytes: &[u8],
    widths: [usize; 3],
    out: &mut [XrefEntry],
) -> Result<usize, Error> {
    let entry_size = widths[0] + widths[1] + widths[2];
    for (entry, slot) in bytes.chunks_exact(entry_size).zip(out.iter_mut()) {
        let mut pos = 0usize;
        let ty = read_xref_field(entry, &mut pos, widths[0], 1);
        let f2 = read_xref_field(entry, &mut pos, widths[1], 0);
        let f3 = read_xref_field(entry, &mut pos, widths[2], 0);
        *slot = match ty {
            0 => XrefEntry::FREE,
            1 => {
                let generation = u16::try_from(f3)
                    .map_err(|_| Error::Invalid("generación xref fuera de rango".into()))?;
                XrefEntry::in_use(f2, generation)
            }
            2 => {
                let stream = u32::try_from(f2)
                    .map_err(|_| Error::Invalid("object stream fuera de rango".into()))?;
                let index = u32::try_from(f3)
                    .map_err(|_| Error::Invalid("índice de object stream fuera de rango".into()))?;
                XrefEntry::compressed(stream, index)
            }
            _ => XrefEntry::ABSENT,
        };
    }
    Ok((bytes.len() / entry_size).min(out.len()))
}

/// Lee un tramo entero repartido entre hilos, directamente en su vector.
fn parse_xref_run(bytes: &[u8], widths: [usize; 3]) -> Result<Vec<XrefEntry>, Error> {
    let entry_size = widths[0] + widths[1] + widths[2];
    let mut entries = vec![XrefEntry::ABSENT; bytes.len() / entry_size];
    let parts: Vec<Mutex<&mut [XrefEntry]>> =
        entries.chunks_mut(XREF_CHUNK).map(Mutex::new).collect();
    let chunk_bytes = XREF_CHUNK * entry_size;
    let results = parallel_map(parts.len(), |i| {
        let start = i * chunk_bytes;
        let end = (start + chunk_bytes).min(bytes.len());
        let mut out = parts[i].lock().unwrap_or_else(PoisonError::into_inner);
        parse_xref_entries(&bytes[start..end], widths, &mut out).map(|_| ())
    });
    results.into_iter().collect::<Result<(), _>>()?;
    drop(parts);
    Ok(entries)
}

/// Reparte los bytes descomprimidos entre los tramos de `/Index`.
fn xref_runs(
    decoded: &[u8],
    widths: [usize; 3],
    index_pairs: &[(u64, u64)],
) -> Result<Vec<XrefRun>, Error> {
    let entry_size = widths[0] + widths[1] + widths[2];
    let mut runs = Vec::new();
    let mut pos = 0usize;
    for &(first, count) in index_pairs {
        if count == 0 {
            continue;
        }
        let needed = count
            .checked_mul(entry_size as u64)
            .and_then(|bytes| usize::try_from(bytes).ok())
            .ok_or_else(|| syntax(decoded.len(), "entradas xref en flujo incompletas"))?;
        if pos
            .checked_add(needed)
            .is_none_or(|end| end > decoded.len())
        {
            return Err(syntax(decoded.len(), "entradas xref en flujo incompletas"));
        }
        let last = first
            .checked_add(count - 1)
            .ok_or_else(|| Error::Invalid("número de objeto xref desbordado".into()))?;
        u32::try_from(first)
            .map_err(|_| Error::Invalid("número de objeto xref fuera de rango".into()))?;
        u32::try_from(last)
            .map_err(|_| Error::Invalid("número de objeto xref fuera de rango".into()))?;
        let run_bytes = &decoded[pos..pos + needed];
        pos += needed;
        runs.push(XrefRun {
            first: first as u32,
            entries: parse_xref_run(run_bytes, widths)?,
        });
    }
    Ok(runs)
}

/// Flujo xref comprimido a partir del cual se infla por trozos, directamente
/// sobre la tabla: descomprimido entero son decenas de megas que el asignador
/// retiene aun después de soltarlos.
const STREAMED_XREF_BYTES: usize = 4 << 20;
/// Avance en la entrada comprimida entre dos sueltas de páginas.
const XREF_RELEASE_BYTES: usize = 2 << 20;
/// Tope de bytes inflados por delante al leer la xref en flujo.
const XREF_AHEAD_BYTES: usize = 12 << 20;

/// Infla la xref de un tramo de `count` entradas en formato compacto de
/// 4 bytes por entrada, sin guardar su salida. Devuelve `None` si el flujo no
/// tiene la forma simple que lo permite.
fn streamed_xref_run(
    dict: &Dict,
    raw: &[u8],
    widths: [usize; 3],
    count: usize,
) -> Option<Result<CompactXref, Error>> {
    let flate = matches!(dict.get(b"Filter"), Some(Obj::Name(n)) if n.as_ref() == b"FlateDecode");
    let plain = matches!(dict.get(b"DecodeParms"), None | Some(Obj::Null));
    if !flate || !plain || raw.len() < STREAMED_XREF_BYTES || count > MAX_DENSE_XREF as usize {
        return None;
    }
    let mut entries = vec![0u32; count];
    let mut builder = CompactBuilder::new();
    let read = crate::flate::inflate_ordered_with_ahead(raw, XREF_AHEAD_BYTES, |reader| {
        read_xref_entries(reader, raw, widths, &mut entries, &mut builder)
    });
    // Libera los búferes de inflado antes de construir el índice de páginas.
    crate::flate::clear_pools();
    Some(read.map(|()| builder.finish(entries)))
}

/// Rellena `entries` según llegan los bytes, y lee el flujo hasta el final para
/// que se compruebe entero.
fn read_xref_entries(
    reader: &mut crate::flate::OrderedReader<'_, '_>,
    raw: &[u8],
    widths: [usize; 3],
    entries: &mut [u32],
    builder: &mut CompactBuilder,
) -> Result<(), Error> {
    let size = widths[0] + widths[1] + widths[2];
    let mut done = 0usize;
    // Entrada a medias entre dos trozos.
    let mut carry: Vec<u8> = Vec::with_capacity(size);
    // La entrada ya consumida se suelta según avanza, a ojo por la fracción de
    // entradas leídas: soltar de más solo cuesta volver a traer la página.
    let mapped = Source::backing_of(raw);
    let mut released = 0usize;
    loop {
        if let Some((source, start)) = &mapped {
            let consumed =
                ((done as u64) * (raw.len() as u64) / (entries.len().max(1) as u64)) as usize;
            if consumed >= released + XREF_RELEASE_BYTES {
                let upto = consumed - XREF_RELEASE_BYTES / 2;
                source.release(*start..*start + upto);
                released = consumed;
            }
        }
        let mut bytes = reader.next_slice(XREF_CHUNK)?;
        if bytes.is_empty() {
            break;
        }
        if !carry.is_empty() {
            let missing = (size - carry.len()).min(bytes.len());
            carry.extend_from_slice(&bytes[..missing]);
            bytes = &bytes[missing..];
            if carry.len() < size {
                continue;
            }
            done += builder.parse_entries(&carry, widths, &mut entries[done..])?;
            carry.clear();
        }
        let whole = bytes.len() / size * size;
        done += builder.parse_entries(&bytes[..whole], widths, &mut entries[done..])?;
        carry.extend_from_slice(&bytes[whole..]);
    }
    if done < entries.len() {
        return Err(syntax(done * size, "entradas xref en flujo incompletas"));
    }
    Ok(())
}

fn parse_xref_stream(data: &[u8], mut lex: Lexer<'_>, first_num: i64) -> Result<Section, Error> {
    let _obj_num = u32::try_from(first_num)
        .map_err(|_| syntax(lex.pos(), "número de objeto xref no válido"))?;
    match lex.next()? {
        Token::Int(g) if (0..=i64::from(u16::MAX)).contains(&g) => {}
        _ => return Err(syntax(lex.pos(), "generación xref no válida")),
    }
    match lex.next()? {
        Token::Keyword(word) if word.as_ref() == b"obj" => {}
        _ => return Err(syntax(lex.pos(), "falta obj en xref en flujo")),
    }
    let dict_obj = lex.parse_object()?;
    let dict = match dict_obj {
        Obj::Dict(d) => (*d).clone(),
        _ => return Err(syntax(lex.pos(), "diccionario xref en flujo no válido")),
    };
    match dict.get(b"Type") {
        Some(Obj::Name(n)) if n.as_ref() == b"XRef" => {}
        _ => return Err(Error::Invalid("xref en flujo sin /Type /XRef".into())),
    }
    match lex.next()? {
        Token::Keyword(word) if word.as_ref() == b"stream" => {}
        _ => return Err(syntax(lex.pos(), "falta stream en xref en flujo")),
    }
    let data_start = stream_eol(data, lex.pos());
    let length = match dict.get(b"Length") {
        Some(Obj::Int(n)) if *n >= 0 => *n as u64,
        Some(Obj::Ref(_)) => {
            return Err(Error::Invalid("xref en flujo con /Length indirecto".into()));
        }
        _ => return Err(Error::Missing("Length")),
    };
    let length = usize::try_from(length).map_err(|_| Error::Invalid("Length".into()))?;
    let data_end = data_start
        .checked_add(length)
        .ok_or_else(|| syntax(data_start, "longitud xref en flujo desbordada"))?;
    if data_end > data.len() || !recover::ends_stream(data, data_end) {
        return Err(syntax(data_end, "falta endstream"));
    }

    let reject_ref = |o: &Obj| match o {
        Obj::Ref(_) => Err(Error::Invalid(
            "referencia en diccionario de xref en flujo".into(),
        )),
        _ => Ok(o.clone()),
    };
    let w_obj = dict
        .get(b"W")
        .ok_or(Error::Missing("/W en xref en flujo"))?;
    let widths = match reject_ref(w_obj)? {
        Obj::Array(a) if a.len() == 3 => {
            let mut w = [0usize; 3];
            for (i, item) in a.iter().enumerate() {
                let n = item
                    .as_i64()
                    .and_then(|n| usize::try_from(n).ok())
                    .filter(|n| *n <= 8)
                    .ok_or_else(|| Error::Invalid("/W no válido".into()))?;
                w[i] = n;
            }
            w
        }
        _ => return Err(Error::Invalid("/W no válido".into())),
    };
    let entry_size = widths[0] + widths[1] + widths[2];
    if entry_size == 0 {
        return Err(Error::Invalid("/W con ancho total cero".into()));
    }
    let size_obj = dict
        .get(b"Size")
        .ok_or(Error::Missing("/Size en xref en flujo"))?;
    let size = match reject_ref(size_obj)? {
        Obj::Int(n) if n >= 0 => n as u64,
        _ => return Err(Error::Invalid("/Size en xref en flujo no válido".into())),
    };
    let index_pairs: Vec<(u64, u64)> = match dict.get(b"Index") {
        None | Some(Obj::Null) => vec![(0, size)],
        Some(o) => {
            let obj = reject_ref(o)?;
            let arr = obj
                .as_array()
                .ok_or_else(|| Error::Invalid("/Index no es array".into()))?;
            if !arr.len().is_multiple_of(2) {
                return Err(Error::Invalid("/Index con longitud impar".into()));
            }
            let mut pairs = Vec::with_capacity(arr.len() / 2);
            for pair in arr.chunks(2) {
                let first = pair[0]
                    .as_i64()
                    .filter(|n| *n >= 0)
                    .ok_or_else(|| Error::Invalid("/Index no válido".into()))?
                    as u64;
                let count = pair[1]
                    .as_i64()
                    .filter(|n| *n >= 0)
                    .ok_or_else(|| Error::Invalid("/Index no válido".into()))?
                    as u64;
                pairs.push((first, count));
            }
            pairs
        }
    };

    let raw = &data[data_start..data_end];
    let prev = parse_optional_offset(&dict, b"Prev")?;
    let single_from_zero = prev.is_none()
        && matches!(
            index_pairs[..],
            [(0, count)] if usize::try_from(count).is_ok_and(|c| c as u64 <= u64::from(u32::MAX))
        );
    let streamed = single_from_zero
        .then(|| streamed_xref_run(&dict, raw, widths, index_pairs[0].1 as usize))
        .flatten();
    let (runs, compact) = match streamed {
        Some(result) => (Vec::new(), Some(result?)),
        None => {
            let decoded =
                decode_filters(&dict, raw, Cap::strict(filters::STREAM_LIMIT), reject_ref)?;
            (xref_runs(&decoded, widths, &index_pairs)?, None)
        }
    };
    // El flujo comprimido ya no hace falta: fuera antes de montar la tabla.
    if let Some((source, start)) = Source::backing_of(raw) {
        source.release(start..start + raw.len());
    }
    Ok(Section {
        runs,
        compact,
        trailer: dict,
        prev,
        xref_stm: None,
    })
}

/// Las entradas legibles de la cabecera de un flujo de objetos.
fn object_stream_pairs(data: &[u8], first: usize, count: u64) -> Vec<(u32, usize)> {
    let mut pairs = Vec::new();
    let mut lex = Lexer::new(&data[..first], 0);
    while (pairs.len() as u64) < count {
        let Ok(Token::Int(num)) = lex.next() else {
            break;
        };
        let Ok(Token::Int(offset)) = lex.next() else {
            break;
        };
        let (Ok(num), Ok(offset)) = (u32::try_from(num), usize::try_from(offset)) else {
            break;
        };
        if first.checked_add(offset).is_none_or(|end| end > data.len()) {
            break;
        }
        pairs.push((num, offset));
    }
    pairs
}

fn merge_missing(dst: &mut Dict, src: &Dict) {
    for (key, value) in src.iter() {
        if dst.get(key).is_none() {
            dst.insert(Arc::<[u8]>::from(key), value.clone());
        }
    }
}

/// Bytes de `/JBIG2Globals` como mucho.
const MAX_JBIG2_GLOBALS: usize = 1 << 26;

fn decode_filters<F>(dict: &Dict, raw: &[u8], cap: Cap, deref: F) -> Result<Vec<u8>, Error>
where
    F: FnMut(&Obj) -> Result<Obj, Error>,
{
    let chain = filters::parse(dict, deref)?;
    filters::decode(&chain, raw, cap)
}

impl Document {
    /// Bytes inmutables del archivo del documento.
    pub fn source(&self) -> &Source {
        &self.source
    }

    /// Abre un documento desde un archivo mapeado en memoria.
    pub fn open(path: &Path) -> Result<Self, Error> {
        let source = Source::open(path)?;
        // Si el archivo no está en la caché del sistema, que el disco empiece
        // ya a leerlo en tramos grandes, antes de que cada hilo lo pida
        // página a página.
        source.read_ahead();
        Self::from_parts(source)
    }

    /// Abre un documento desde bytes ya leídos.
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, Error> {
        Self::from_parts(Source::from(bytes))
    }

    /// Con la xref del fichero; si no vale, reconstruyéndola.
    fn from_parts(source: Source) -> Result<Self, Error> {
        match Self::from_xref(source.clone()) {
            Ok(doc) if doc.root_is_readable() => Ok(doc),
            Ok(doc) => Ok(recover::recover(&source, Some(&doc.xref)).unwrap_or(doc)),
            Err(error @ Error::Unsupported(_)) => Err(error),
            Err(error) => recover::recover(&source, None).map_err(|second| match second {
                Error::Unsupported(_) => second,
                _ => error,
            }),
        }
    }

    /// Si `stream`, ya descomprimido, estaba cortado.
    pub(crate) fn is_partial(&self, stream: &Stream) -> bool {
        self.partial.lock().unwrap().contains(&stream.range.start)
    }

    pub(crate) fn page_count_of(&self, node: ObjRef) -> Option<u32> {
        self.page_counts.lock().unwrap().get(&node).copied()
    }

    pub(crate) fn remember_page_count(&self, node: ObjRef, count: u32) {
        self.page_counts.lock().unwrap().insert(node, count);
    }

    fn root_is_readable(&self) -> bool {
        let root = self.trailer.get(b"Root").map(|root| self.deref(root));
        matches!(root, Some(Ok(Obj::Dict(_))))
    }

    fn new(source: Source, xref: XrefTable, trailer: Dict) -> Self {
        Self {
            source,
            xref,
            trailer,
            objstm_cache: Mutex::new(ObjStreamCache {
                map: HashMap::new(),
                total: 0,
                tick: 0,
            }),
            incremental: false,
            crypt: None,
            image_masks: MaskCache::default(),
            substitutes: Default::default(),
            lenient: false,
            repair: OnceLock::new(),
            stream_marks: OnceLock::new(),
            partial: Mutex::default(),
            page_counts: Mutex::default(),
        }
    }

    /// Marca el documento como reconstruido: ya no se repara otra vez.
    fn rebuilt(&mut self) {
        self.lenient = true;
        self.incremental = true;
        self.repair = OnceLock::from(None);
    }

    fn from_xref(source: Source) -> Result<Self, Error> {
        let data: &[u8] = &source;
        let startxref = find_startxref(data)?;
        let mut sections: Vec<Section> = Vec::new();
        let mut trailer = Dict::new();
        let mut visited: Vec<u64> = Vec::new();
        let mut next_offset = Some(startxref);
        while let Some(offset) = next_offset {
            if visited.contains(&offset) {
                return Err(Error::Invalid("ciclo en /Prev".into()));
            }
            visited.push(offset);
            let section = parse_section(data, offset)?;
            merge_missing(&mut trailer, &section.trailer);
            let mut prev = section.prev;
            let xref_stm = section.xref_stm;
            sections.push(section);
            if let Some(xref_stream_offset) = xref_stm {
                if visited.contains(&xref_stream_offset) {
                    return Err(Error::Invalid("ciclo en /XRefStm".into()));
                }
                visited.push(xref_stream_offset);
                let hybrid = parse_section(data, xref_stream_offset)?;
                merge_missing(&mut trailer, &hybrid.trailer);
                let hybrid_prev = hybrid.prev;
                sections.push(hybrid);
                if prev.is_none() {
                    prev = hybrid_prev;
                }
            }
            next_offset = prev;
        }
        if trailer.get(b"Root").is_none() {
            return Err(Error::Missing("Root"));
        }
        let incremental = sections.len() > 1;
        let xref = build_xref(sections);
        source.release(0..source.len());
        let mut doc = Self::new(source, xref, trailer);
        doc.incremental = incremental;
        // Se resuelve con `crypt` aún vacío: `/Encrypt` no va cifrado.
        doc.crypt = Decryption::open(&doc.trailer, doc.source.len(), &mut |obj| doc.deref(obj))?;
        Ok(doc)
    }

    /// Diccionario del trailer.
    pub fn trailer(&self) -> Result<&Dict, Error> {
        Ok(&self.trailer)
    }

    /// Número de entradas de la tabla xref, usado como cota de ciclos.
    pub(crate) fn object_count(&self) -> usize {
        self.xref.len()
    }

    /// Mayor número de objeto presente en la tabla xref.
    pub(crate) fn max_object_number(&self) -> u32 {
        self.xref.max_object_number()
    }

    /// Object streams distintos citados por entradas comprimidas de la xref.
    pub(crate) fn compressed_streams(&self) -> Vec<u32> {
        self.xref.compressed_streams()
    }

    /// Indica si la xref viene de varias secciones (actualización incremental).
    pub(crate) fn is_incremental(&self) -> bool {
        self.incremental
    }

    /// Resuelve un objeto de la xref que debe ser un flujo directo, sin pasar
    /// por la caché de object streams.
    pub(crate) fn direct_stream(&self, num: u32) -> Result<Arc<Stream>, Error> {
        let entry = self.xref.get(num);
        if entry.tag() != 1 {
            return Err(Error::Invalid("object stream no es objeto directo".into()));
        }
        let reference = ObjRef {
            num,
            r#gen: entry.generation(),
        };
        let mut stack = Vec::new();
        match self.resolve_ref(reference, &mut stack, 0)? {
            Obj::Stream(stream) => Ok(stream),
            _ => Err(Error::Invalid("object stream no es un flujo".into())),
        }
    }

    /// Suelta la memoria del archivo que ocupan estos object streams, ya
    /// recorridos: el tramo entre el primero y el último.
    pub(crate) fn release_streams(&self, streams: &[u32]) {
        let offsets = streams
            .iter()
            .map(|&num| self.xref.get(num))
            .filter(|entry| entry.tag() == 1)
            .filter_map(|entry| usize::try_from(entry.offset()).ok());
        let (low, high) = offsets.fold((usize::MAX, 0), |(low, high), at| {
            (low.min(at), high.max(at))
        });
        if low < high {
            self.source.release(low..high);
        }
    }

    /// Ubicación comprimida que la xref señala para `num`, si es de tipo 2.
    pub(crate) fn authoritative_compressed_location(&self, num: u32) -> Option<(u32, u32)> {
        let entry = self.xref.get(num);
        if entry.tag() == 2 {
            Some((entry.stream(), entry.index()))
        } else {
            None
        }
    }

    /// Object stream que habría que descomprimir para resolver `reference`, si es
    /// una entrada comprimida aplicable.
    pub(crate) fn compressed_stream_of(&self, reference: ObjRef) -> Option<u32> {
        if reference.r#gen != 0 {
            return None;
        }
        let entry = self.xref.get(reference.num);
        if entry.tag() == 2 {
            Some(entry.stream())
        } else {
            None
        }
    }

    /// Resuelve una referencia indirecta a su objeto.
    pub fn resolve(&self, reference: ObjRef) -> Result<Obj, Error> {
        let mut stack = Vec::new();
        self.resolve_ref(reference, &mut stack, 0)
    }

    /// Sigue una referencia si el objeto es `Obj::Ref`; devuelve el resto tal cual.
    pub fn deref(&self, obj: &Obj) -> Result<Obj, Error> {
        let mut stack = Vec::new();
        self.deref_obj(obj, &mut stack, 0)
    }

    fn deref_obj(&self, obj: &Obj, stack: &mut Vec<ObjRef>, depth: usize) -> Result<Obj, Error> {
        match obj {
            Obj::Ref(r) => self.resolve_ref(*r, stack, depth + 1),
            other => Ok(other.clone()),
        }
    }

    fn resolve_ref(
        &self,
        reference: ObjRef,
        stack: &mut Vec<ObjRef>,
        depth: usize,
    ) -> Result<Obj, Error> {
        if depth > MAX_RESOLVE_DEPTH {
            return Err(Error::Invalid("referencias demasiado anidadas".into()));
        }
        let base = stack.len();
        let result = (|| -> Result<Obj, Error> {
            let mut current = reference;
            loop {
                if stack.contains(&current) {
                    return Err(Error::Invalid("referencia circular".into()));
                }
                let entry = self.xref.get(current.num);
                match entry.tag() {
                    0 | 3 => return Ok(Obj::Null),
                    1 => {
                        if current.r#gen != entry.generation() {
                            if !self.lenient {
                                return Ok(Obj::Null);
                            }
                            current.r#gen = entry.generation();
                        }
                        stack.push(current);
                        let obj = self.read_in_use(current, entry.offset(), stack, depth)?;
                        match obj {
                            Obj::Ref(next) => current = next,
                            other => return Ok(other),
                        }
                    }
                    2 => {
                        if current.r#gen != 0 {
                            return Ok(Obj::Null);
                        }
                        stack.push(current);
                        let obj = self.read_compressed(
                            current,
                            entry.stream(),
                            entry.index(),
                            stack,
                            depth,
                        )?;
                        match obj {
                            Obj::Ref(next) => current = next,
                            other => return Ok(other),
                        }
                    }
                    _ => return Ok(Obj::Null),
                }
            }
        })();
        stack.truncate(base);
        match result {
            Err(error @ (Error::Syntax { .. } | Error::Invalid(_) | Error::Missing(_))) => {
                match self.repaired() {
                    Some(fixed) => fixed.resolve_ref(reference, stack, depth),
                    None => Err(error),
                }
            }
            other => other,
        }
    }

    fn repaired(&self) -> Option<&Document> {
        self.repair
            .get_or_init(|| {
                let fixed = recover::recover(&self.source, Some(&self.xref));
                fixed.ok().map(Box::new)
            })
            .as_deref()
    }

    fn resolve_value(
        &self,
        dict: &Dict,
        key: &[u8],
        stack: &mut Vec<ObjRef>,
        depth: usize,
    ) -> Result<Option<Obj>, Error> {
        match dict.get(key) {
            None => Ok(None),
            Some(obj) => Ok(Some(self.deref_obj(obj, stack, depth + 1)?)),
        }
    }

    fn read_in_use(
        &self,
        reference: ObjRef,
        offset: u64,
        stack: &mut Vec<ObjRef>,
        depth: usize,
    ) -> Result<Obj, Error> {
        let data: &[u8] = &self.source;
        let start =
            usize::try_from(offset).map_err(|_| syntax(0, "offset de objeto demasiado grande"))?;
        if start >= data.len() {
            return Err(syntax(start, "offset de objeto fuera del archivo"));
        }
        let mut lex = Lexer::new(data, start);
        let num = match lex.next()? {
            Token::Int(n) if n >= 0 && n <= i64::from(u32::MAX) => n as u32,
            _ => return Err(syntax(start, "número de objeto no válido")),
        };
        let generation = match lex.next()? {
            Token::Int(n) if (0..=i64::from(u16::MAX)).contains(&n) => n as u16,
            _ => return Err(syntax(lex.pos(), "generación de objeto no válida")),
        };
        match lex.next()? {
            Token::Keyword(word) if word.as_ref() == b"obj" => {}
            _ => return Err(syntax(lex.pos(), "falta obj")),
        }
        if num != reference.num || generation != reference.r#gen {
            return Err(syntax(start, "el objeto tiene otro número o generación"));
        }
        let obj = lex.parse_object()?;
        match lex.next()? {
            Token::Keyword(word) if word.as_ref() == b"endobj" => match &self.crypt {
                Some(crypt) => crypt.object(reference, obj),
                None => Ok(obj),
            },
            Token::Keyword(word) if word.as_ref() == b"stream" => {
                let dict = match obj {
                    Obj::Dict(d) => d,
                    _ => return Err(syntax(start, "stream sin diccionario")),
                };
                let data_start = stream_eol(data, lex.pos());
                let data_end = self.stream_end(&dict, data_start, stack, depth)?;
                let dict = match &self.crypt {
                    Some(crypt) => crypt.dict(reference, &dict)?,
                    None => (*dict).clone(),
                };
                Ok(Obj::Stream(Arc::new(Stream {
                    id: reference,
                    dict,
                    range: data_start as u64..data_end as u64,
                })))
            }
            // Sin `endobj`: el objeto ya se leyó entero.
            _ => match &self.crypt {
                Some(crypt) => crypt.object(reference, obj),
                None => Ok(obj),
            },
        }
    }

    /// Fin de los datos: el que diga `/Length` si cae en `endstream`; si no,
    /// donde esté el primero.
    fn stream_end(
        &self,
        dict: &Dict,
        data_start: usize,
        stack: &mut Vec<ObjRef>,
        depth: usize,
    ) -> Result<usize, Error> {
        let data: &[u8] = &self.source;
        let declared = match self.resolve_value(dict, b"Length", stack, depth) {
            Ok(Some(Obj::Int(n))) => usize::try_from(n).ok(),
            _ => None,
        };
        let end = declared
            .and_then(|length| data_start.checked_add(length))
            .filter(|&end| end <= data.len() && recover::ends_stream(data, end));
        if let Some(end) = end {
            return Ok(end);
        }
        let marks = self
            .stream_marks
            .get_or_init(|| recover::stream_marks(data));
        let end = recover::stream_end_at(data, marks, data_start.min(data.len()));
        Ok(end)
    }

    fn read_compressed(
        &self,
        reference: ObjRef,
        stream_num: u32,
        index: u32,
        stack: &mut Vec<ObjRef>,
        depth: usize,
    ) -> Result<Obj, Error> {
        let cached = self.object_stream(stream_num, stack, depth)?;
        let entries = &cached.pairs;
        let idx = index as usize;
        if idx >= entries.len() {
            return Err(Error::Invalid(format!(
                "índice {} fuera del object stream {}",
                index, stream_num
            )));
        }
        let (entry_num, offset) = entries[idx];
        if entry_num != reference.num {
            return Err(syntax(0, "el object stream tiene otro número de objeto"));
        }
        let start = cached
            .first
            .checked_add(offset)
            .ok_or_else(|| syntax(0, "offset de object stream desbordado"))?;
        let end = if idx + 1 < entries.len() {
            cached
                .first
                .checked_add(entries[idx + 1].1)
                .filter(|&next| next >= start)
                .unwrap_or(cached.data.len())
        } else {
            cached.data.len()
        };
        if start > end || end > cached.data.len() {
            return Err(syntax(0, "objeto fuera del object stream"));
        }
        let mut lex = Lexer::new(&cached.data[start..end], 0);
        lex.parse_object()
    }

    fn load_object_stream(
        &self,
        stream_num: u32,
        stack: &mut Vec<ObjRef>,
        depth: usize,
    ) -> Result<Arc<CachedObjStream>, Error> {
        let entry = self.xref.get(stream_num);
        let generation = match entry.tag() {
            0 => return Err(Error::Invalid("object stream ausente".into())),
            1 => entry.generation(),
            _ => return Err(Error::Invalid("object stream no es objeto directo".into())),
        };
        let stream_obj = self.resolve_ref(
            ObjRef {
                num: stream_num,
                r#gen: generation,
            },
            stack,
            depth + 1,
        )?;
        let stream = match stream_obj {
            Obj::Stream(s) => s,
            _ => return Err(Error::Invalid("object stream no es un flujo".into())),
        };
        let data = self.stream_data_inner(&stream, stack, depth + 1)?;
        let count = match self.resolve_value(&stream.dict, b"N", stack, depth)? {
            Some(Obj::Int(n)) if n >= 0 => n as u64,
            _ => return Err(Error::Missing("/N en object stream")),
        };
        let first = match self.resolve_value(&stream.dict, b"First", stack, depth)? {
            Some(Obj::Int(n)) if n >= 0 => n as usize,
            _ => return Err(Error::Missing("/First en object stream")),
        };
        if first > data.len() {
            return Err(syntax(first, "/First fuera del object stream"));
        }
        let pairs = object_stream_pairs(&data, first, count);
        let size = data.len().saturating_add(pairs.len().saturating_mul(16));
        Ok(Arc::new(CachedObjStream {
            data,
            first,
            pairs,
            size,
        }))
    }

    fn object_stream(
        &self,
        stream_num: u32,
        stack: &mut Vec<ObjRef>,
        depth: usize,
    ) -> Result<Arc<CachedObjStream>, Error> {
        {
            let mut cache = self
                .objstm_cache
                .lock()
                .map_err(|_| Error::Invalid("caché de object streams envenenada".into()))?;
            cache.tick += 1;
            let tick = cache.tick;
            if let Some(found) = cache.map.get_mut(&stream_num) {
                found.last_used = tick;
                return Ok(found.stream.clone());
            }
        }
        let computed = self.load_object_stream(stream_num, stack, depth)?;
        if computed.size <= MAX_OBJSTM_CACHE {
            let mut cache = self
                .objstm_cache
                .lock()
                .map_err(|_| Error::Invalid("caché de object streams envenenada".into()))?;
            if !cache.map.contains_key(&stream_num) {
                while cache.total.saturating_add(computed.size) > MAX_OBJSTM_CACHE
                    && !cache.map.is_empty()
                {
                    let victim = cache
                        .map
                        .iter()
                        .min_by_key(|(_, e)| e.last_used)
                        .map(|(k, _)| *k);
                    if let Some(key) = victim
                        && let Some(old) = cache.map.remove(&key)
                    {
                        cache.total = cache.total.saturating_sub(old.stream.size);
                    }
                }
                cache.tick += 1;
                let tick = cache.tick;
                cache.total += computed.size;
                cache.map.insert(
                    stream_num,
                    CacheEntry {
                        stream: computed.clone(),
                        last_used: tick,
                    },
                );
            }
        }
        Ok(computed)
    }

    /// Lee y valida un object stream sin guardarlo en la caché de objetos.
    pub(crate) fn object_stream_for_index(
        &self,
        stream_num: u32,
    ) -> Result<Arc<CachedObjStream>, Error> {
        let mut stack = Vec::new();
        self.load_object_stream(stream_num, &mut stack, 0)
    }

    /// Indica si los flujos del fichero no se pueden leer tal cual de él.
    pub(crate) fn is_encrypted(&self) -> bool {
        self.crypt.is_some()
    }

    /// Bytes de un flujo, descifrados y sin descomprimir.
    pub fn raw_stream<'a>(&'a self, stream: &Stream) -> Result<&'a [u8], Error> {
        self.raw_stream_inner(stream, &mut Vec::new(), 0)
    }

    fn raw_stream_inner<'a>(
        &'a self,
        stream: &Stream,
        stack: &mut Vec<ObjRef>,
        depth: usize,
    ) -> Result<&'a [u8], Error> {
        let raw = self.file_stream(stream)?;
        match &self.crypt {
            None => Ok(raw),
            Some(crypt) => crypt.stream(stream, raw, &mut |obj| {
                self.deref_obj(obj, stack, depth + 1)
            }),
        }
    }

    /// Los bytes del flujo tal como están en el archivo.
    fn file_stream<'a>(&'a self, stream: &Stream) -> Result<&'a [u8], Error> {
        let data: &[u8] = &self.source;
        let start =
            usize::try_from(stream.range.start).map_err(|_| Error::Invalid("range".into()))?;
        let end = usize::try_from(stream.range.end).map_err(|_| Error::Invalid("range".into()))?;
        if start > end || end > data.len() {
            return Err(Error::Invalid("flujo fuera del archivo".into()));
        }
        Ok(&data[start..end])
    }

    /// Contenido de un flujo ya descomprimido y filtrado.
    pub fn stream_data(&self, stream: &Stream) -> Result<Arc<[u8]>, Error> {
        let mut stack = Vec::new();
        self.stream_data_inner(stream, &mut stack, 0)
    }

    /// Igual que `stream_data`, pero devuelve el vector sin convertirlo a `Arc`
    /// para no duplicar los flujos grandes de contenido.
    pub fn stream_data_vec(&self, stream: &Stream) -> Result<Vec<u8>, Error> {
        self.stream_data_capped(stream, Cap::strict(filters::STREAM_LIMIT))
    }

    /// Igual que `stream_data_vec`, con el tope que pida quien lo usa.
    pub fn stream_data_capped(&self, stream: &Stream, cap: Cap) -> Result<Vec<u8>, Error> {
        let mut stack = Vec::new();
        self.stream_data_vec_inner(stream, cap, &mut stack, 0)
    }

    fn stream_data_vec_inner(
        &self,
        stream: &Stream,
        cap: Cap,
        stack: &mut Vec<ObjRef>,
        depth: usize,
    ) -> Result<Vec<u8>, Error> {
        let raw = self.raw_stream_inner(stream, stack, depth)?;
        let raw_len = raw.len();
        let mut chain = filters::parse(&stream.dict, |obj| self.deref_obj(obj, stack, depth + 1))?;
        self.load_jbig2_globals(&mut chain, stack, depth)?;
        filters::take_partial();
        let mut decoded = filters::decode(&chain, raw, cap)?;
        if filters::take_partial() {
            self.partial.lock().unwrap().insert(stream.range.start);
        }
        if raw_len >= filters::PARALLEL_INFLATE_THRESHOLD
            && decoded.capacity() > decoded.len().saturating_add(1 << 20)
        {
            decoded.shrink_to_fit();
        }
        if raw_len >= filters::PARALLEL_INFLATE_THRESHOLD
            && let (Ok(start), Ok(end)) = (
                usize::try_from(stream.range.start),
                usize::try_from(stream.range.end),
            )
        {
            let _ = self.source.advise(Advice::DontNeed, start..end);
        }
        Ok(decoded)
    }

    /// Cambia el flujo `/JBIG2Globals` de la cadena por sus bytes, que es como
    /// el filtro los espera.
    fn load_jbig2_globals(
        &self,
        chain: &mut [filters::Filter],
        stack: &mut Vec<ObjRef>,
        depth: usize,
    ) -> Result<(), Error> {
        for filter in chain.iter_mut().filter(|f| f.name == b"JBIG2Decode") {
            let Some(Obj::Stream(globals)) = filter.parms.get(b"JBIG2Globals").cloned() else {
                continue;
            };
            // Los globales no pueden tener a su vez globales sin fin.
            if depth > 2 {
                return Err(Error::Invalid("/JBIG2Globals anidados".into()));
            }
            let cap = Cap::strict(MAX_JBIG2_GLOBALS);
            // Sin ellos aún se dibuja lo que la página traiga por sí misma; lo
            // que los necesite lo rechaza el filtro.
            if let Ok(bytes) = self.stream_data_vec_inner(&globals, cap, stack, depth + 1) {
                filter
                    .parms
                    .insert(&b"JBIG2Globals"[..], Obj::Str(bytes.into()));
            }
        }
        Ok(())
    }

    fn stream_data_inner(
        &self,
        stream: &Stream,
        stack: &mut Vec<ObjRef>,
        depth: usize,
    ) -> Result<Arc<[u8]>, Error> {
        let cap = Cap::strict(filters::STREAM_LIMIT);
        let decoded = self.stream_data_vec_inner(stream, cap, stack, depth)?;
        Ok(Arc::from(decoded))
    }
}

#[cfg(test)]
mod tests {
    use super::Document;
    use crate::error::Error;
    use crate::pages::PageTree;
    use crate::syntax::{Obj, ObjRef};

    /// Envuelve `data` en zlib con bloques almacenados, sin comprimir.
    fn zlib_stored(data: &[u8]) -> Vec<u8> {
        let mut out = vec![0x78, 0x01];
        let blocks = data.chunks(u16::MAX as usize);
        let last = blocks.len() - 1;
        for (i, block) in blocks.enumerate() {
            let len = block.len() as u16;
            out.push(u8::from(i == last));
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&(!len).to_le_bytes());
            out.extend_from_slice(block);
        }
        out.extend_from_slice(&crate::flate::adler32_update(1, data).to_be_bytes());
        out
    }

    #[test]
    fn packed_xref_entry_round_trips() {
        let used = super::XrefEntry::in_use(123_456_789_012, u16::MAX);
        assert_eq!((used.tag(), used.offset()), (1, 123_456_789_012));
        assert_eq!(used.generation(), u16::MAX);
        let packed = super::XrefEntry::compressed(u32::MAX, 70_000);
        assert_eq!((packed.tag(), packed.stream()), (2, u32::MAX));
        assert_eq!(packed.index(), 70_000);
        let far = super::XrefEntry::in_use(u64::MAX, 0);
        assert_eq!(far.offset(), super::MAX_PACKED_OFFSET);
    }

    #[test]
    fn streamed_xref_matches_whole_decoding() {
        let widths = [1, 4, 2];
        let count = 700_000usize;
        let mut plain = Vec::with_capacity(count * 7);
        for i in 0..count as u32 {
            plain.push((i % 3) as u8);
            plain.extend_from_slice(&i.wrapping_mul(2_654_435_761).to_be_bytes());
            plain.extend_from_slice(&((i % 1000) as u16).to_be_bytes());
        }
        let raw = zlib_stored(&plain);
        let dict = crate::syntax::Lexer::new(b"<< /Filter /FlateDecode >>", 0)
            .parse_object()
            .unwrap();
        let Obj::Dict(dict) = dict else {
            panic!("no es un diccionario");
        };
        let streamed = super::streamed_xref_run(&dict, &raw, widths, count)
            .expect("camino por trozos")
            .unwrap();
        let whole = super::parse_xref_run(&plain, widths).unwrap();
        assert!((0..count as u32).all(|i| streamed.get(i).0 == whole[i as usize].0));
        let short = super::streamed_xref_run(&dict, &raw, widths, count + 1);
        assert!(short.expect("camino por trozos").is_err());
    }

    #[test]
    fn compact_xref_handles_overflow() {
        let mut builder = super::CompactBuilder::new();
        let mut entries = vec![0u32; 6];
        let mut raw = Vec::new();
        let push = |buf: &mut Vec<u8>, ty: u8, f2: u64, f3: u16| {
            buf.push(ty);
            buf.extend_from_slice(&f2.to_be_bytes()[2..]);
            buf.extend_from_slice(&f3.to_be_bytes());
        };
        push(&mut raw, 0, 0, 0); // libre
        push(&mut raw, 1, 42, 0); // en uso compacto
        push(&mut raw, 1, 100, 3); // generación != 0 -> overflow
        push(&mut raw, 1, 1 << 31, 0); // desplazamiento grande -> overflow
        push(&mut raw, 2, 77, 12); // comprimido compacto
        push(&mut raw, 2, 99, 40_000); // índice grande -> overflow
        let parsed = builder
            .parse_entries(&raw, [1, 6, 2], &mut entries)
            .unwrap();
        assert_eq!(parsed, 6);
        let compact = builder.finish(entries);
        assert_eq!(compact.get(0), super::XrefEntry::FREE);
        assert_eq!(compact.get(1), super::XrefEntry::in_use(42, 0));
        assert_eq!(compact.get(2), super::XrefEntry::in_use(100, 3));
        assert_eq!(compact.get(3), super::XrefEntry::in_use(1 << 31, 0));
        assert_eq!(compact.get(4), super::XrefEntry::compressed(77, 12));
        assert_eq!(compact.get(5), super::XrefEntry::compressed(99, 40_000));
        assert_eq!(compact.get(6), super::XrefEntry::ABSENT);
        assert_eq!(compact.compressed_streams(), vec![77, 99]);
        assert_eq!(compact.count, 6);
        assert_eq!(compact.max_num, 5);
    }

    fn build_classic(objects: &[Vec<u8>], trailer_extra: &str) -> Vec<u8> {
        let mut out = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        for (i, body) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} {} obj\n", i + 1, 0).as_bytes());
            out.extend_from_slice(body);
            out.extend_from_slice(b"\nendobj\n");
        }
        let xref_off = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n", objects.len() + 1).as_bytes());
        out.extend_from_slice(b"0000000000 65535 f \n");
        for off in offsets {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R {} >>\nstartxref\n{}\n%%EOF\n",
                objects.len() + 1,
                trailer_extra,
                xref_off
            )
            .as_bytes(),
        );
        out
    }

    fn classic_objects() -> Vec<Vec<u8>> {
        vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 200] /Contents 4 0 R >>".to_vec(),
            b"<< /Length 6 0 R >>\nstream\nq Q\nendstream".to_vec(),
            b"3".to_vec(),
            b"5 0 R".to_vec(),
        ]
    }

    fn pdf_classic() -> Vec<u8> {
        build_classic(&classic_objects(), "")
    }

    fn push_xref_entry(data: &mut Vec<u8>, ty: u8, f2: u64, f3: u8) {
        data.push(ty);
        let bytes = f2.to_be_bytes();
        data.extend_from_slice(&bytes[2..]);
        data.push(f3);
    }

    fn pdf_xref_stream() -> Vec<u8> {
        let bodies: [&[u8]; 3] = [
            b"<< /Type /Catalog /Pages 2 0 R >>",
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 200] >>",
        ];
        let mut out = b"%PDF-1.5\n".to_vec();
        let mut offs = Vec::new();
        for (i, body) in bodies.iter().enumerate() {
            offs.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
            out.extend_from_slice(body);
            out.extend_from_slice(b"\nendobj\n");
        }
        let xref_off = out.len();
        offs.push(xref_off);
        let mut data = Vec::new();
        push_xref_entry(&mut data, 0, 0, 0);
        for off in &offs {
            push_xref_entry(&mut data, 1, *off as u64, 0);
        }
        let dict = format!(
            "<< /Type /XRef /Size 5 /Root 1 0 R /W [1 6 1] /Index [0 5] /Length {} >>",
            data.len()
        );
        out.extend_from_slice(format!("4 0 obj\n{dict}\nstream\n").as_bytes());
        out.extend_from_slice(&data);
        out.extend_from_slice(b"\nendstream\nendobj\n");
        out.extend_from_slice(format!("startxref\n{xref_off}\n%%EOF\n").as_bytes());
        out
    }

    fn pdf_object_stream() -> Vec<u8> {
        let bodies: [&[u8]; 3] = [
            b"<< /Type /Catalog /Pages 2 0 R >>",
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 10 20] >>",
        ];
        let mut out = b"%PDF-1.5\n".to_vec();
        let mut offs = Vec::new();
        for (i, body) in bodies.iter().enumerate() {
            offs.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
            out.extend_from_slice(body);
            out.extend_from_slice(b"\nendobj\n");
        }
        let body1 = "<< /Roto";
        let body2 = "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 30 40] >>";
        let header = format!("10 0 11 {} ", body1.len());
        let first = header.len();
        let mut stream_data = header.into_bytes();
        stream_data.extend_from_slice(body1.as_bytes());
        stream_data.extend_from_slice(body2.as_bytes());
        let stream_off = out.len();
        out.extend_from_slice(
            format!(
                "5 0 obj\n<< /Type /ObjStm /N 2 /First {first} /Length {} >>\nstream\n",
                stream_data.len()
            )
            .as_bytes(),
        );
        out.extend_from_slice(&stream_data);
        out.extend_from_slice(b"\nendstream\nendobj\n");
        let xref_off = out.len();
        let mut entries = Vec::new();
        push_xref_entry(&mut entries, 0, 0, 0);
        for off in &offs {
            push_xref_entry(&mut entries, 1, *off as u64, 0);
        }
        push_xref_entry(&mut entries, 0, 0, 0);
        push_xref_entry(&mut entries, 1, stream_off as u64, 0);
        push_xref_entry(&mut entries, 1, xref_off as u64, 0);
        push_xref_entry(&mut entries, 2, 5, 0);
        push_xref_entry(&mut entries, 2, 5, 1);
        let dict = format!(
            "<< /Type /XRef /Size 12 /Root 1 0 R /W [1 6 1] /Index [0 7 10 2] /Length {} >>",
            entries.len()
        );
        out.extend_from_slice(format!("6 0 obj\n{dict}\nstream\n").as_bytes());
        out.extend_from_slice(&entries);
        out.extend_from_slice(b"\nendstream\nendobj\n");
        out.extend_from_slice(format!("startxref\n{xref_off}\n%%EOF\n").as_bytes());
        out
    }

    fn hex_bytes(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    fn pdf_flate() -> Vec<u8> {
        let compressed = hex_bytes("789ccbc8cf490400042a01a5");
        let mut body = format!(
            "<< /Length {} /Filter /FlateDecode >>\nstream\n",
            compressed.len()
        )
        .into_bytes();
        body.extend_from_slice(&compressed);
        body.extend_from_slice(b"\nendstream");
        let objects = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /MediaBox [0 0 10 10] /Contents 4 0 R >>".to_vec(),
            body,
        ];
        build_classic(&objects, "")
    }

    #[test]
    fn document_without_pages_does_not_panic() {
        assert!(Document::from_bytes(Vec::new()).is_err());
        assert!(Document::from_bytes(b"%PDF-1.4\n".to_vec()).is_err());
        assert!(Document::from_bytes(b"startxref\n0\n%%EOF".to_vec()).is_err());
    }

    #[test]
    fn classic_xref_and_indirect_length() {
        let doc = Document::from_bytes(pdf_classic()).unwrap();
        assert_eq!(
            doc.resolve(ObjRef { num: 5, r#gen: 0 }).unwrap(),
            Obj::Int(3)
        );
        let contents = doc.resolve(ObjRef { num: 4, r#gen: 0 }).unwrap();
        let s = contents.as_stream().unwrap();
        assert_eq!(doc.raw_stream(s).unwrap(), b"q Q");
        assert_eq!(&*doc.stream_data(s).unwrap(), b"q Q");
        let catalog = doc.resolve(ObjRef { num: 1, r#gen: 0 }).unwrap();
        assert_eq!(
            catalog.as_dict().unwrap().get(b"Pages"),
            Some(&Obj::Ref(ObjRef { num: 2, r#gen: 0 }))
        );
        assert_eq!(
            doc.resolve(ObjRef { num: 99, r#gen: 0 }).unwrap(),
            Obj::Null
        );
        assert_eq!(doc.resolve(ObjRef { num: 0, r#gen: 0 }).unwrap(), Obj::Null);
        assert_eq!(doc.resolve(ObjRef { num: 1, r#gen: 7 }).unwrap(), Obj::Null);
    }

    #[test]
    fn xref_stream_with_six_byte_field() {
        let doc = Document::from_bytes(pdf_xref_stream()).unwrap();
        assert_eq!(
            doc.resolve(ObjRef { num: 1, r#gen: 0 })
                .unwrap()
                .as_dict()
                .unwrap()
                .get(b"Type")
                .unwrap()
                .as_name(),
            Some(&b"Catalog"[..])
        );
        let xref = doc.resolve(ObjRef { num: 4, r#gen: 0 }).unwrap();
        assert_eq!(
            xref.as_stream()
                .unwrap()
                .dict
                .get(b"Type")
                .unwrap()
                .as_name(),
            Some(&b"XRef"[..])
        );
        assert_eq!(doc.resolve(ObjRef { num: 9, r#gen: 0 }).unwrap(), Obj::Null);
    }

    #[test]
    fn object_stream_reads_only_requested_object() {
        let doc = Document::from_bytes(pdf_object_stream()).unwrap();
        let second = doc.resolve(ObjRef { num: 11, r#gen: 0 }).unwrap();
        assert_eq!(
            second
                .as_dict()
                .unwrap()
                .get(b"MediaBox")
                .unwrap()
                .as_array()
                .unwrap()[3]
                .as_i64(),
            Some(40)
        );
        assert!(doc.resolve(ObjRef { num: 10, r#gen: 0 }).is_err());
        assert!(matches!(
            doc.resolve(ObjRef { num: 11, r#gen: 1 }).unwrap(),
            Obj::Null
        ));
    }

    #[test]
    fn giant_numbers_do_not_reserve_memory() {
        let classic = b"%PDF-1.4\nxref\n0 4000000000\ntrailer\n<< /Size 1 /Root 1 0 R >>\nstartxref\n9\n%%EOF\n";
        assert!(Document::from_bytes(classic.to_vec()).is_err());
        let mut out = b"%PDF-1.5\n".to_vec();
        let off = out.len();
        out.extend_from_slice(
            b"1 0 obj\n<< /Type /XRef /Size 4000000000 /Root 2 0 R /W [1 6 2] /Length 0 >>\nstream\n\nendstream\nendobj\nstartxref\n",
        );
        out.extend_from_slice(format!("{off}\n%%EOF\n").as_bytes());
        assert!(Document::from_bytes(out).is_err());
    }

    #[test]
    fn document_is_send_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<Document>();
    }

    #[test]
    fn cycle_in_prev_rebuilds_the_index() {
        let objects = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [] /Count 0 >>".to_vec(),
        ];
        let mut pdf = build_classic(&objects, "");
        let xref_off = pdf.windows(6).rposition(|w| w == b"\nxref\n").unwrap() + 1;
        let marker = b"/Root 1 0 R ";
        let pos = pdf
            .windows(marker.len())
            .rposition(|w| w == marker)
            .unwrap()
            + marker.len();
        let extra = format!("/Prev {xref_off} ");
        pdf.splice(pos..pos, extra.bytes());
        // La xref no vale: se reconstruye el índice.
        assert!(Document::from_bytes(pdf).is_ok());
    }

    #[test]
    fn circular_references_are_error() {
        let objects = vec![b"2 0 R".to_vec(), b"1 0 R".to_vec()];
        let pdf = build_classic(&objects, "");
        let doc = Document::from_bytes(pdf).unwrap();
        assert!(matches!(
            doc.resolve(ObjRef { num: 1, r#gen: 0 }),
            Err(Error::Invalid(_))
        ));
        let objects = vec![b"1 0 R".to_vec()];
        let pdf = build_classic(&objects, "");
        let doc = Document::from_bytes(pdf).unwrap();
        assert!(doc.resolve(ObjRef { num: 1, r#gen: 0 }).is_err());
    }

    #[test]
    fn xref_with_prev_and_free_object() {
        let mut objects = classic_objects();
        objects[3] = b"<< /Length 3 >>\nstream\nq Q\nendstream".to_vec();
        objects.push(b"42".to_vec());
        objects.push(b"43".to_vec());
        let base = build_classic(&objects, "/Info 2 0 R");
        let old_xref_off = base.windows(6).rposition(|w| w == b"\nxref\n").unwrap() + 1;
        let mut out = base.clone();
        let new3_off = out.len();
        out.extend_from_slice(b"3 0 obj\n<< /Type /Page /MediaBox [0 0 50 60] >>\nendobj\n");
        let xref_off = out.len();
        out.extend_from_slice(b"xref\n3 2\n");
        out.extend_from_slice(format!("{new3_off:010} 00000 n \n").as_bytes());
        out.extend_from_slice(b"0000000000 65535 f \n");
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size 7 /Root 1 0 R /Prev {old_xref_off} >>\nstartxref\n{xref_off}\n%%EOF\n"
            )
            .as_bytes(),
        );
        let doc = Document::from_bytes(out).unwrap();
        let p = doc.resolve(ObjRef { num: 3, r#gen: 0 }).unwrap();
        assert_eq!(
            p.as_dict()
                .unwrap()
                .get(b"MediaBox")
                .unwrap()
                .as_array()
                .unwrap()[2]
                .as_i64(),
            Some(50)
        );
        assert_eq!(doc.resolve(ObjRef { num: 4, r#gen: 0 }).unwrap(), Obj::Null);
        assert_eq!(
            doc.resolve(ObjRef { num: 5, r#gen: 0 }).unwrap(),
            Obj::Int(3)
        );
        assert!(doc.trailer().unwrap().get(b"Info").is_some());
        assert!(doc.trailer().unwrap().get(b"Root").is_some());
    }

    #[test]
    fn unsupported_filters_and_flate() {
        let doc = Document::from_bytes(pdf_flate()).unwrap();
        let s = doc.resolve(ObjRef { num: 4, r#gen: 0 }).unwrap();
        assert_eq!(&*doc.stream_data(s.as_stream().unwrap()).unwrap(), b"hola");

        let objects = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /MediaBox [0 0 10 10] >>".to_vec(),
            b"<< /Length 4 /Filter /JPXDecode >>\nstream\nhola\nendstream".to_vec(),
        ];
        let doc = Document::from_bytes(build_classic(&objects, "")).unwrap();
        let s = doc.resolve(ObjRef { num: 4, r#gen: 0 }).unwrap();
        assert!(matches!(
            doc.stream_data(s.as_stream().unwrap()),
            Err(Error::Unsupported(ref m)) if m.contains("JPXDecode")
        ));
    }

    /// Una fila de 8 píxeles negros cuya página está en `/JBIG2Globals`.
    #[test]
    fn jbig2_globals_come_from_their_stream() {
        let page: &[u8] = &[
            0, 0, 0, 1, 48, 0, 1, 0, 0, 0, 19, 0, 0, 0, 8, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 4,
            0, 0,
        ];
        let mut globals = b"<< /Length 30 >>\nstream\n".to_vec();
        globals.extend_from_slice(page);
        globals.extend_from_slice(b"\nendstream");
        let objects = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /MediaBox [0 0 10 10] >>".to_vec(),
            b"<< /Length 0 /Filter /JBIG2Decode /DecodeParms << /JBIG2Globals 5 0 R >> >>\n\
              stream\n\nendstream"
                .to_vec(),
            globals,
        ];
        let doc = Document::from_bytes(build_classic(&objects, "")).unwrap();
        let s = doc.resolve(ObjRef { num: 4, r#gen: 0 }).unwrap();
        assert_eq!(&*doc.stream_data(s.as_stream().unwrap()).unwrap(), [0x00]);
    }

    /// Unos globales que no se pueden leer no se llevan lo que la página dibuja
    /// por sí sola: aquí, una fila negra sin nada referido.
    #[test]
    fn broken_jbig2_globals_keep_the_rest_of_the_page() {
        let page: &[u8] = &[
            0, 0, 0, 1, 48, 0, 1, 0, 0, 0, 19, 0, 0, 0, 8, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 4,
            0, 0,
        ];
        let mut body =
            b"<< /Length 30 /Filter /JBIG2Decode /DecodeParms << /JBIG2Globals 5 0 R >> \
            >>\nstream\n"
                .to_vec();
        body.extend_from_slice(page);
        body.extend_from_slice(b"\nendstream");
        let objects = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /MediaBox [0 0 10 10] >>".to_vec(),
            body,
            b"<< /Length 4 /Filter /FlateDecode >>\nstream\nhola\nendstream".to_vec(),
        ];
        let doc = Document::from_bytes(build_classic(&objects, "")).unwrap();
        let s = doc.resolve(ObjRef { num: 4, r#gen: 0 }).unwrap();
        assert_eq!(&*doc.stream_data(s.as_stream().unwrap()).unwrap(), [0x00]);
    }

    #[test]
    fn encryption_unsupported() {
        let objects = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [] /Count 0 >>".to_vec(),
        ];
        let pdf = build_classic(&objects, "/Encrypt 9 0 R");
        assert!(matches!(
            Document::from_bytes(pdf),
            Err(Error::Unsupported(ref m)) if m == "Encrypt"
        ));
    }

    #[test]
    fn basic_zlib() {
        let comp = hex_bytes("789ccbc8cf490400042a01a5");
        assert_eq!(crate::flate::inflate(&comp, None).unwrap(), b"hola");
    }

    #[test]
    fn hostile_inputs_do_not_panic() {
        let bases = vec![
            pdf_classic(),
            pdf_xref_stream(),
            pdf_object_stream(),
            pdf_flate(),
        ];
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for base in &bases {
            for i in 0..2000 {
                let mut bytes = base.clone();
                if i % 3 == 0 {
                    let cut = (next() as usize) % (bytes.len() + 1);
                    bytes.truncate(cut);
                } else {
                    let flips = 1 + (next() % 8) as usize;
                    for _ in 0..flips {
                        if bytes.is_empty() {
                            break;
                        }
                        let pos = (next() as usize) % bytes.len();
                        bytes[pos] = (next() & 0xff) as u8;
                    }
                }
                if let Ok(doc) = Document::from_bytes(bytes) {
                    let _ = doc.trailer();
                    let _ = doc.resolve(ObjRef { num: 1, r#gen: 0 });
                    let _ = doc.resolve(ObjRef { num: 3, r#gen: 0 });
                    let _ = doc.resolve(ObjRef { num: 4, r#gen: 0 });
                    if let Ok(tree) = PageTree::open(&doc) {
                        let _ = tree.page(&doc, 1);
                    }
                }
            }
        }
    }
}
