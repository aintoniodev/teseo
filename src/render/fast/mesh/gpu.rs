//! Dibujo de la página de mallas en la GPU (ADR 0014).
//!
//! Cada muestra de cada píxel (el patrón R2 del refinado de la CPU, el mismo en
//! todos los píxeles) guarda en un búfer de visibilidad el mayor índice de
//! triángulo que la cubre, con un máximo atómico: el resultado no depende del
//! orden en que la GPU reparta el trabajo. Después cada píxel evalúa el
//! programa en sus muestras y las promedia. La GPU lee el almacén compacto de
//! las mallas tal como está, sin pasar por la CPU. Si algo no se reconoce o
//! Metal falla, `render` devuelve `None` y dibuja la CPU.

use super::accel::MeshTimings;
use super::geometry::GeomSpec;
use super::program::{CShade, CompiledProgram, simple_flat};
use crate::geom::Matrix;
use crate::image::Image;
use crate::pool;
use crate::scene::Scene;
use crate::shading::{CompactShape, CompactVertices, MeshVertices, ShadingKind, SlabView};
use crate::sys::metal::{Buffer, Compute, Dispatch};
use crate::view::View;
use std::ffi::CString;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

const SOURCE: &str = include_str!("kernels.metal");
const KERNELS: [&std::ffi::CStr; 3] = [c"fill", c"raster", c"shade"];
const FILL: usize = 0;
const RASTER: usize = 1;
const SHADE: usize = 2;

/// Mallas y sombreados que admite el núcleo de color.
const MAX_MESHES: usize = 4;
const MAX_SHADES: usize = 8;
/// Muestras por píxel: las del refinado de la CPU con pocas celdas por píxel.
const SAMPLES: usize = 12;
/// Triángulos mínimos de una malla para que la GPU compense su arranque.
const MIN_TRIANGLES: usize = if cfg!(test) { 1 } else { 1 << 21 };
/// Tope de memoria de los búferes de visibilidad.
const MAX_VISIBILITY_BYTES: usize = 1 << 29;
/// Palabras de `MeshInfo`, `GeomInfo` y `ShadeInfo` en `kernels.metal`.
const MESH_WORDS: usize = 17;
const GEOM_WORDS: usize = 7;
const SHADE_WORDS: usize = 17;
const OVERFLOW_BYTES: usize = 49;
const VERTEX_BYTES: usize = 7;
/// Residuos por tramo.
const INTERIOR: usize = 7;

static COMPUTE: OnceLock<Option<Compute>> = OnceLock::new();
static WARM: Mutex<Option<std::thread::JoinHandle<Option<Compute>>>> = Mutex::new(None);

#[cfg(test)]
thread_local! {
    /// Las pruebas provocan aquí un fallo de Metal a mitad del dibujo.
    pub(super) static FORCE_FAILURE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn enabled() -> bool {
    cfg!(target_os = "macos")
        && !std::env::var_os("TESEO_GPU").is_some_and(|v| v == "0")
        && pool::thread_count() > 1
}

/// Para las pruebas: hay una GPU de Metal con los núcleos compilados.
#[cfg(test)]
pub(super) fn available() -> bool {
    enabled() && compute().is_some()
}

fn open_compute() -> Option<Compute> {
    let source = CString::new(format!("#define SAMPLES {SAMPLES}u\n{SOURCE}")).ok()?;
    Compute::open(&source, &KERNELS)
}

/// Empieza a preparar Metal en un hilo aparte: compilar los núcleos tarda
/// decenas de milisegundos que así se solapan con el inflado de la malla.
pub(crate) fn warm_up() {
    if !enabled() || COMPUTE.get().is_some() {
        return;
    }
    let mut slot = WARM.lock().unwrap_or_else(|e| e.into_inner());
    if slot.is_none() {
        *slot = Some(std::thread::spawn(open_compute));
    }
}

fn compute() -> Option<&'static Compute> {
    COMPUTE
        .get_or_init(|| {
            let started = WARM.lock().unwrap_or_else(|e| e.into_inner()).take();
            match started {
                Some(handle) => handle.join().ok().flatten(),
                None => open_compute(),
            }
        })
        .as_ref()
}

