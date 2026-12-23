//! Evaluación por lotes de un `Compiled`: bloques vectoriales de `BLOCK`
//! carriles, compactación de puntos que terminan un bucle y recálculo con
//! `Function::eval` de los puntos dudosos.

use crate::function::Function;

use super::compile::{Compiled, CycleInfo, IrOp, LoopBody, Operand, OuterOp, Ty};
use super::iterate;
use super::kernels::{self, ArrBool, ArrF64, ArrI32, BLOCK, Dst, Src};
use super::trap::{self, TrapPlan};

/// Puntos que se procesan de una vez en el programa exterior.
const CHUNK: usize = 512;
/// Con un bucle caro, más: los pocos puntos que dan todas las vueltas se
/// juntan y llenan los carriles en vez de correr casi solos en cada trozo.
const COSTLY_CHUNK: usize = 4096;
/// Memoria de las variables exteriores de un trozo, por hilo.
const CHUNK_BYTES: usize = 8 << 20;

/// Puntos por trozo para que `variables × puntos × 8` quepa en `CHUNK_BYTES`,
/// en bloques enteros. Cero si no cabe ni un bloque: el programa se evalúa
/// punto a punto.
pub(super) fn chunk_len(compiled: &Compiled) -> usize {
    let wanted = if compiled.is_costly() {
        COSTLY_CHUNK
    } else {
        CHUNK
    };
    let fits = CHUNK_BYTES / (compiled.vars.len().max(1) * 8);
    wanted.min(fits / BLOCK * BLOCK)
}

/// Máscara vacía compartida.
static NO_FLAGS: ArrBool = [false; BLOCK];

#[derive(Clone)]
enum LaneBuf {
    I32(Box<ArrI32>),
    F64(Box<ArrF64>),
    Bool(Box<ArrBool>),
}

impl LaneBuf {
    fn new_zero(ty: Ty) -> Self {
        match ty {
            Ty::Int => LaneBuf::I32(Box::new([0; BLOCK])),
            Ty::Real | Ty::Num => LaneBuf::F64(Box::new([0.0; BLOCK])),
            Ty::Bool => LaneBuf::Bool(Box::new([false; BLOCK])),
        }
    }

    fn as_src(&self) -> Src<'_> {
        match self {
            LaneBuf::I32(a) => Src::I32(a),
            LaneBuf::F64(a) => Src::F64(a),
            LaneBuf::Bool(a) => Src::Bool(a),
        }
    }

    fn as_dst(&mut self) -> Dst<'_> {
        match self {
            LaneBuf::I32(a) => Dst::I32(a),
            LaneBuf::F64(a) => Dst::F64(a),
            LaneBuf::Bool(a) => Dst::Bool(a),
        }
    }

    fn as_bool_arr(&self) -> &ArrBool {
        match self {
            LaneBuf::Bool(a) => a,
            _ => unreachable!("se esperaba un booleano"),
        }
    }

    fn fill_i32(&mut self, v: i32) {
        if let LaneBuf::I32(a) = self {
            **a = [v; BLOCK];
        }
    }

    fn fill_f64(&mut self, v: f64) {
        if let LaneBuf::F64(a) = self {
            **a = [v; BLOCK];
        }
    }

    fn fill_bool(&mut self, v: bool) {
        if let LaneBuf::Bool(a) = self {
            **a = [v; BLOCK];
        }
    }

    fn copy_lanes_from(&mut self, other: &LaneBuf) {
        match (self, other) {
            (LaneBuf::I32(a), LaneBuf::I32(b)) => **a = **b,
            (LaneBuf::F64(a), LaneBuf::F64(b)) => **a = **b,
            (LaneBuf::Bool(a), LaneBuf::Bool(b)) => **a = **b,
            _ => unreachable!("tipos incoherentes al copiar carriles"),
        }
    }

    fn copy_lanes_masked(&mut self, other: &LaneBuf, mask: &ArrBool) {
        match (self, other) {
            (LaneBuf::I32(a), LaneBuf::I32(b)) => {
                for i in 0..BLOCK {
                    a[i] = if mask[i] { b[i] } else { a[i] };
                }
            }
            (LaneBuf::F64(a), LaneBuf::F64(b)) => {
                for i in 0..BLOCK {
                    a[i] = if mask[i] { b[i] } else { a[i] };
                }
            }
            (LaneBuf::Bool(a), LaneBuf::Bool(b)) => {
                for i in 0..BLOCK {
                    a[i] = if mask[i] { b[i] } else { a[i] };
                }
            }
            _ => unreachable!("tipos incoherentes al copiar carriles"),
        }
    }

    fn copy_lane_from_buf(&mut self, lane: usize, other: &LaneBuf, other_lane: usize) {
        match (self, other) {
            (LaneBuf::I32(a), LaneBuf::I32(b)) => a[lane] = b[other_lane],
            (LaneBuf::F64(a), LaneBuf::F64(b)) => a[lane] = b[other_lane],
            (LaneBuf::Bool(a), LaneBuf::Bool(b)) => a[lane] = b[other_lane],
            _ => unreachable!("tipos incoherentes al copiar un carril"),
        }
    }

    fn int_lane(&self, lane: usize) -> i32 {
        match self {
            LaneBuf::I32(a) => a[lane],
            _ => unreachable!("se esperaba un entero"),
        }
    }

    fn set_int_lane(&mut self, lane: usize, v: i32) {
        if let LaneBuf::I32(a) = self {
            a[lane] = v;
        }
    }
}

enum ChunkBuf {
    I32(Vec<ArrI32>),
    F64(Vec<ArrF64>),
    Bool(Vec<ArrBool>),
}

impl ChunkBuf {
    fn new_zero(ty: Ty, blocks: usize) -> Self {
        match ty {
            Ty::Int => ChunkBuf::I32(vec![[0; BLOCK]; blocks]),
            Ty::Real | Ty::Num => ChunkBuf::F64(vec![[0.0; BLOCK]; blocks]),
            Ty::Bool => ChunkBuf::Bool(vec![[false; BLOCK]; blocks]),
        }
    }

