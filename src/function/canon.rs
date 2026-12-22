//! Forma canónica de una plantilla de tipo 4: se compara lo que se calcula,
//! no cómo está escrito. Dos bloques que hacen la misma cuenta (`2 mul` o
//! `dup add`, `exch sub` o `sub neg`, `lt` o `ge not`, `add` o `exch add`)
//! dan la misma plantilla, nodo a nodo, y así se ve la repetición.
//!
//! Solo hay reescrituras exactas en coma flotante. Aquí nunca circula un NaN:
//! un resultado no finito es un error (`Function::eval`), y el carril que lo
//! produce se recalcula punto a punto. La única que no conserva el signo del
//! cero, `-(b - a) = a - b`, se aplica solo si el programa entero no puede
//! observarlo (sin `atan` y con divisores constantes y no nulos).

use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use crate::function::Op;
use crate::function::batch::compile::{
    FixedMeta, IrNode, IrOp, Operand, Template, Ty, op_can_error,
};

/// Nodos reescritos, con un número de valor estructural por nodo.
#[derive(Default)]
struct Graph {
    nodes: Vec<IrNode>,
    hashes: Vec<u64>,
    buckets: HashMap<u64, Vec<u32>>,
    exact_zero: bool,
    /// Condiciones de los `Select` que se han fundido: ya no las lee nadie,
    /// pero sus errores se tienen que seguir viendo.
    dropped: Vec<Operand>,
}

impl Graph {
    fn hash_of(&self, op: Operand) -> u64 {
        match op {
            Operand::Slot(i) => u64::from(i),
            Operand::Node(id) => self.hashes[id as usize],
        }
    }

    fn node(&self, op: Operand) -> Option<&IrNode> {
        match op {
            Operand::Slot(_) => None,
            Operand::Node(id) => Some(&self.nodes[id as usize]),
        }
    }

    /// Clave de orden de un operando conmutativo: las constantes, a la derecha.
    fn rank(&self, op: Operand) -> (u8, u64) {
        let rank = match self.node(op).map(|n| &n.op) {
            None => 0,
            Some(IrOp::ConstInt(_) | IrOp::ConstReal(_) | IrOp::ConstBool(_)) => 2,
            Some(_) => 1,
        };
        (rank, self.hash_of(op))
    }

    fn structural_hash(&self, op: &IrOp, ty: Ty) -> u64 {
        let mut h = DefaultHasher::new();
        (ty as u8).hash(&mut h);
        std::mem::discriminant(op).hash(&mut h);
        match op {
            IrOp::ConstInt(v) => v.hash(&mut h),
            IrOp::ConstReal(v) => v.to_bits().hash(&mut h),
            IrOp::ConstBool(v) => v.hash(&mut h),
            IrOp::Unary(o, _) | IrOp::Binary(o, _, _) => (*o as u8).hash(&mut h),
            IrOp::Fused { .. } | IrOp::Fused3 { .. } | IrOp::Select { .. } => {}
        }
        for child in children(op) {
            self.hash_of(child).hash(&mut h);
        }
        h.finish()
    }

    /// Añade el nodo o devuelve el que ya calcula lo mismo bajo la misma
    /// guarda (o sin ninguna).
    fn intern(&mut self, op: IrOp, ty: Ty, guard: Option<Operand>) -> Operand {
        let can_error = op_can_error(&op);
        let guard = guard.filter(|_| can_error);
        let hash = self.structural_hash(&op, ty);
        let bucket = self.buckets.entry(hash).or_default();
        let same = bucket.iter().copied().find(|&id| {
            let n = &self.nodes[id as usize];
            n.op == op && n.ty == ty && (n.guard == guard || n.guard.is_none())
        });
        if let Some(id) = same {
            return Operand::Node(id);
        }
        let id = self.nodes.len() as u32;
        bucket.push(id);
        self.nodes.push(IrNode {
            op,
            ty,
            guard,
            can_error,
        });
        self.hashes.push(hash);
        Operand::Node(id)
    }