/// Palabras de 32 bits de un bloque de parámetros.
#[derive(Default)]
struct Words(Vec<u8>);

impl Words {
    fn uint(&mut self, value: usize) -> Option<()> {
        self.0
            .extend_from_slice(&u32::try_from(value).ok()?.to_le_bytes());
        Some(())
    }

    fn float(&mut self, value: f64) {
        self.0.extend_from_slice(&(value as f32).to_le_bytes());
    }

    fn matrix(&mut self, m: &Matrix) {
        for v in [m.a, m.b, m.c, m.d, m.e, m.f] {
            self.float(v);
        }
    }

    fn pad_to(&mut self, bytes: usize) {
        self.0.resize(bytes, 0);
    }
}

/// Dónde cae cada tabla en el búfer de una malla.
struct MeshLayout {
    shape: CompactShape,
    slab_ep: usize,
    slab_res: usize,
    slab_ovw: usize,
    slab_spans: usize,
    overflows: usize,
    offsets: [usize; 8],
    total: usize,
}

fn align16(n: usize) -> usize {
    n.next_multiple_of(16)
}

impl MeshLayout {
    fn new(compact: &CompactVertices, slabs: &[SlabView]) -> Option<Self> {
        let shape = compact.shape();
        let slab_ep = shape.slab_rows * shape.endpoints_per_row * VERTEX_BYTES;
        let slab_spans = shape.slab_rows * shape.spans_per_row;
        let slab_res = slab_spans * INTERIOR;
        let slab_ovw = slab_spans.div_ceil(64) * 2;
        let overflows: usize = slabs.iter().map(|s| s.overflows.len()).sum();
        let sizes = [
            slabs.len() * slab_ep,
            slabs.len() * slab_res * 2,
            slabs.len() * slab_ovw * 4,
            overflows * 4,
            overflows * OVERFLOW_BYTES,
            65536 * 4,
            65536 * 4,
            768,
        ];
        let mut offsets = [0usize; 8];
        let mut at = 0usize;
        for (offset, size) in offsets.iter_mut().zip(sizes) {
            *offset = at;
            at = align16(at + size);
        }
        let consistent = slabs.len() == shape.rows.div_ceil(shape.slab_rows)
            && slabs.iter().all(|s| {
                s.endpoints.len() == slab_ep
                    && s.residuals.len() == slab_res
                    && s.overflow_bits.len() * 2 == slab_ovw
            });
        consistent.then_some(Self {
            shape,
            slab_ep,
            slab_res,
            slab_ovw,
            slab_spans,
            overflows,
            offsets,
            total: at,
        })
    }

    fn info(&self, out: &mut Words) -> Option<()> {
        let s = &self.shape;
        let [ep, res, bits, keys, raw, x, y, c] = self.offsets;
        for v in [
            s.cols,
            s.rows,
            s.spans_per_row,
            s.endpoints_per_row,
            self.slab_ep,
            self.slab_res,
            self.slab_ovw,
            self.slab_spans,
            self.overflows,
            ep,
            res,
            bits,
            keys,
            raw,
            x,
            y,
            c,
        ] {
            out.uint(v)?;
        }
        Some(())
    }
}

/// Separa de `rest` los primeros `len` bytes.
fn take<'a>(rest: &mut &'a mut [u8], len: usize) -> &'a mut [u8] {
    let (head, tail) = std::mem::take(rest).split_at_mut(len);
    *rest = tail;
    head
}

fn copy_u16(dst: &mut [u8], src: &[u16]) {
    for (d, s) in dst.as_chunks_mut::<2>().0.iter_mut().zip(src) {
        *d = s.to_le_bytes();
    }
}

fn copy_f32(dst: &mut [u8], src: &[f32]) {
    for (d, s) in dst.as_chunks_mut::<4>().0.iter_mut().zip(src) {
        *d = s.to_le_bytes();
    }
}