    fn block_src(&self, b: usize) -> Src<'_> {
        match self {
            ChunkBuf::I32(v) => Src::I32(&v[b]),
            ChunkBuf::F64(v) => Src::F64(&v[b]),
            ChunkBuf::Bool(v) => Src::Bool(&v[b]),
        }
    }

    fn block_dst(&mut self, b: usize) -> Dst<'_> {
        match self {
            ChunkBuf::I32(v) => Dst::I32(&mut v[b]),
            ChunkBuf::F64(v) => Dst::F64(&mut v[b]),
            ChunkBuf::Bool(v) => Dst::Bool(&mut v[b]),
        }
    }

    fn block_bool(&self, b: usize) -> &ArrBool {
        match self {
            ChunkBuf::Bool(v) => &v[b],
            _ => unreachable!("se esperaba un booleano"),
        }
    }

    fn fill_block_const(&mut self, b: usize, op: &IrOp) {
        match (self, op) {
            (ChunkBuf::I32(v), IrOp::ConstInt(c)) => v[b] = [*c; BLOCK],
            (ChunkBuf::F64(v), IrOp::ConstReal(c)) => v[b] = [*c; BLOCK],
            (ChunkBuf::Bool(v), IrOp::ConstBool(c)) => v[b] = [*c; BLOCK],
            _ => unreachable!("constante con tipo incoherente"),
        }
    }

    fn set_i32(&mut self, blk: usize, lane: usize, v: i32) {
        match self {
            ChunkBuf::I32(blocks) => blocks[blk][lane] = v,
            _ => unreachable!("se esperaba un entero"),
        }
    }

    fn set_f64(&mut self, blk: usize, lane: usize, v: f64) {
        match self {
            ChunkBuf::F64(blocks) => blocks[blk][lane] = v,
            _ => unreachable!("se esperaba un real"),
        }
    }

    fn value_f64(&self, blk: usize, lane: usize) -> f64 {
        match self {
            ChunkBuf::F64(blocks) => blocks[blk][lane],
            ChunkBuf::I32(blocks) => blocks[blk][lane] as f64,
            ChunkBuf::Bool(_) => unreachable!("salida booleana"),
        }
    }

    fn copy_lane_to_buf(&self, blk: usize, src_lane: usize, dst: &mut LaneBuf, dst_lane: usize) {
        match (self, dst) {
            (ChunkBuf::I32(blocks), LaneBuf::I32(out)) => out[dst_lane] = blocks[blk][src_lane],
            (ChunkBuf::F64(blocks), LaneBuf::F64(out)) => out[dst_lane] = blocks[blk][src_lane],
            (ChunkBuf::Bool(blocks), LaneBuf::Bool(out)) => out[dst_lane] = blocks[blk][src_lane],
            _ => unreachable!("tipos incoherentes al leer un punto"),
        }
    }

    fn write_lane_from_buf(&mut self, blk: usize, dst_lane: usize, src: &LaneBuf, src_lane: usize) {
        match (self, src) {
            (ChunkBuf::I32(blocks), LaneBuf::I32(a)) => blocks[blk][dst_lane] = a[src_lane],
            (ChunkBuf::F64(blocks), LaneBuf::F64(a)) => blocks[blk][dst_lane] = a[src_lane],
            (ChunkBuf::Bool(blocks), LaneBuf::Bool(a)) => blocks[blk][dst_lane] = a[src_lane],
            _ => unreachable!("tipos incoherentes al escribir un punto"),
        }
    }
}

/// Convierte un resultado escalar a la forma pública `[f32; 3]`.
pub(crate) fn scalar_point(
    function: &Function,
    input: &[f64],
    scratch: &mut [f64],
) -> Option<[f32; 3]> {
    if function.eval(input, scratch).is_err() {
        return None;
    }
    let mut out = [0.0f32; 3];
    let n = function.outputs().min(3);
    for i in 0..n {
        out[i] = scratch[i] as f32;
    }
    Some(out)
}