    /// `-(b - a)` es `a - b`, y `-(b + k)` es `-k - b`, salvo por el signo del
    /// cero.
    fn negation(&mut self, inner: Operand, ty: Ty, guard: Option<Operand>) -> Option<IrOp> {
        let node = self.node(inner)?;
        let exact = self.exact_zero && matches!(ty, Ty::Real | Ty::Num);
        if !(exact && node.ty == ty && node.guard == guard) {
            return None;
        }
        match node.op {
            IrOp::Binary(Op::Sub, b, a) => Some(IrOp::Binary(Op::Sub, a, b)),
            // `b - 1` se compila como `b + (-1)`.
            IrOp::Binary(Op::Add, b, k) => {
                let IrOp::ConstReal(k) = self.node(k)?.op else {
                    return None;
                };
                let negated = self.intern(IrOp::ConstReal(-k), Ty::Real, None);
                Some(IrOp::Binary(Op::Sub, negated, b))
            }
            _ => None,
        }
    }

    /// `not` de una comparación es la comparación contraria (no hay NaN).
    fn complement(&self, inner: Operand) -> Option<IrOp> {
        let IrOp::Binary(op, a, b) = self.node(inner)?.op else {
            return None;
        };
        Some(match op {
            Op::Lt => IrOp::Binary(Op::Le, b, a),
            Op::Le => IrOp::Binary(Op::Lt, b, a),
            Op::Eq => IrOp::Binary(Op::Ne, a, b),
            Op::Ne => IrOp::Binary(Op::Eq, a, b),
            _ => return None,
        })
    }

    fn rewrite(&mut self, op: IrOp, ty: Ty, guard: Option<Operand>) -> Operand {
        let op = match op {
            IrOp::Unary(Op::Neg, a) => self.negation(a, ty, guard).unwrap_or(op),
            IrOp::Unary(Op::Not, a) if ty == Ty::Bool => self.complement(a).unwrap_or(op),
            // `x + x` es `2 x`, bit a bit.
            IrOp::Binary(Op::Add, a, b) if a == b => {
                let (two, two_ty) = match ty {
                    Ty::Int => (IrOp::ConstInt(2), Ty::Int),
                    _ => (IrOp::ConstReal(2.0), Ty::Real),
                };
                let two = self.intern(two, two_ty, None);
                IrOp::Binary(Op::Mul, a, two)
            }
            IrOp::Select {
                cond,
                then_v,
                else_v,
            } if then_v == else_v => {
                self.dropped.push(cond);
                return then_v;
            }
            other => other,
        };
        let op = match op {
            IrOp::Binary(o @ (Op::Add | Op::Mul | Op::And | Op::Or | Op::Xor), a, b)
            | IrOp::Binary(o @ (Op::Eq | Op::Ne), a, b)
                if self.rank(a) > self.rank(b) =>
            {
                IrOp::Binary(o, b, a)
            }
            other => other,
        };
        self.intern(op, ty, guard)
    }
}

fn children(op: &IrOp) -> impl Iterator<Item = Operand> {
    let list = match *op {
        IrOp::ConstInt(_) | IrOp::ConstReal(_) | IrOp::ConstBool(_) => [None; 3],
        IrOp::Unary(_, a) => [Some(a), None, None],
        IrOp::Binary(_, a, b) => [Some(a), Some(b), None],
        IrOp::Select {
            cond,
            then_v,
            else_v,
        } => [Some(cond), Some(then_v), Some(else_v)],
        // Las plantillas llegan sin fundir.
        IrOp::Fused { .. } | IrOp::Fused3 { .. } => [None; 3],
    };
    list.into_iter().flatten()
}

fn map_op(op: &IrOp, at: impl Fn(Operand) -> Operand) -> IrOp {
    match *op {
        IrOp::Unary(o, a) => IrOp::Unary(o, at(a)),
        IrOp::Binary(o, a, b) => IrOp::Binary(o, at(a), at(b)),
        IrOp::Select {
            cond,
            then_v,
            else_v,
        } => IrOp::Select {
            cond: at(cond),
            then_v: at(then_v),
            else_v: at(else_v),
        },
        _ => op.clone(),
    }
}

fn roots(t: &Template) -> impl Iterator<Item = Operand> {
    let fixed = t.fixed.iter();
    let fixed = fixed.flat_map(|f| std::iter::once(f.cond).chain(f.continue_outs.iter().copied()));
    t.outputs.iter().copied().chain(fixed)
}