/// Escribe en `blob` el almacén compacto, las losas repartidas entre hilos.
fn fill_mesh(blob: &mut [u8], layout: &MeshLayout, compact: &CompactVertices, slabs: &[SlabView]) {
    let mut rest = blob;
    let mut region = |from: usize, size: usize, at: &mut usize| {
        take(&mut rest, from - *at);
        *at = from + size;
        take(&mut rest, size)
    };
    let n = slabs.len();
    let [ep, res, bits, keys, raw, x, y, c] = layout.offsets;
    let mut at = 0usize;
    let ep = region(ep, n * layout.slab_ep, &mut at);
    let res = region(res, n * layout.slab_res * 2, &mut at);
    let bits = region(bits, n * layout.slab_ovw * 4, &mut at);
    let keys = region(keys, layout.overflows * 4, &mut at);
    let raw = region(raw, layout.overflows * OVERFLOW_BYTES, &mut at);
    let x = region(x, 65536 * 4, &mut at);
    let y = region(y, 65536 * 4, &mut at);
    let c = region(c, 768, &mut at);
    let jobs: Vec<Mutex<_>> = ep
        .chunks_mut(layout.slab_ep)
        .zip(res.chunks_mut(layout.slab_res * 2))
        .zip(bits.chunks_mut(layout.slab_ovw * 4))
        .zip(slabs)
        .map(Mutex::new)
        .collect();
    pool::parallel_chunks(jobs.len(), 1, |_, range| {
        for index in range {
            let mut job = jobs[index].lock().unwrap();
            let (((ep, res), bits), slab) = &mut *job;
            ep.copy_from_slice(slab.endpoints);
            copy_u16(res, slab.residuals);
            for (d, w) in bits
                .as_chunks_mut::<8>()
                .0
                .iter_mut()
                .zip(slab.overflow_bits)
            {
                *d = w.to_le_bytes();
            }
        }
    });
    let (mut keys, mut raw) = (
        keys.as_chunks_mut::<4>().0.iter_mut(),
        raw.as_chunks_mut::<OVERFLOW_BYTES>().0.iter_mut(),
    );
    for (index, slab) in slabs.iter().enumerate() {
        for (key, bytes) in slab.overflows {
            let global = (index * layout.slab_spans) as u32 + key;
            if let (Some(k), Some(r)) = (keys.next(), raw.next()) {
                *k = global.to_le_bytes();
                *r = *bytes;
            }
        }
    }
    let tables = compact.tables();
    copy_f32(x, &tables.x[..]);
    copy_f32(y, &tables.y[..]);
    c[..256].copy_from_slice(&tables.r);
    c[256..512].copy_from_slice(&tables.g);
    c[512..768].copy_from_slice(&tables.b);
}

/// Patrón R2 (no alineado) de las muestras de cada píxel.
fn sample_offsets(count: usize) -> Vec<u8> {
    const PLASTIC: f64 = 1.324_717_957_244_746;
    let mut out = Vec::with_capacity(count * 8);
    for i in 0..count {
        let f = (i + 1) as f64;
        for alpha in [1.0 / PLASTIC, 1.0 / (PLASTIC * PLASTIC)] {
            out.extend_from_slice(&((0.5 + f * alpha).fract() as f32).to_le_bytes());
        }
    }
    out
}

/// Una malla distinta y las matrices con que se usa.
struct GpuMesh<'a> {
    compact: &'a CompactVertices,
    slabs: Vec<SlabView<'a>>,
    layout: MeshLayout,
}

fn matrix_is_tame(m: &Matrix) -> bool {
    [m.a, m.b, m.c, m.d, m.e, m.f]
        .iter()
        .all(|v| v.is_finite() && v.abs() < 1e6)
}