/// Evalúa el programa compilado sobre `flat` (stride `compiled.inputs`).
pub(crate) fn eval_compiled(
    compiled: &Compiled,
    function: &Function,
    flat: &[f64],
    out: &mut [Option<[f32; 3]>],
    fast_trig: bool,
) {
    let inputs = compiled.inputs;
    let n = out.len();
    debug_assert!(flat.len() >= n * inputs);
    let mut scratch = vec![0.0f64; function.outputs()];
    let chunk = chunk_len(compiled);
    if chunk == 0 {
        for (input, slot) in flat.chunks_exact(inputs).zip(out) {
            *slot = scalar_point(function, input, &mut scratch);
        }
        return;
    }
    for chunk_start in (0..n).step_by(chunk) {
        let m = (n - chunk_start).min(chunk);
        let nb = m.div_ceil(BLOCK);
        eval_chunk(
            compiled,
            function,
            &flat[chunk_start * inputs..(chunk_start + m) * inputs],
            m,
            nb,
            &mut out[chunk_start..chunk_start + m],
            &mut scratch,
            fast_trig,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn eval_chunk(
    compiled: &Compiled,
    function: &Function,
    flat: &[f64],
    m: usize,
    nb: usize,
    out: &mut [Option<[f32; 3]>],
    scratch: &mut [f64],
    fast_trig: bool,
) {
    let inputs = compiled.inputs;
    let outputs = compiled.outputs;
    let mut values: Vec<ChunkBuf> = compiled
        .vars
        .iter()
        .map(|&ty| ChunkBuf::new_zero(ty, nb))
        .collect();
    let mut fallback: Vec<ArrBool> = vec![[false; BLOCK]; nb];
    // Los carriles de relleno del último bloque quedan fuera.
    let pad_end = nb * BLOCK;
    for k in m..pad_end {
        fallback[k / BLOCK][k % BLOCK] = true;
    }
    // Entradas: NaN da error y se recalcula; el resto se recorta al dominio.
    for i in 0..inputs {
        let (lo, hi) = compiled.domain[i];
        for k in 0..m {
            let raw = flat[k * inputs + i];
            let blk = k / BLOCK;
            let lane = k % BLOCK;
            if raw.is_nan() {
                fallback[blk][lane] = true;
                values[i].set_f64(blk, lane, lo);
            } else {
                let mut v = raw;
                if v < lo {
                    v = lo;
                } else if v > hi {
                    v = hi;
                }
                values[i].set_f64(blk, lane, v);
            }
        }
    }

    for op in &compiled.ops {
        match op {
            OuterOp::Node { dest, op, guard } => {
                let dest_usize = *dest as usize;
                let (prefix, rest) = values.split_at_mut(dest_usize);
                let is_const = matches!(
                    op,
                    IrOp::ConstInt(_) | IrOp::ConstReal(_) | IrOp::ConstBool(_)
                );
                if is_const {
                    for b in 0..nb {
                        rest[0].fill_block_const(b, op);
                    }
                    continue;
                }
                for (b, bad_slot) in fallback.iter_mut().enumerate() {
                    let bad: &mut ArrBool = bad_slot;
                    let guard_arr = guard.map(|g| {
                        let var = outer_var(g);
                        prefix[var as usize].block_bool(b)
                    });
                    let num = compiled.vars[dest_usize] == Ty::Num;
                    match op {
                        IrOp::Unary(o, a) => {
                            let av = outer_var(*a);
                            let src = prefix[av as usize].block_src(b);
                            let dst = rest[0].block_dst(b);
                            if fast_trig
                                && matches!(o, crate::function::Op::Sin | crate::function::Op::Cos)
                            {
                                kernels::trig_fast(
                                    *o == crate::function::Op::Sin,
                                    src,
                                    dst,
                                    Some(&mut *bad),
                                    guard_arr,
                                );
                            } else if num && matches!(o, crate::function::Op::Neg) {
                                kernels::unary::<true>(*o, src, dst, Some(&mut *bad), guard_arr);
                            } else {
                                kernels::unary::<false>(*o, src, dst, Some(&mut *bad), guard_arr);
                            }
                        }
                        IrOp::Binary(o, a, bv) => {
                            let av = outer_var(*a);
                            let bvar = outer_var(*bv);
                            let sa = prefix[av as usize].block_src(b);
                            let sb = prefix[bvar as usize].block_src(b);
                            let dst = rest[0].block_dst(b);
                            let square = matches!(o, crate::function::Op::Mul) && a == bv;
                            let risk = num && !square;
                            if risk {
                                kernels::binary::<true>(
                                    *o,
                                    sa,
                                    sb,
                                    dst,
                                    Some(&mut *bad),
                                    guard_arr,
                                );
                            } else {
                                kernels::binary::<false>(
                                    *o,
                                    sa,
                                    sb,
                                    dst,
                                    Some(&mut *bad),
                                    guard_arr,
                                );
                            }
                        }
                        IrOp::Fused {
                            outer,
                            inner,
                            inner_a,
                            inner_b,
                            other,
                            inner_left,
                        } => {
                            let ia = outer_var(*inner_a);
                            let ib = outer_var(*inner_b);
                            let ot = outer_var(*other);
                            let sa = prefix[ia as usize].block_src(b);
                            let sb = prefix[ib as usize].block_src(b);
                            let so = prefix[ot as usize].block_src(b);
                            let dst = rest[0].block_dst(b);
                            let risk = num
                                && (matches!(*outer, crate::function::Op::Mul)
                                    || matches!(*inner, crate::function::Op::Mul));
                            if risk {
                                kernels::fused::<true>(
                                    *outer,
                                    *inner,
                                    sa,
                                    sb,
                                    so,
                                    *inner_left,
                                    dst,
                                    Some(&mut *bad),
                                    guard_arr,
                                );
                            } else {
                                kernels::fused::<false>(
                                    *outer,
                                    *inner,
                                    sa,
                                    sb,
                                    so,
                                    *inner_left,
                                    dst,
                                    Some(&mut *bad),
                                    guard_arr,
                                );
                            }
                        }
                        IrOp::Fused3 {
                            outer,
                            mid,
                            inner,
                            x,
                            y,
                            mid_other,
                            outer_other,
                        } => {
                            let xv = outer_var(*x);
                            let yv = outer_var(*y);
                            let zv = outer_var(*mid_other);
                            let wv = outer_var(*outer_other);
                            let sx = prefix[xv as usize].block_src(b);
                            let sy = prefix[yv as usize].block_src(b);
                            let sz = prefix[zv as usize].block_src(b);
                            let sw = prefix[wv as usize].block_src(b);
                            let dst = rest[0].block_dst(b);
                            let risk = num
                                && (matches!(*outer, crate::function::Op::Mul)
                                    || matches!(*mid, crate::function::Op::Mul)
                                    || matches!(*inner, crate::function::Op::Mul));
                            if risk {
                                kernels::fused3::<true>(
                                    *outer,
                                    *mid,
                                    *inner,
                                    sx,
                                    sy,
                                    sz,
                                    sw,
                                    dst,
                                    Some(&mut *bad),
                                    guard_arr,
                                );
                            } else {
                                kernels::fused3::<false>(
                                    *outer,
                                    *mid,
                                    *inner,
                                    sx,
                                    sy,
                                    sz,
                                    sw,
                                    dst,
                                    Some(&mut *bad),
                                    guard_arr,
                                );
                            }
                        }
                        IrOp::Select {
                            cond,
                            then_v,
                            else_v,
                        } => {
                            let cv = outer_var(*cond);
                            let tv = outer_var(*then_v);
                            let ev = outer_var(*else_v);
                            let sc = prefix[cv as usize].block_src(b);
                            let st = prefix[tv as usize].block_src(b);
                            let se = prefix[ev as usize].block_src(b);
                            let dst = rest[0].block_dst(b);
                            kernels::select(sc, st, se, dst);
                        }
                        _ => unreachable!(),
                    }
                }
            }
            OuterOp::Loop {
                dest,
                input_vars,
                body,
            } => {
                let dest_usize = *dest as usize;
                let (prefix, rest) = values.split_at_mut(dest_usize);
                let input_refs: Vec<&ChunkBuf> =
                    input_vars.iter().map(|&v| &prefix[v as usize]).collect();
                let body_len = body.input_types.len();
                let outputs_slice = &mut rest[..body_len];
                let allow_interior_shortcut = compiled.mandelbrot.is_some();
                run_loop(
                    body,
                    &input_refs,
                    outputs_slice,
                    nb,
                    m,
                    &mut fallback,
                    allow_interior_shortcut,
                );
            }
            OuterOp::Trapped { .. } => run_trapped_op(op, &mut values, m, &mut fallback),
        }
    }

    // Resultados de los carriles limpios.
    for (k, slot_out) in out.iter_mut().enumerate() {
        let blk = k / BLOCK;
        let lane = k % BLOCK;
        if fallback[blk][lane] {
            *slot_out = None;
            continue;
        }
        let mut ok = true;
        let mut arr = [0.0f32; 3];
        for j in 0..outputs {
            let var = compiled.output_vars[j] as usize;
            let raw = values[var].value_f64(blk, lane);
            if !raw.is_finite() {
                ok = false;
                break;
            }
            let (lo, hi) = compiled.range[j];
            let v = if raw < lo {
                lo
            } else if raw > hi {
                hi
            } else {
                raw
            };
            if j < 3 {
                arr[j] = v as f32;
            }
        }
        if ok {
            *slot_out = Some(arr);
        } else {
            fallback[blk][lane] = true;
            *slot_out = None;
        }
    }
    // Puntos dudosos: se recalcula todo con `eval`.
    for (k, slot_out) in out.iter_mut().enumerate() {
        if fallback[k / BLOCK][k % BLOCK] {
            let inp = &flat[k * inputs..(k + 1) * inputs];
            *slot_out = scalar_point(function, inp, scratch);
        }
    }
}

fn outer_var(op: Operand) -> u32 {
    match op {
        Operand::Node(v) => v,
        Operand::Slot(_) => unreachable!("ranura en el programa exterior"),
    }
}

/// Separa entradas y salidas del tramo con trampa y lo ejecuta.
fn run_trapped_op(op: &OuterOp, values: &mut [ChunkBuf], m: usize, fallback: &mut [ArrBool]) {
    let OuterOp::Trapped {
        dest,
        input_vars,
        plan,
    } = op
    else {
        return;
    };
    let (prefix, rest) = values.split_at_mut(*dest as usize);
    let input_refs: Vec<&ChunkBuf> = input_vars.iter().map(|&v| &prefix[v as usize]).collect();
    run_trapped(plan, &input_refs, &mut rest[..5], m, fallback);
}

/// Lee el estado de cada carril limpio, lo lleva al final y lo escribe en
/// las cinco salidas (`cx cy n zx zy`).
fn run_trapped(
    plan: &TrapPlan,
    inputs: &[&ChunkBuf],
    outputs: &mut [ChunkBuf],
    m: usize,
    fallback: &mut [ArrBool],
) {
    let mut point = 0;
    let mut rejected = Vec::new();
    let skip: Vec<ArrBool> = fallback.to_vec();
    let next = || {
        while point < m {
            let k = point;
            point += 1;
            let (b, l) = (k / BLOCK, k % BLOCK);
            if skip[b][l] {
                continue;
            }
            let state = trap::State {
                cx: inputs[0].value_f64(b, l),
                cy: inputs[1].value_f64(b, l),
                n: inputs[2].value_f64(b, l) as i32,
                zx: inputs[3].value_f64(b, l),
                zy: inputs[4].value_f64(b, l),
            };
            if plan.accepts(&state) {
                return Some((k, state));
            }
            rejected.push(k);
        }
        None
    };
    trap::run(plan, next, |k, s| {
        let (b, l) = (k / BLOCK, k % BLOCK);
        outputs[0].set_f64(b, l, s.cx);
        outputs[1].set_f64(b, l, s.cy);
        outputs[2].set_i32(b, l, s.n);
        outputs[3].set_f64(b, l, s.zx);
        outputs[4].set_f64(b, l, s.zy);
    });
    for k in rejected {
        fallback[k / BLOCK][k % BLOCK] = true;
    }
}

// ---------------------------------------------------------------------------
// Bucles enrollados
// ---------------------------------------------------------------------------

struct LoopRun<'a> {
    body: &'a LoopBody,
    inputs: &'a [&'a ChunkBuf],
    outputs: &'a mut [ChunkBuf],
    fallback: &'a mut [ArrBool],
    m: usize,
    next_point: usize,
    active_count: usize,
    state: Vec<LaneBuf>,
    values: Vec<LaneBuf>,
    active: [bool; BLOCK],
    point: [usize; BLOCK],
    remaining: [u32; BLOCK],
    since: [u32; BLOCK],
    power: [u32; BLOCK],
    accelerated: [bool; BLOCK],
    lane_bad: ArrBool,
    cond_now: ArrBool,
    snapshots: Vec<LaneBuf>,
    cross_slot: bool,
    cross_continue: bool,
    swap_continue: bool,
    swap_ids: Vec<Option<u32>>,
}

impl<'a> LoopRun<'a> {
    fn new(
        body: &'a LoopBody,
        inputs: &'a [&'a ChunkBuf],
        outputs: &'a mut [ChunkBuf],
        fallback: &'a mut [ArrBool],
        m: usize,
    ) -> Self {
        let state: Vec<LaneBuf> = body
            .input_types
            .iter()
            .map(|&ty| LaneBuf::new_zero(ty))
            .collect();
        let mut values: Vec<LaneBuf> = body.nodes.iter().map(|n| LaneBuf::new_zero(n.ty)).collect();
        for (id, node) in body.nodes.iter().enumerate() {
            match &node.op {
                IrOp::ConstInt(v) => values[id].fill_i32(*v),
                IrOp::ConstReal(v) => values[id].fill_f64(*v),
                IrOp::ConstBool(v) => values[id].fill_bool(*v),
                _ => {}
            }
        }
        let snapshots = if let Some(cyc) = &body.cycle {
            cyc.q_slots
                .iter()
                .map(|&slot| LaneBuf::new_zero(body.input_types[slot as usize]))
                .collect()
        } else {
            Vec::new()
        };
        let cross_slot = body
            .outputs
            .iter()
            .enumerate()
            .any(|(s, op)| matches!(op, Operand::Slot(k) if *k as usize != s));
        let cross_continue = body
            .continue_outputs
            .iter()
            .enumerate()
            .any(|(s, op)| matches!(op, Operand::Slot(k) if *k as usize != s));
        let mut swap_ids: Vec<Option<u32>> = vec![None; body.continue_outputs.len()];
        let mut swap_continue = body.fixed_cond.is_some() && !cross_continue;
        if swap_continue {
            let mut seen = vec![false; body.nodes.len()];
            for (s, op) in body.continue_outputs.iter().enumerate() {
                match op {
                    Operand::Slot(k) => {
                        if *k as usize != s {
                            swap_continue = false;
                            break;
                        }
                    }
                    Operand::Node(id) => {
                        let idx = *id as usize;
                        if idx >= body.nodes.len() || seen[idx] {
                            swap_continue = false;
                            break;
                        }
                        if matches!(
                            body.nodes[idx].op,
                            IrOp::ConstInt(_) | IrOp::ConstReal(_) | IrOp::ConstBool(_)
                        ) {
                            swap_continue = false;
                            break;
                        }
                        seen[idx] = true;
                        swap_ids[s] = Some(*id);
                    }
                }
            }
        }
        if !swap_continue {
            swap_ids.clear();
        }
        Self {
            body,
            inputs,
            outputs,
            fallback,
            m,
            next_point: 0,
            active_count: 0,
            state,
            values,
            active: [false; BLOCK],
            point: [0; BLOCK],
            remaining: [0; BLOCK],
            since: [0; BLOCK],
            power: [1; BLOCK],
            accelerated: [false; BLOCK],
            lane_bad: [false; BLOCK],
            cond_now: [false; BLOCK],
            snapshots,
            cross_slot,
            cross_continue,
            swap_continue,
            swap_ids,
        }
    }

    fn read_bool_operand(&self, op: Operand) -> ArrBool {
        match op {
            Operand::Slot(k) => *self.state[k as usize].as_bool_arr(),
            Operand::Node(id) => *self.values[id as usize].as_bool_arr(),
        }
    }

    fn refill_lane(&mut self, lane: usize) {
        loop {
            if self.next_point >= self.m {
                self.active[lane] = false;
                return;
            }
            let pt = self.next_point;
            self.next_point += 1;
            let blk = pt / BLOCK;
            let l = pt % BLOCK;
            if self.fallback[blk][l] {
                continue;
            }
            let d = self.body.input_types.len();
            for s in 0..d {
                self.inputs[s].copy_lane_to_buf(blk, l, &mut self.state[s], lane);
            }
            self.active[lane] = true;
            self.point[lane] = pt;
            self.remaining[lane] = self.body.count;
            self.accelerated[lane] = false;
            self.lane_bad[lane] = false;
            if let Some(cyc) = &self.body.cycle {
                for (qi, &slot) in cyc.q_slots.iter().enumerate() {
                    self.snapshots[qi].copy_lane_from_buf(lane, &self.state[slot as usize], lane);
                }
            }
            self.since[lane] = 0;
            self.power[lane] = 1;
            self.active_count += 1;
            return;
        }
    }

    fn refill_after_finish(&mut self, lane: usize, store_output: bool, use_old: bool) {
        if store_output {
            let pt = self.point[lane];
            let blk = pt / BLOCK;
            let l = pt % BLOCK;
            let d = self.body.input_types.len();
            let outputs = &mut self.outputs;
            let state = &self.state;
            let values = &self.values;
            for s in 0..d {
                if use_old {
                    if let Some(Some(id)) = self.swap_ids.get(s) {
                        outputs[s].write_lane_from_buf(blk, l, &values[*id as usize], lane);
                    } else {
                        outputs[s].write_lane_from_buf(blk, l, &state[s], lane);
                    }
                } else {
                    outputs[s].write_lane_from_buf(blk, l, &state[s], lane);
                }
            }
        }
        self.active[lane] = false;
        self.active_count -= 1;
        self.refill_lane(lane);
    }

    fn start(&mut self) {
        for lane in 0..BLOCK {
            self.refill_lane(lane);
        }
    }

    #[inline(always)]
    fn control_fixed_cycle(
        &mut self,
        lane: usize,
        eq_arr: &ArrBool,
        cyc: &CycleInfo,
        body_bad: &ArrBool,
    ) {
        let accel = self.accelerated[lane];
        if self.lane_bad[lane] {
            let pt = self.point[lane];
            self.fallback[pt / BLOCK][pt % BLOCK] = true;
            self.refill_after_finish(lane, false, false);
            return;
        }
        if !self.cond_now[lane] {
            self.refill_after_finish(lane, true, self.swap_continue);
            return;
        }
        if body_bad[lane] {
            let pt = self.point[lane];
            self.fallback[pt / BLOCK][pt % BLOCK] = true;
            self.refill_after_finish(lane, false, false);
            return;
        }
        if self.remaining[lane] == 0 {
            self.refill_after_finish(lane, true, false);
            return;
        }
        if accel {
            return;
        }
        if eq_arr[lane] {
            let p = self.since[lane];
            let rem = self.remaining[lane];
            if p == 0 {
                return;
            }
            let r = rem % p;
            let skipped = rem - r;
            let mut all_ok = true;
            for c in &cyc.counters {
                let cur = self.state[c.slot as usize].int_lane(lane) as i64;
                let fin = cur + (rem as i64) * (c.delta as i64);
                let pre = cur + (skipped as i64) * (c.delta as i64);
                if fin < i32::MIN as i64
                    || fin > i32::MAX as i64
                    || pre < i32::MIN as i64
                    || pre > i32::MAX as i64
                {
                    all_ok = false;
                    break;
                }
            }
            if !all_ok {
                let pt = self.point[lane];
                self.fallback[pt / BLOCK][pt % BLOCK] = true;
                self.refill_after_finish(lane, false, false);
                return;
            }
            for c in &cyc.counters {
                let cur = self.state[c.slot as usize].int_lane(lane) as i64;
                let pre = cur + (skipped as i64) * (c.delta as i64);
                self.state[c.slot as usize].set_int_lane(lane, pre as i32);
            }
            self.accelerated[lane] = true;
            self.remaining[lane] = r;
            if r == 0 {
                self.refill_after_finish(lane, true, false);
            }
        } else if self.since[lane] == self.power[lane] {
            for (qi, &slot) in cyc.q_slots.iter().enumerate() {
                self.snapshots[qi].copy_lane_from_buf(lane, &self.state[slot as usize], lane);
            }
            self.since[lane] = 0;
            self.power[lane] = self.power[lane].saturating_mul(2);
        }
    }

    #[inline(always)]
    fn control_one(
        &mut self,
        lane: usize,
        fixed: bool,
        eq_q: &Option<ArrBool>,
        cyc: Option<&CycleInfo>,
        body_bad: &ArrBool,
    ) {
        if self.lane_bad[lane] {
            let pt = self.point[lane];
            self.fallback[pt / BLOCK][pt % BLOCK] = true;
            self.refill_after_finish(lane, false, false);
            return;
        }
        if fixed {
            if !self.cond_now[lane] {
                self.refill_after_finish(lane, true, self.swap_continue);
                return;
            }
            if body_bad[lane] {
                let pt = self.point[lane];
                self.fallback[pt / BLOCK][pt % BLOCK] = true;
                self.refill_after_finish(lane, false, false);
                return;
            }
        }
        if self.remaining[lane] == 0 {
            self.refill_after_finish(lane, true, false);
            return;
        }
        if let Some(cyc) = cyc
            && !self.accelerated[lane]
        {
            let equal = eq_q.as_ref().map(|e| e[lane]).unwrap_or(false);
            if equal {
                let p = self.since[lane];
                let rem = self.remaining[lane];
                if p == 0 {
                    return;
                }
                let r = rem % p;
                let skipped = rem - r;
                let mut all_ok = true;
                for c in &cyc.counters {
                    let cur = self.state[c.slot as usize].int_lane(lane) as i64;
                    let fin = cur + (rem as i64) * (c.delta as i64);
                    let pre = cur + (skipped as i64) * (c.delta as i64);
                    if fin < i32::MIN as i64
                        || fin > i32::MAX as i64
                        || pre < i32::MIN as i64
                        || pre > i32::MAX as i64
                    {
                        all_ok = false;
                        break;
                    }
                }
                if !all_ok {
                    let pt = self.point[lane];
                    self.fallback[pt / BLOCK][pt % BLOCK] = true;
                    self.refill_after_finish(lane, false, false);
                    return;
                }
                for c in &cyc.counters {
                    let cur = self.state[c.slot as usize].int_lane(lane) as i64;
                    let pre = cur + (skipped as i64) * (c.delta as i64);
                    self.state[c.slot as usize].set_int_lane(lane, pre as i32);
                }
                self.accelerated[lane] = true;
                self.remaining[lane] = r;
                if r == 0 {
                    self.refill_after_finish(lane, true, false);
                }
            } else if self.since[lane] == self.power[lane] {
                for (qi, &slot) in cyc.q_slots.iter().enumerate() {
                    self.snapshots[qi].copy_lane_from_buf(lane, &self.state[slot as usize], lane);
                }
                self.since[lane] = 0;
                self.power[lane] = self.power[lane].saturating_mul(2);
            }
        }
    }

    fn step(&mut self) {
        let body = self.body;
        self.lane_bad = [false; BLOCK];
        let mut body_bad: ArrBool = [false; BLOCK];
        // Ejecuta los nodos de la plantilla una vez sobre los `BLOCK` carriles.
        {
            let state = &self.state;
            let lane_bad = &mut self.lane_bad;
            let values = &mut self.values;
            for &node_id in &body.exec_nodes {
                let id = node_id as usize;
                let node = &body.nodes[id];
                if matches!(
                    &node.op,
                    IrOp::ConstInt(_) | IrOp::ConstReal(_) | IrOp::ConstBool(_)
                ) {
                    continue;
                }
                let (prefix, rest) = values.split_at_mut(id);
                let dest = &mut rest[0];
                let outer_guarded = body.fixed_cond.is_some() && node.guard == body.fixed_cond;
                let guard_arr = if outer_guarded {
                    None
                } else {
                    node.guard.map(|g| resolve_bool(g, state, prefix))
                };
                let bad = if node.can_error {
                    if outer_guarded {
                        Some(&mut body_bad)
                    } else {
                        Some(&mut *lane_bad)
                    }
                } else {
                    None
                };
                let num = node.ty == Ty::Num;
                match &node.op {
                    IrOp::Unary(o, a) => {
                        let sa = resolve_src(*a, state, prefix);
                        if num && matches!(o, crate::function::Op::Neg) {
                            kernels::unary::<true>(*o, sa, dest.as_dst(), bad, guard_arr);
                        } else {
                            kernels::unary::<false>(*o, sa, dest.as_dst(), bad, guard_arr);
                        }
                    }
                    IrOp::Binary(o, a, b) => {
                        let sa = resolve_src(*a, state, prefix);
                        let sb = resolve_src(*b, state, prefix);
                        let square = matches!(o, crate::function::Op::Mul) && a == b;
                        let risk = num && !square;
                        if risk {
                            kernels::binary::<true>(*o, sa, sb, dest.as_dst(), bad, guard_arr);
                        } else {
                            kernels::binary::<false>(*o, sa, sb, dest.as_dst(), bad, guard_arr);
                        }
                    }
                    IrOp::Fused {
                        outer,
                        inner,
                        inner_a,
                        inner_b,
                        other,
                        inner_left,
                    } => {
                        let sa = resolve_src(*inner_a, state, prefix);
                        let sb = resolve_src(*inner_b, state, prefix);
                        let so = resolve_src(*other, state, prefix);
                        let risk = num
                            && (matches!(*outer, crate::function::Op::Mul)
                                || matches!(*inner, crate::function::Op::Mul));
                        if risk {
                            kernels::fused::<true>(
                                *outer,
                                *inner,
                                sa,
                                sb,
                                so,
                                *inner_left,
                                dest.as_dst(),
                                bad,
                                guard_arr,
                            );
                        } else {
                            kernels::fused::<false>(
                                *outer,
                                *inner,
                                sa,
                                sb,
                                so,
                                *inner_left,
                                dest.as_dst(),
                                bad,
                                guard_arr,
                            );
                        }
                    }
                    IrOp::Fused3 {
                        outer,
                        mid,
                        inner,
                        x,
                        y,
                        mid_other,
                        outer_other,
                    } => {
                        let sx = resolve_src(*x, state, prefix);
                        let sy = resolve_src(*y, state, prefix);
                        let sz = resolve_src(*mid_other, state, prefix);
                        let sw = resolve_src(*outer_other, state, prefix);
                        let risk = num
                            && (matches!(*outer, crate::function::Op::Mul)
                                || matches!(*mid, crate::function::Op::Mul)
                                || matches!(*inner, crate::function::Op::Mul));
                        if risk {
                            kernels::fused3::<true>(
                                *outer,
                                *mid,
                                *inner,
                                sx,
                                sy,
                                sz,
                                sw,
                                dest.as_dst(),
                                bad,
                                guard_arr,
                            );
                        } else {
                            kernels::fused3::<false>(
                                *outer,
                                *mid,
                                *inner,
                                sx,
                                sy,
                                sz,
                                sw,
                                dest.as_dst(),
                                bad,
                                guard_arr,
                            );
                        }
                    }
                    IrOp::Select {
                        cond,
                        then_v,
                        else_v,
                    } => {
                        let sc = resolve_src(*cond, state, prefix);
                        let sa = resolve_src(*then_v, state, prefix);
                        let sb = resolve_src(*else_v, state, prefix);
                        kernels::select(sc, sa, sb, dest.as_dst());
                    }
                    _ => unreachable!(),
                }
            }
        }
        let fixed = body.fixed_cond;
        if let Some(fc) = fixed {
            self.cond_now = self.read_bool_operand(fc);
        }
        // Nuevo estado a partir de las salidas. Con punto fijo sólo se
        // actualizan los carriles que siguen dentro del bucle.
        if fixed.is_some() && self.swap_continue {
            let state = &mut self.state;
            let values = &mut self.values;
            for s in 0..body.continue_outputs.len() {
                if let Operand::Node(id) = body.continue_outputs[s] {
                    std::mem::swap(&mut state[s], &mut values[id as usize]);
                }
            }
        } else if fixed.is_some() {
            let cond = self.cond_now;
            if self.cross_continue {
                let old = self.state.clone();
                let values = &self.values;
                for s in 0..body.continue_outputs.len() {
                    match body.continue_outputs[s] {
                        Operand::Slot(k) => {
                            self.state[s].copy_lanes_masked(&old[k as usize], &cond)
                        }
                        Operand::Node(id) => {
                            self.state[s].copy_lanes_masked(&values[id as usize], &cond)
                        }
                    }
                }
            } else {
                let state = &mut self.state;
                let values = &self.values;
                for s in 0..body.continue_outputs.len() {
                    match body.continue_outputs[s] {
                        Operand::Slot(k) => {
                            debug_assert_eq!(k as usize, s);
                        }
                        Operand::Node(id) => {
                            state[s].copy_lanes_masked(&values[id as usize], &cond);
                        }
                    }
                }
            }
        } else if self.cross_slot {
            let old = self.state.clone();
            for s in 0..body.outputs.len() {
                match body.outputs[s] {
                    Operand::Slot(k) => self.state[s].copy_lanes_from(&old[k as usize]),
                    Operand::Node(id) => self.state[s].copy_lanes_from(&self.values[id as usize]),
                }
            }
        } else {
            for s in 0..body.outputs.len() {
                match body.outputs[s] {
                    Operand::Slot(k) => {
                        debug_assert_eq!(k as usize, s);
                    }
                    Operand::Node(id) => {
                        let src = &self.values[id as usize];
                        self.state[s].copy_lanes_from(src);
                    }
                }
            }
        }
        // Igualdad de la parte periódica con la referencia, vectorizada.
        let eq_q = if let Some(cyc) = &body.cycle {
            let mut eq = [true; BLOCK];
            for (qi, &slot) in cyc.q_slots.iter().enumerate() {
                match (&self.state[slot as usize], &self.snapshots[qi]) {
                    (LaneBuf::F64(a), LaneBuf::F64(b)) => {
                        for i in 0..BLOCK {
                            eq[i] &= a[i].to_bits() == b[i].to_bits();
                        }
                    }
                    (LaneBuf::I32(a), LaneBuf::I32(b)) => {
                        for i in 0..BLOCK {
                            eq[i] &= a[i] == b[i];
                        }
                    }
                    (LaneBuf::Bool(a), LaneBuf::Bool(b)) => {
                        for i in 0..BLOCK {
                            eq[i] &= a[i] == b[i];
                        }
                    }
                    _ => unreachable!("tipos incoherentes en la referencia"),
                }
            }
            Some(eq)
        } else {
            None
        };
        // Control por carril: fin, punto fijo y ciclos exactos.
        for i in 0..BLOCK {
            self.remaining[i] = self.remaining[i].wrapping_sub(1);
            self.since[i] = self.since[i].wrapping_add(1);
        }
        let fixed_present = fixed.is_some();
        let cyc = body.cycle.as_ref();
        if let (true, Some(cyc_info)) = (fixed_present, cyc) {
            let eq_arr = eq_q.as_ref().unwrap_or(&NO_FLAGS);
            let mut special = [false; BLOCK];
            for i in 0..BLOCK {
                special[i] = self.active[i]
                    & (self.lane_bad[i]
                        | !self.cond_now[i]
                        | (self.remaining[i] == 0)
                        | body_bad[i]
                        | (!self.accelerated[i] & (eq_arr[i] | (self.since[i] == self.power[i]))));
            }
            for (lane, &flag) in special.iter().enumerate() {
                if flag {
                    self.control_fixed_cycle(lane, eq_arr, cyc_info, &body_bad);
                }
            }
        } else if self.active_count == BLOCK {
            for lane in 0..BLOCK {
                self.control_one(lane, fixed_present, &eq_q, cyc, &body_bad);
            }
        } else {
            for lane in 0..BLOCK {
                if self.active[lane] {
                    self.control_one(lane, fixed_present, &eq_q, cyc, &body_bad);
                }
            }
        }
    }
}