/// Orden de ejecución que solo depende de las raíces: recorrido en
/// profundidad (guarda y operandos antes que el nodo), sin recursión. Los
/// nodos que no alcanza ninguna raíz se quedan fuera.
fn order(nodes: &[IrNode], roots: impl Iterator<Item = Operand>) -> Vec<u32> {
    let mut seen = vec![false; nodes.len()];
    let mut out = Vec::with_capacity(nodes.len());
    let mut work: Vec<(u32, bool)> = Vec::new();
    for root in roots {
        let Operand::Node(root) = root else { continue };
        work.push((root, false));
        while let Some((id, expanded)) = work.pop() {
            if expanded {
                out.push(id);
            } else if !std::mem::replace(&mut seen[id as usize], true) {
                work.push((id, true));
                let node = &nodes[id as usize];
                let deps: Vec<Operand> = node.guard.into_iter().chain(children(&node.op)).collect();
                for dep in deps.into_iter().rev() {
                    if let Operand::Node(dep) = dep {
                        work.push((dep, false));
                    }
                }
            }
        }
    }
    out
}

/// Lleva una plantilla sin fundir a su forma canónica. `exact_zero` dice que
/// el programa no puede distinguir `-0.0` de `0.0`.
pub(crate) fn canonicalize(t: Template, exact_zero: bool) -> Template {
    let mut reached = vec![false; t.nodes.len()];
    for id in order(&t.nodes, roots(&t)) {
        reached[id as usize] = true;
    }
    let mut graph = Graph {
        exact_zero,
        ..Graph::default()
    };
    let mut map: Vec<Operand> = Vec::with_capacity(t.nodes.len());
    // Cálculos que pueden fallar aunque nadie use su resultado.
    let mut orphans: Vec<Operand> = Vec::new();
    for (id, node) in t.nodes.iter().enumerate() {
        let at = |o: Operand| match o {
            Operand::Slot(_) => o,
            Operand::Node(i) => map[i as usize],
        };
        let new = graph.rewrite(map_op(&node.op, at), node.ty, node.guard.map(at));
        if node.can_error && !reached[id] {
            orphans.push(new);
        }
        map.push(new);
    }
    for id in order(&graph.nodes, graph.dropped.iter().copied()) {
        if graph.nodes[id as usize].can_error {
            orphans.push(Operand::Node(id));
        }
    }
    orphans.sort_by_key(|&o| graph.hash_of(o));
    rebuild(t, graph, &map, orphans)
}

fn rebuild(t: Template, graph: Graph, map: &[Operand], orphans: Vec<Operand>) -> Template {
    let at = |o: Operand| match o {
        Operand::Slot(_) => o,
        Operand::Node(i) => map[i as usize],
    };
    let outputs: Vec<Operand> = t.outputs.iter().map(|&o| at(o)).collect();
    let fixed = t.fixed.map(|f| FixedMeta {
        cond: at(f.cond),
        continue_outs: f.continue_outs.iter().map(|&o| at(o)).collect(),
    });
    let draft = Template {
        input_types: t.input_types,
        output_types: t.output_types,
        outputs,
        nodes: graph.nodes,
        fixed,
    };
    let sequence = order(&draft.nodes, roots(&draft).chain(orphans));
    let mut place = vec![0u32; draft.nodes.len()];
    for (new, &old) in sequence.iter().enumerate() {
        place[old as usize] = new as u32;
    }
    let renumber = |o: Operand| match o {
        Operand::Slot(_) => o,
        Operand::Node(i) => Operand::Node(place[i as usize]),
    };
    let nodes = sequence.iter().map(|&old| {
        let node = &draft.nodes[old as usize];
        IrNode {
            op: map_op(&node.op, renumber),
            ty: node.ty,
            guard: node.guard.map(renumber),
            can_error: node.can_error,
        }
    });
    Template {
        nodes: nodes.collect(),
        outputs: draft.outputs.iter().map(|&o| renumber(o)).collect(),
        fixed: draft.fixed.map(|f| FixedMeta {
            cond: renumber(f.cond),
            continue_outs: f.continue_outs.into_iter().map(renumber).collect(),
        }),
        input_types: draft.input_types,
        output_types: draft.output_types,
    }
}