/// Cuántas celdas de la malla caben en un píxel, a ojo con una rejilla de
/// vértices: con muchas el refinado de la CPU pide más muestras que la GPU.
fn dense(compact: &CompactVertices, spec: &GeomSpec) -> bool {
    let (cols, rows) = (spec.cols, spec.rows);
    let (mut lo, mut hi) = ([f64::MAX; 2], [f64::MIN; 2]);
    for i in 0..9 {
        for j in 0..9 {
            let v = compact.get_rc((rows - 1) * i / 8, (cols - 1) * j / 8);
            let p = spec
                .device
                .apply(crate::geom::Point::new(f64::from(v.x), f64::from(v.y)));
            for (axis, value) in [p.x, p.y].into_iter().enumerate() {
                lo[axis] = lo[axis].min(value);
                hi[axis] = hi[axis].max(value);
            }
        }
    }
    let cells = (cols - 1) as f64 * (rows - 1) as f64;
    let projected = ((hi[0] - lo[0]) * (hi[1] - lo[1]) / cells).sqrt();
    projected.is_nan() || projected <= 1.0 / 3.0
}

/// Programa plano de la página, si la GPU sabe evaluarlo.
fn gpu_program(program: &CompiledProgram) -> Option<&[CShade]> {
    let flat = simple_flat(program)?;
    (flat.len() <= MAX_SHADES).then_some(flat)
}

fn mesh_of<'a>(scene: &'a Scene, spec: &GeomSpec) -> Option<&'a CompactVertices> {
    let shading = scene.shadings.get(spec.shading.index())?;
    match &shading.kind {
        ShadingKind::LatticeMesh {
            vertices: MeshVertices::Compact(compact),
            ..
        } => Some(compact),
        _ => None,
    }
}

/// Las mallas distintas de la página y, por cada geometría, la suya.
fn collect_meshes<'a>(
    scene: &'a Scene,
    geoms: &[GeomSpec],
) -> Option<(Vec<GpuMesh<'a>>, Vec<usize>)> {
    let mut meshes: Vec<GpuMesh> = Vec::new();
    let mut of_geom = Vec::with_capacity(geoms.len());
    for spec in geoms {
        let compact = mesh_of(scene, spec)?;
        let triangles = 2 * (spec.cols - 1) * (spec.rows - 1);
        if triangles < MIN_TRIANGLES || triangles >= u32::MAX as usize - 1 {
            return None;
        }
        if !(matrix_is_tame(&spec.device) && matrix_is_tame(&spec.inv_device))
            || dense(compact, spec)
        {
            return None;
        }
        let index = match meshes.iter().position(|m| std::ptr::eq(m.compact, compact)) {
            Some(index) => index,
            None => {
                let slabs = compact.slab_views();
                let layout = MeshLayout::new(compact, &slabs)?;
                meshes.push(GpuMesh {
                    compact,
                    slabs,
                    layout,
                });
                meshes.len() - 1
            }
        };
        of_geom.push(index);
    }
    (meshes.len() <= MAX_MESHES && geoms.len() <= MAX_MESHES).then_some((meshes, of_geom))
}

/// Mayor valor absoluto de una tabla de coordenadas.
fn table_extent(table: &[f32]) -> f64 {
    table.iter().fold(0.0f64, |m, v| m.max(f64::from(v.abs())))
}

/// Con los valores de las tablas y las matrices, ¿caben las posiciones de
/// dispositivo en `f32` con margen? Así la GPU no maneja infinitos ni NaN.
fn positions_are_tame(meshes: &[GpuMesh], geoms: &[GeomSpec], of_geom: &[usize]) -> bool {
    geoms.iter().zip(of_geom).all(|(spec, &mesh)| {
        let tables = meshes[mesh].compact.tables();
        let (x, y) = (table_extent(&tables.x[..]), table_extent(&tables.y[..]));
        let m = &spec.device;
        (m.a.abs() * x + m.c.abs() * y + m.e.abs()) < 1e7
            && (m.b.abs() * x + m.d.abs() * y + m.f.abs()) < 1e7
    })
}