fn resolve_operand<'a>(op: Operand, state: &'a [LaneBuf], prefix: &'a [LaneBuf]) -> Src<'a> {
    match op {
        Operand::Slot(k) => state[k as usize].as_src(),
        Operand::Node(id) => prefix[id as usize].as_src(),
    }
}

fn resolve_src<'a>(op: Operand, state: &'a [LaneBuf], prefix: &'a [LaneBuf]) -> Src<'a> {
    resolve_operand(op, state, prefix)
}

fn resolve_bool<'a>(op: Operand, state: &'a [LaneBuf], prefix: &'a [LaneBuf]) -> &'a ArrBool {
    match op {
        Operand::Slot(k) => state[k as usize].as_bool_arr(),
        Operand::Node(id) => prefix[id as usize].as_bool_arr(),
    }
}

fn run_loop(
    body: &LoopBody,
    inputs: &[&ChunkBuf],
    outputs: &mut [ChunkBuf],
    _nb: usize,
    m: usize,
    fallback: &mut [ArrBool],
    allow_interior_shortcut: bool,
) {
    if body.mandelbrot
        && run_mandelbrot(body, inputs, outputs, m, fallback, allow_interior_shortcut)
    {
        return;
    }
    if let Some(kernel) = &body.kernel {
        let mut points = ChunkPoints {
            inputs,
            outputs,
            fallback,
            next: 0,
            count: m,
        };
        iterate::run(kernel, body.count, &mut points);
        return;
    }
    let mut run = LoopRun::new(body, inputs, outputs, fallback, m);
    run.start();
    while run.active_count > 0 {
        run.step();
    }
}

/// Los puntos de un trozo, para el núcleo general de iteración.
struct ChunkPoints<'a, 'b> {
    inputs: &'a [&'b ChunkBuf],
    outputs: &'a mut [ChunkBuf],
    fallback: &'a mut [ArrBool],
    next: usize,
    count: usize,
}

impl iterate::Points for ChunkPoints<'_, '_> {
    fn next_point(&mut self) -> Option<usize> {
        while self.next < self.count {
            let k = self.next;
            self.next += 1;
            if !self.fallback[k / BLOCK][k % BLOCK] {
                return Some(k);
            }
        }
        None
    }

    fn load(&self, point: usize, slot: usize) -> f64 {
        let (b, l) = (point / BLOCK, point % BLOCK);
        match self.inputs[slot] {
            ChunkBuf::I32(a) => f64::from(a[b][l]),
            ChunkBuf::F64(a) => a[b][l],
            ChunkBuf::Bool(a) => f64::from_bits(u64::from(a[b][l]).wrapping_neg()),
        }
    }

    fn store(&mut self, point: usize, slot: usize, value: f64) {
        let (b, l) = (point / BLOCK, point % BLOCK);
        match &mut self.outputs[slot] {
            ChunkBuf::I32(a) => a[b][l] = value as i32,
            ChunkBuf::F64(a) => a[b][l] = value,
            ChunkBuf::Bool(a) => a[b][l] = value.to_bits() != 0,
        }
    }