fn shade_words(
    shades: &[CShade],
    geoms: &[GeomSpec],
    meshes: &[GpuMesh],
    of_geom: &[usize],
    size: (usize, usize),
) -> Option<Vec<u8>> {
    let mut w = Words::default();
    for v in [size.0, size.1, SAMPLES, shades.len()] {
        w.uint(v)?;
    }
    for slot in 0..MAX_MESHES {
        match meshes.get(slot) {
            Some(mesh) => mesh.layout.info(&mut w)?,
            None => (0..MESH_WORDS).try_for_each(|_| w.uint(0))?,
        }
    }
    for slot in 0..MAX_MESHES {
        match geoms.get(slot) {
            Some(spec) => geom_words(&mut w, of_geom[slot], spec)?,
            None => (0..GEOM_WORDS).try_for_each(|_| w.uint(0))?,
        }
    }
    for shade in shades {
        shade_info(&mut w, shade)?;
    }
    w.pad_to(
        4 * (4 + MAX_MESHES * MESH_WORDS + MAX_MESHES * GEOM_WORDS + MAX_SHADES * SHADE_WORDS),
    );
    Some(w.0)
}

fn geom_words(w: &mut Words, mesh: usize, spec: &GeomSpec) -> Option<()> {
    w.uint(mesh)?;
    w.matrix(&spec.device);
    Some(())
}

fn shade_info(w: &mut Words, shade: &CShade) -> Option<()> {
    w.uint(shade.geom)?;
    w.float(f64::from(shade.alpha));
    w.uint(shade.blend as usize)?;
    let single = shade.mask.as_ref().and_then(|m| m.single.as_ref());
    w.uint(usize::from(single.is_some()))?;
    w.uint(single.map_or(0, |s| s.geom))?;
    w.float(single.map_or(0.0, |s| f64::from(s.alpha)));
    let node = shade.mask.as_ref().map(|m| &m.node);
    let bbox = node.and_then(|n| n.bbox);
    w.uint(usize::from(bbox.is_some()))?;
    let rect = bbox.unwrap_or(crate::geom::Rect::new(0.0, 0.0, 0.0, 0.0));
    for v in [rect.x0(), rect.y0(), rect.x1(), rect.y1()] {
        w.float(v);
    }
    w.matrix(&node.map_or(Matrix::identity(), |n| n.inv_device));
    Some(())
}

/// Búferes de una página en la GPU.
struct Resources {
    meshes: Vec<Buffer>,
    visibility: Buffer,
    flags: Buffer,
    out: Buffer,
    stride: usize,
}

fn allocate(
    gpu: &Compute,
    meshes: &[GpuMesh],
    geoms: usize,
    size: (usize, usize),
) -> Option<Resources> {
    let stride = (size.0 * size.1 * SAMPLES * 4).next_multiple_of(256);
    if stride * geoms > MAX_VISIBILITY_BYTES {
        return None;
    }
    let mut buffers = Vec::with_capacity(meshes.len());
    for mesh in meshes {
        buffers.push(gpu.buffer(mesh.layout.total, true)?);
    }
    Some(Resources {
        meshes: buffers,
        visibility: gpu.buffer(stride * geoms, false)?,
        flags: gpu.buffer(16, true)?,
        out: gpu.buffer(size.0 * size.1 * 3, true)?,
        stride,
    })
}

fn upload(resources: &mut Resources, meshes: &[GpuMesh]) {
    for (buffer, mesh) in resources.meshes.iter_mut().zip(meshes) {
        fill_mesh(buffer.bytes_mut(), &mesh.layout, mesh.compact, &mesh.slabs);
    }
    resources.flags.bytes_mut().fill(0);
}

fn raster_words(mesh: &GpuMesh, spec: &GeomSpec, size: (usize, usize)) -> Option<Vec<u8>> {
    let mut w = Words::default();
    mesh.layout.info(&mut w)?;
    geom_words(&mut w, 0, spec)?;
    for v in [size.0, size.1, SAMPLES] {
        w.uint(v)?;
    }
    Some(w.0)
}

/// Una página de mallas en la GPU. `None` si no es de las que sabe dibujar o
/// Metal falla; entonces dibuja la CPU. Suma sus tiempos en `times`.
pub(super) fn render(
    scene: &Scene,
    view: &View,
    program: &CompiledProgram,
    geoms: &[GeomSpec],
    times: &mut MeshTimings,
) -> Option<Image> {
    if !enabled() {
        return None;
    }
    let shades = gpu_program(program).or_else(|| None)?;
    if std::env::var_os("TESEO_GPU_DEBUG").is_some() {
        for g in geoms {
            eprintln!("geom {}x{}", g.cols, g.rows);
        }
    }
    let (meshes, of_geom) = collect_meshes(scene, geoms).or_else(|| None)?;
    if !positions_are_tame(&meshes, geoms, &of_geom) {
        return None;
    }
    let size = (view.width as usize, view.height as usize);
    let start = Instant::now();
    let gpu = compute().or_else(|| None)?;
    let mut resources = allocate(gpu, &meshes, geoms.len(), size).or_else(|| None)?;
    upload(&mut resources, &meshes);
    times.transform += start.elapsed().as_secs_f64();
    let offsets = sample_offsets(SAMPLES);
    let shade = shade_words(shades, geoms, &meshes, &of_geom, size).or_else(|| None)?;
    let raster: Vec<Vec<u8>> = geoms
        .iter()
        .zip(&of_geom)
        .map(|(spec, &mesh)| raster_words(&meshes[mesh], spec, size))
        .collect::<Option<_>>()?;
    let start = Instant::now();
    if !run_raster(gpu, &resources, &meshes, &of_geom, &raster, &offsets) {
        return None;
    }
    times.visibility += start.elapsed().as_secs_f64();
    if resources.flags.bytes_mut()[0] != 0 {
        return None;
    }
    #[cfg(test)]
    if FORCE_FAILURE.with(std::cell::Cell::get) {
        return None;
    }
    let start = Instant::now();
    if !run_shade(gpu, &resources, geoms.len(), size, &shade, &offsets) {
        return None;
    }
    times.compose += start.elapsed().as_secs_f64();
    let rgb = resources.out.bytes_mut().to_vec();
    Some(Image {
        width: view.width,
        height: view.height,
        rgb,
    })
}

fn run_raster(
    gpu: &Compute,
    r: &Resources,
    meshes: &[GpuMesh],
    of_geom: &[usize],
    params: &[Vec<u8>],
    offsets: &[u8],
) -> bool {
    let geoms = of_geom.len();
    let clear = [(&r.visibility, 0usize)];
    let mut list = vec![Dispatch {
        kernel: FILL,
        buffers: &clear,
        constants: &[],
        threads: r.stride * geoms / 4,
    }];
    let buffers: Vec<[(&Buffer, usize); 3]> = (0..geoms)
        .map(|g| {
            [
                (&r.meshes[of_geom[g]], 0),
                (&r.visibility, g * r.stride),
                (&r.flags, 0),
            ]
        })
        .collect();
    let constants: Vec<[(usize, &[u8]); 2]> =
        params.iter().map(|p| [(3, &p[..]), (4, offsets)]).collect();
    for g in 0..geoms {
        let shape = meshes[of_geom[g]].layout.shape;
        let strips = (shape.cols - 1).div_ceil(8);
        list.push(Dispatch {
            kernel: RASTER,
            buffers: &buffers[g],
            constants: &constants[g],
            threads: (shape.rows - 1) * strips,
        });
    }
    gpu.run(&list)
}

fn run_shade(
    gpu: &Compute,
    r: &Resources,
    geoms: usize,
    size: (usize, usize),
    params: &[u8],
    offsets: &[u8],
) -> bool {
    let mut buffers: Vec<(&Buffer, usize)> = Vec::with_capacity(9);
    for slot in 0..MAX_MESHES {
        buffers.push((&r.meshes[slot.min(r.meshes.len() - 1)], 0));
    }
    for slot in 0..MAX_MESHES {
        let g = if slot < geoms { slot } else { 0 };
        buffers.push((&r.visibility, g * r.stride));
    }
    buffers.push((&r.out, 0));
    let constants = [(9, params), (10, offsets)];
    gpu.run(&[Dispatch {
        kernel: SHADE,
        buffers: &buffers,
        constants: &constants,
        threads: size.0 * size.1,
    }])
}