    fn fail(&mut self, point: usize) {
        self.fallback[point / BLOCK][point % BLOCK] = true;
    }
}

fn in_main_components(cr: f64, ci: f64) -> bool {
    let x = cr - 0.25;
    let y2 = ci * ci;
    let q = x * x + y2;
    let cardioid = q * (q + x) + 2.0e-12 < 0.25 * y2;
    let x1 = cr + 1.0;
    let disk = x1 * x1 + y2 + 2.0e-12 < 0.0625;
    cardioid || disk
}

/// Evalúa el bucle de Mandelbrot reconocido, con la misma aritmética y la
/// misma marca de carriles dudosos que la plantilla general.
fn run_mandelbrot(
    body: &LoopBody,
    inputs: &[&ChunkBuf],
    outputs: &mut [ChunkBuf],
    m: usize,
    fallback: &mut [ArrBool],
    allow_interior_shortcut: bool,
) -> bool {
    if inputs.len() != 5 || outputs.len() != 5 {
        return false;
    }
    let (
        ChunkBuf::F64(cr_blocks),
        ChunkBuf::F64(ci_blocks),
        ChunkBuf::I32(n_blocks),
        ChunkBuf::F64(zr_blocks),
        ChunkBuf::F64(zi_blocks),
    ) = (inputs[0], inputs[1], inputs[2], inputs[3], inputs[4])
    else {
        return false;
    };
    let (o0, rest) = outputs.split_at_mut(1);
    let (o1, rest) = rest.split_at_mut(1);
    let (o2, rest) = rest.split_at_mut(1);
    let (o3, o4) = rest.split_at_mut(1);
    let (
        ChunkBuf::F64(out_cr),
        ChunkBuf::F64(out_ci),
        ChunkBuf::I32(out_n),
        ChunkBuf::F64(out_zr),
        ChunkBuf::F64(out_zi),
    ) = (&mut o0[0], &mut o1[0], &mut o2[0], &mut o3[0], &mut o4[0])
    else {
        return false;
    };
    let count = body.count;
    for k in 0..m {
        let blk = k / BLOCK;
        let lane = k % BLOCK;
        if fallback[blk][lane] {
            continue;
        }
        let cr = cr_blocks[blk][lane];
        let ci = ci_blocks[blk][lane];
        let mut n = n_blocks[blk][lane];
        let mut zr = zr_blocks[blk][lane];
        let mut zi = zi_blocks[blk][lane];
        let mut bad = false;
        if allow_interior_shortcut && n == 1 && zr == cr && zi == ci && in_main_components(cr, ci) {
            let Some(final_n) = n.checked_add(count as i32) else {
                fallback[blk][lane] = true;
                continue;
            };
            out_cr[blk][lane] = cr;
            out_ci[blk][lane] = ci;
            out_n[blk][lane] = final_n;
            out_zr[blk][lane] = zr;
            out_zi[blk][lane] = zi;
            continue;
        }
        for _ in 0..count {
            let zr2 = zr * zr;
            let zi2 = zi * zi;
            let sum = zi2 + zr2;
            if !zr2.is_finite() || !zi2.is_finite() || !sum.is_finite() {
                bad = true;
                break;
            }
            if sum >= 4.0 {
                break;
            }
            let iv9 = zr2 - zi2;
            let new_r = iv9 + cr;
            let v0 = zr * zi;
            let v1 = v0 * 2.0;
            let new_i = v1 + ci;
            if !iv9.is_finite()
                || !new_r.is_finite()
                || !v0.is_finite()
                || !v1.is_finite()
                || !new_i.is_finite()
                || new_i == 0.0
            {
                bad = true;
                break;
            }
            let Some(next_n) = n.checked_add(1) else {
                bad = true;
                break;
            };
            zr = new_r;
            zi = new_i;
            n = next_n;
        }
        if bad {
            fallback[blk][lane] = true;
            continue;
        }
        out_cr[blk][lane] = cr;
        out_ci[blk][lane] = ci;
        out_n[blk][lane] = n;
        out_zr[blk][lane] = zr;
        out_zi[blk][lane] = zi;
    }
    true
}
