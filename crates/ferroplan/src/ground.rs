//! Grounding into the data-oriented `PackedTask`.
//!
//! Phase B (the expensive cartesian binding enumeration + DNF + effect
//! instantiation) runs in parallel across actions via scoped threads, each
//! producing string-form `RawOp`s without touching shared state. Phase C
//! (interning, negative-precondition compilation, defined-fluent/illegal
//! pruning, relaxed reachability, goal simplification, CSR packing) is a fast
//! sequential merge.

use std::collections::{HashMap, HashSet};

use crate::bitset;
use crate::hash::{FxHashMap, FxHashSet};
use crate::packed::{CondEff, CsrBuilder, PackedTask, State};
use crate::par;
use crate::types::*;

#[allow(clippy::large_enum_variant)]
pub enum Outcome {
    Task(PackedTask),
    GoalTrue,
    /// The goal is provably unsatisfiable; the payload NAMES the mechanism
    /// (0.19 Phase 1: three whole 2018 domains returned `solved: false`
    /// with zero facts and no explanation — a silent verdict is a bug in
    /// itself, whatever else is wrong).
    GoalFalse(String),
    /// A numeric goal reads a fluent with no defined value; payload is the
    /// fluent's display.
    GoalUndefinedFluent(String),
    EmptyType {
        kind: &'static str,
        pred: String,
        ty: String,
    },
    /// Grounding hit a declared budget and stopped honestly — the armed
    /// `FF_TIME_LIMIT` mid-DNF-expansion or mid-binding-enumeration, or
    /// the byte budget on a DNF balloon (0.22 Phases 1+2). NOT a verdict
    /// on the task — callers report "budget exhausted", never
    /// "unsolvable", and NEVER receive a partial task. The receipts that
    /// demanded it: block-grouping i3's 21 disjunctive coordinate-Eq
    /// goals DNF-multiply to 4^21 conjuncts (76 s past a 60 s wall, every
    /// stack sample inside `and_merge`); 2048 spent 67–74 s of a 60 s
    /// budget in binding enumeration with no clock check at all; sokoban-t
    /// 2008 i21 ground >10 minutes of snap candidates against a 30 s wall
    /// (0.23 Phase 6). Raised only on SOLVE entries — plain classical and
    /// the walled temporal/stratified one; the validator/session entries
    /// never trip — a plan already found must still be groundable for
    /// verification after the wall.
    WallExhausted(String),
}

// ----- DNF over ground formulas (string atoms) -----------------------------

/// The goal-DNF wall check (0.22 Phase 1, Phase 2's clock discipline
/// extended to the one pre-search loop with no driver above it): armed
/// only around the GOAL `to_dnf` call — action grounding runs in
/// parallel elsewhere and has its own phase's checks — and probed every
/// [`DNF_WALL_STRIDE`] produced conjuncts inside `and_merge`, where the
/// cartesian product actually balloons. Thread-local because grounding
/// tests run concurrently in one process; zero cost while unarmed.
struct DnfWall {
    armed: bool,
    hit: bool,
    produced: usize,
    /// The declared retained-byte budget (`FF_MEM_BUDGET_GB` /
    /// RLIMIT_AS, the search's own model), snapshot at arm time.
    /// `usize::MAX` when nothing is declared.
    budget_bytes: usize,
}
thread_local! {
    static DNF_WALL: std::cell::RefCell<DnfWall> = const {
        std::cell::RefCell::new(DnfWall {
            armed: false,
            hit: false,
            produced: 0,
            budget_bytes: usize::MAX,
        })
    };
}
const DNF_WALL_STRIDE: usize = 1 << 16;

/// True once the armed wall has expired (checked at stride boundaries).
fn dnf_wall_hit() -> bool {
    DNF_WALL.with(|w| {
        let mut w = w.borrow_mut();
        if !w.armed {
            return false;
        }
        if !w.hit {
            w.produced += 1;
            if w.produced % DNF_WALL_STRIDE == 0
                && crate::search::wall_remaining_secs() == Some(0.0)
            {
                w.hit = true;
            }
        }
        w.hit
    })
}

/// The predictive arm of the same check: a product level whose ESTIMATED
/// build alone outruns the remaining wall is refused before it starts.
/// The stride check alone fires mid-level and leaves a partial product
/// whose DROP is as wide as its build — measured 20 s of tail past a 15 s
/// wall (and 2 min past a 60 s one) on block-grouping i3, because each
/// cloned conjunct carries every literal accumulated so far. The estimate
/// is therefore denominated in LITERALS (products x conjunct width), at a
/// measured ~60 ns per cloned literal on this class of box, doubled for
/// the eventual drop. Unarmed (no `FF_TIME_LIMIT`): never fires.
fn dnf_wall_doomed(est_products: usize, width: usize) -> bool {
    DNF_WALL.with(|w| {
        let mut w = w.borrow_mut();
        if !w.armed || w.hit {
            return w.armed && w.hit;
        }
        if let Some(remaining) = crate::search::wall_remaining_secs() {
            let est_secs = est_products as f64 * (width.max(1) as f64) * 120e-9;
            if remaining < est_secs {
                w.hit = true;
                return true;
            }
        }
        // The byte-model arm (same discipline, the other currency): a
        // declared FF_MEM_BUDGET_GB used to be enforced only in search,
        // so a 257-or-goal DNF (block-grouping i13/i20) ballooned until
        // the runner's RSS watchdog killed it from outside. ~100 B is a
        // floor per cloned literal (three vecs + heap Exprs); a product
        // level whose floor alone exceeds the retained share can never
        // pack into a task under it.
        let est_bytes = est_products
            .saturating_mul(width.max(1))
            .saturating_mul(100);
        if est_bytes > w.budget_bytes {
            w.hit = true;
            return true;
        }
        false
    })
}

struct Conjunct {
    pos: Vec<(Sym, Vec<Sym>)>,
    neg: Vec<(Sym, Vec<Sym>)>,
    num: Vec<(CompOp, Expr, Expr)>,
}

fn subst_term(t: &Term, b: &HashMap<Sym, Sym>) -> Sym {
    match t {
        Term::Const(c) => c.clone(),
        Term::Var(v) => b.get(v).cloned().unwrap_or_else(|| v.clone()),
    }
}
fn subst_args(args: &[Term], b: &HashMap<Sym, Sym>) -> Vec<Sym> {
    args.iter().map(|t| subst_term(t, b)).collect()
}
fn neg_comp(op: CompOp) -> CompOp {
    match op {
        CompOp::Lt => CompOp::Ge,
        CompOp::Le => CompOp::Gt,
        CompOp::Gt => CompOp::Le,
        CompOp::Ge => CompOp::Lt,
        CompOp::Eq => CompOp::Eq,
    }
}
fn subst_expr(e: &Expr, b: &HashMap<Sym, Sym>) -> Expr {
    match e {
        Expr::Num(n) => Expr::Num(*n),
        Expr::Fluent(f, a) => Expr::Fluent(
            f.clone(),
            a.iter().map(|t| Term::Const(subst_term(t, b))).collect(),
        ),
        Expr::Add(x, y) => Expr::Add(Box::new(subst_expr(x, b)), Box::new(subst_expr(y, b))),
        Expr::Sub(x, y) => Expr::Sub(Box::new(subst_expr(x, b)), Box::new(subst_expr(y, b))),
        Expr::Mul(x, y) => Expr::Mul(Box::new(subst_expr(x, b)), Box::new(subst_expr(y, b))),
        Expr::Div(x, y) => Expr::Div(Box::new(subst_expr(x, b)), Box::new(subst_expr(y, b))),
        Expr::Neg(x) => Expr::Neg(Box::new(subst_expr(x, b))),
    }
}

fn empty_conj() -> Conjunct {
    Conjunct {
        pos: vec![],
        neg: vec![],
        num: vec![],
    }
}

fn merge_conj(a: &Conjunct, b: &Conjunct) -> Conjunct {
    Conjunct {
        pos: a.pos.iter().chain(&b.pos).cloned().collect(),
        neg: a.neg.iter().chain(&b.neg).cloned().collect(),
        num: a.num.iter().chain(&b.num).cloned().collect(),
    }
}

/// AND-combine two DNF lists (cartesian product of conjuncts). Under an
/// armed goal-DNF wall the product truncates the moment the wall expires —
/// the caller reads the hit flag and reports budget, never a verdict.
fn and_merge(acc: &[Conjunct], cd: &[Conjunct]) -> Vec<Conjunct> {
    let est = acc.len().saturating_mul(cd.len());
    let width = acc
        .first()
        .map(|c| c.pos.len() + c.neg.len() + c.num.len())
        .unwrap_or(0)
        + cd.first()
            .map(|c| c.pos.len() + c.neg.len() + c.num.len())
            .unwrap_or(0);
    if est > DNF_WALL_STRIDE && dnf_wall_doomed(est, width) {
        return Vec::new();
    }
    let mut next = Vec::with_capacity(est.min(1 << 20));
    for a in acc {
        for c in cd {
            if dnf_wall_hit() {
                return next;
            }
            next.push(Conjunct {
                pos: a.pos.iter().chain(&c.pos).cloned().collect(),
                neg: a.neg.iter().chain(&c.neg).cloned().collect(),
                num: a.num.iter().chain(&c.num).cloned().collect(),
            });
        }
    }
    next
}

/// [`and_merge`] for a caller that owns both sides, with the one shape that
/// matters most handled in place (0.28): ONE conjunct AND ONE conjunct is a
/// plain conjunction, and its product is the left side with the right side's
/// literals appended. `and_merge` builds that by CLONING the left side, so a
/// goal that is a flat conjunction of n atoms -- merged one atom at a time --
/// copies 1 + 2 + ... + n literals: the compiled preference task of
/// storage-qualitative i20 has one `P3COLLECTED` atom per live preference,
/// 37,201 of them, ~700M literal copies and 25 s of a 60 s wall on a quiet
/// box (and, because [`dnf_wall_hit`] counts CONJUNCTS and this shape only
/// ever produces one, not a single wall check in all that time). Appending
/// is the same conjunct, literal for literal and in the same order.
fn and_merge_owned(mut acc: Vec<Conjunct>, mut cd: Vec<Conjunct>) -> Vec<Conjunct> {
    if acc.len() == 1 && cd.len() == 1 {
        // the wall accounting `and_merge` would have done for this product
        if dnf_wall_hit() {
            return Vec::new();
        }
        let c = cd.pop().expect("len checked");
        let a = &mut acc[0];
        a.pos.extend(c.pos);
        a.neg.extend(c.neg);
        a.num.extend(c.num);
        return acc;
    }
    and_merge(&acc, &cd)
}

/// Expand a quantifier over typed objects: AND the per-binding DNFs (universal)
/// or OR them (existential). Empty domain -> True (AND) / False (OR), vacuously.
#[allow(clippy::too_many_arguments)]
fn quant_expand(
    vars: &[(Sym, Sym)],
    inner: &Formula,
    b: &HashMap<Sym, Sym>,
    neg: bool,
    objs: &HashMap<Sym, Vec<Sym>>,
    use_and: bool,
    st: Option<&DnfStatics>,
) -> Vec<Conjunct> {
    let mut combos: Vec<HashMap<Sym, Sym>> = vec![b.clone()];
    for (v, ty) in vars {
        let dom: &[Sym] = objs.get(ty).map(|x| x.as_slice()).unwrap_or(&[]);
        let mut next = Vec::new();
        for c in &combos {
            for o in dom {
                let mut e = c.clone();
                e.insert(v.clone(), o.clone());
                next.push(e);
            }
        }
        combos = next;
    }
    if use_and {
        let mut acc = vec![empty_conj()];
        for cb in &combos {
            acc = and_merge_owned(acc, to_dnf(inner, cb, neg, objs, st));
        }
        acc
    } else {
        let mut acc = Vec::new();
        for cb in &combos {
            let d = to_dnf(inner, cb, neg, objs, st);
            // existential over a statically-true binding: the whole
            // disjunction is True (same absorption as the Or arm)
            if st.is_some() && d.iter().any(ctx_empty) {
                return vec![empty_conj()];
            }
            acc.extend(d);
        }
        acc
    }
}

/// Static-resolution context for DNF expansion: a fully-bound literal on a
/// STATIC predicate (never added by any action) resolves to True/False
/// against init DURING expansion, and a disjunction with a True disjunct
/// collapses to True. This kills the 2^k conjunct explosion of
/// `forall (imply (static ...) (dynamic ...))` preconditions —
/// openstacks-ADL's make-product/ship-order ground instance-5 to 45k
/// redundant ops and instance-7 to 15 GB RSS and death; collapsed, the DNF
/// is a single conjunct. `None` (the `FF_NO_DNF_STATIC=1` hatch) restores
/// the raw expansion.
struct DnfStatics<'a> {
    init: &'a HashSet<(Sym, Vec<Sym>)>,
    add_preds: &'a HashSet<Sym>,
    /// Predicates some action/monitor DELETES. Folding a literal AWAY (to
    /// True) needs full inertia — never added AND never deleted (a
    /// delete-only predicate like the END construction's TRAJ-PLANNING is
    /// init-true yet must keep gating after its delete fires). Dropping a
    /// conjunct (to False) only needs "can never become true" (never added).
    del_preds: &'a HashSet<Sym>,
}

fn to_dnf(
    f: &Formula,
    b: &HashMap<Sym, Sym>,
    negated: bool,
    objs: &HashMap<Sym, Vec<Sym>>,
    st: Option<&DnfStatics>,
) -> Vec<Conjunct> {
    match (f, negated) {
        (Formula::True, false) | (Formula::False, true) => vec![empty_conj()],
        (Formula::False, false) | (Formula::True, true) => vec![],
        (Formula::Atom(p, a), neg) => {
            // Static resolution: decidable now iff the predicate is static and
            // every arg is a constant or a bound variable (an unbound —
            // quantified-elsewhere — variable falls through to the literal).
            if let Some(stx) = st {
                let bound = |t: &Term| match t {
                    Term::Const(_) => true,
                    Term::Var(v) => b.contains_key(v),
                };
                if !stx.add_preds.contains(p) && a.iter().all(bound) {
                    let truth = stx.init.contains(&(p.clone(), subst_args(a, b)));
                    let deletable = stx.del_preds.contains(p);
                    match (truth, neg) {
                        // literal can never become true -> conjunct dies /
                        // negation holds forever (delete-independent)
                        (false, false) => return vec![],
                        (false, true) => return vec![empty_conj()],
                        // init-true folds only under full inertia
                        (true, false) if !deletable => return vec![empty_conj()],
                        (true, true) if !deletable => return vec![],
                        _ => {} // init-true but deletable: keep the literal
                    }
                }
            }
            if !neg {
                vec![Conjunct {
                    pos: vec![(p.clone(), subst_args(a, b))],
                    neg: vec![],
                    num: vec![],
                }]
            } else {
                vec![Conjunct {
                    pos: vec![],
                    neg: vec![(p.clone(), subst_args(a, b))],
                    num: vec![],
                }]
            }
        }
        // `(not (= e1 e2))` has no single comparator: it is the DISJUNCTION
        // e1 < e2 OR e1 > e2, i.e. two DNF conjuncts.
        (Formula::Comp(CompOp::Eq, l, r), true) => {
            let le = subst_expr(l, b);
            let re = subst_expr(r, b);
            vec![
                Conjunct {
                    pos: vec![],
                    neg: vec![],
                    num: vec![(CompOp::Lt, le.clone(), re.clone())],
                },
                Conjunct {
                    pos: vec![],
                    neg: vec![],
                    num: vec![(CompOp::Gt, le, re)],
                },
            ]
        }
        (Formula::Comp(op, l, r), neg) => {
            let op = if neg { neg_comp(*op) } else { *op };
            vec![Conjunct {
                pos: vec![],
                neg: vec![],
                num: vec![(op, subst_expr(l, b), subst_expr(r, b))],
            }]
        }
        // object equality: resolve both terms and decide statically
        (Formula::Eq(x, y), neg) => {
            let eq = subst_term(x, b) == subst_term(y, b);
            if eq != neg {
                vec![empty_conj()] // True
            } else {
                vec![] // False
            }
        }
        (Formula::Forall(vars, inner), neg) => quant_expand(vars, inner, b, neg, objs, !neg, st),
        (Formula::Exists(vars, inner), neg) => quant_expand(vars, inner, b, neg, objs, neg, st),
        // A preference is a SOFT goal — a classical planner ignores it (True).
        (Formula::Pref(_, _), false) => vec![empty_conj()],
        (Formula::Pref(_, _), true) => vec![],
        (Formula::Not(inner), neg) => to_dnf(inner, b, !neg, objs, st),
        (Formula::And(fs), false) | (Formula::Or(fs), true) => {
            let mut acc = vec![empty_conj()];
            for child in fs {
                acc = and_merge_owned(acc, to_dnf(child, b, negated, objs, st));
            }
            acc
        }
        (Formula::Or(fs), false) | (Formula::And(fs), true) => {
            let mut acc = Vec::new();
            for child in fs {
                let d = to_dnf(child, b, negated, objs, st);
                // A True disjunct absorbs the whole disjunction — without this
                // the statically-true branches of `imply` multiply into 2^k
                // subsumed conjuncts under an enclosing forall/and.
                if st.is_some() && d.iter().any(ctx_empty) {
                    return vec![empty_conj()];
                }
                acc.extend(d);
            }
            acc
        }
    }
}

/// String-form ground effect.
/// A grounded conditional effect (string form): apply add/del/num iff the
/// condition holds in the source state.
#[derive(Clone)]
struct RCondEff {
    cond_pos: Vec<(Sym, Vec<Sym>)>,
    cond_neg: Vec<(Sym, Vec<Sym>)>,
    cond_num: Vec<(CompOp, Expr, Expr)>,
    add: Vec<(Sym, Vec<Sym>)>,
    del: Vec<(Sym, Vec<Sym>)>,
    num: Vec<(AssignOp, Sym, Vec<Sym>, Expr)>,
}

struct REff {
    add: Vec<(Sym, Vec<Sym>)>,
    del: Vec<(Sym, Vec<Sym>)>,
    num: Vec<(AssignOp, Sym, Vec<Sym>, Expr)>,
    cond: Vec<RCondEff>,
}

fn ctx_empty(c: &Conjunct) -> bool {
    c.pos.is_empty() && c.neg.is_empty() && c.num.is_empty()
}

/// Ground an effect tree, carrying the accumulated when-condition `ctx`.
/// `forall` expands over objects; `when` DNF-expands its condition (each disjunct
/// becomes a separate conditional effect); leaves under a non-empty condition
/// become conditional effects, else unconditional.
fn ground_effect(
    e: &Effect,
    b: &HashMap<Sym, Sym>,
    objs: &HashMap<Sym, Vec<Sym>>,
    ctx: &Conjunct,
    out: &mut REff,
    st: Option<&DnfStatics>,
) {
    let emit_add = |out: &mut REff, atom: (Sym, Vec<Sym>)| {
        if ctx_empty(ctx) {
            out.add.push(atom);
        } else {
            out.cond.push(RCondEff {
                cond_pos: ctx.pos.clone(),
                cond_neg: ctx.neg.clone(),
                cond_num: ctx.num.clone(),
                add: vec![atom],
                del: vec![],
                num: vec![],
            });
        }
    };
    match e {
        Effect::And(v) => v
            .iter()
            .for_each(|x| ground_effect(x, b, objs, ctx, out, st)),
        Effect::Add(p, a) => emit_add(out, (p.clone(), subst_args(a, b))),
        Effect::Del(p, a) => {
            let atom = (p.clone(), subst_args(a, b));
            if ctx_empty(ctx) {
                out.del.push(atom);
            } else {
                out.cond.push(RCondEff {
                    cond_pos: ctx.pos.clone(),
                    cond_neg: ctx.neg.clone(),
                    cond_num: ctx.num.clone(),
                    add: vec![],
                    del: vec![atom],
                    num: vec![],
                });
            }
        }
        Effect::Num(op, f, a, val) => {
            let ne = (*op, f.clone(), subst_args(a, b), subst_expr(val, b));
            if ctx_empty(ctx) {
                out.num.push(ne);
            } else {
                out.cond.push(RCondEff {
                    cond_pos: ctx.pos.clone(),
                    cond_neg: ctx.neg.clone(),
                    cond_num: ctx.num.clone(),
                    add: vec![],
                    del: vec![],
                    num: vec![ne],
                });
            }
        }
        Effect::Forall(vars, inner) => {
            // expand the universal effect over object combinations
            let mut combos: Vec<HashMap<Sym, Sym>> = vec![b.clone()];
            for (v, ty) in vars {
                let dom: &[Sym] = objs.get(ty).map(|x| x.as_slice()).unwrap_or(&[]);
                let mut next = Vec::new();
                for c in &combos {
                    for o in dom {
                        let mut e2 = c.clone();
                        e2.insert(v.clone(), o.clone());
                        next.push(e2);
                    }
                }
                combos = next;
            }
            for cb in &combos {
                ground_effect(inner, cb, objs, ctx, out, st);
            }
        }
        Effect::When(cond, inner) => {
            // each DNF disjunct of the condition is one conditional context
            for disj in to_dnf(cond, b, false, objs, st) {
                let merged = merge_conj(ctx, &disj);
                ground_effect(inner, b, objs, &merged, out, st);
            }
        }
    }
}

fn static_top_atoms(f: &Formula, add_preds: &HashSet<Sym>) -> Vec<(Sym, Vec<Term>)> {
    let mut out = Vec::new();
    fn rec(f: &Formula, add_preds: &HashSet<Sym>, out: &mut Vec<(Sym, Vec<Term>)>) {
        match f {
            Formula::And(v) => v.iter().for_each(|x| rec(x, add_preds, out)),
            Formula::Atom(p, a) if !add_preds.contains(p) => {
                out.push((p.clone(), a.clone()));
            }
            _ => {}
        }
    }
    rec(f, add_preds, &mut out);
    out
}

/// Top-level positive conjunct atoms whose predicate IS in `preds` — the
/// stratum-2 gating literals of the stratified grounding (see `ground_v`).
fn gating_top_atoms(f: &Formula, preds: &HashSet<Sym>) -> Vec<(Sym, Vec<Term>)> {
    let mut out = Vec::new();
    fn rec(f: &Formula, preds: &HashSet<Sym>, out: &mut Vec<(Sym, Vec<Term>)>) {
        match f {
            Formula::And(v) => v.iter().for_each(|x| rec(x, preds, out)),
            Formula::Atom(p, a) if preds.contains(p) => {
                out.push((p.clone(), a.clone()));
            }
            _ => {}
        }
    }
    rec(f, preds, &mut out);
    out
}

/// A ground atom in string form: predicate and arguments.
type Atom = (Sym, Vec<Sym>);
type RawNumPre = (CompOp, Expr, Expr);
type RawNumEff = (AssignOp, Sym, Vec<Sym>, Expr);

/// One enumeration's atom table (0.32 Lane G): every atom its candidate ops
/// name, held ONCE, the ops carrying `u32` indexes into it. Local to one
/// `ground_action` call, so Phase B stays share-nothing; Phase C still
/// interns facts by walking the ops in order, so fact ids are untouched.
#[derive(Default)]
struct AtomIntern {
    ids: FxHashMap<Atom, u32>,
}
impl AtomIntern {
    fn id(&mut self, a: Atom) -> u32 {
        let n = self.ids.len() as u32;
        *self.ids.entry(a).or_insert(n)
    }
    fn finish(self) -> Vec<Atom> {
        let mut v: Vec<Atom> = vec![Default::default(); self.ids.len()];
        for (a, i) in self.ids {
            v[i as usize] = a;
        }
        v
    }
}

/// One conditional-effect row of a [`RawOp`]: its literals are
/// `lits[lo..]`, laid out `cond_pos | cond_neg | add | del`.
#[derive(Clone, Copy)]
struct CondRow {
    lo: u32,
    n_pos: u32,
    n_neg: u32,
    n_add: u32,
    n_del: u32,
    /// Index into [`CondRows::nums`], `u32::MAX` for the (usual) row with
    /// no numeric condition or effect.
    num: u32,
}

/// A [`RawOp`]'s conditional effects, packed: one literal stream and one
/// 24-byte row each, where the string form held six vectors of string
/// atoms a row (caldera 3: 10.2M rows, a third of 8.4 GB).
#[derive(Clone, Default)]
struct CondRows {
    lits: Vec<u32>,
    rows: Vec<CondRow>,
    nums: Vec<(Vec<RawNumPre>, Vec<RawNumEff>)>,
}

/// One row of a [`CondRows`], borrowed.
struct CondView<'a> {
    cond_pos: &'a [u32],
    cond_neg: &'a [u32],
    add: &'a [u32],
    del: &'a [u32],
    cond_num: &'a [RawNumPre],
    num: &'a [RawNumEff],
}

impl CondRows {
    fn push(&mut self, rc: RCondEff, tab: &mut AtomIntern) {
        let row = CondRow {
            lo: self.lits.len() as u32,
            n_pos: rc.cond_pos.len() as u32,
            n_neg: rc.cond_neg.len() as u32,
            n_add: rc.add.len() as u32,
            n_del: rc.del.len() as u32,
            num: if rc.cond_num.is_empty() && rc.num.is_empty() {
                u32::MAX
            } else {
                self.nums.push((rc.cond_num, rc.num));
                (self.nums.len() - 1) as u32
            },
        };
        self.lits.extend(
            rc.cond_pos
                .into_iter()
                .chain(rc.cond_neg)
                .chain(rc.add)
                .chain(rc.del)
                .map(|a| tab.id(a)),
        );
        self.rows.push(row);
    }
    fn len(&self) -> usize {
        self.rows.len()
    }
    fn row(&self, i: usize) -> CondView<'_> {
        let r = self.rows[i];
        let (a, b, c, d) = (
            r.lo as usize,
            (r.lo + r.n_pos) as usize,
            (r.lo + r.n_pos + r.n_neg) as usize,
            (r.lo + r.n_pos + r.n_neg + r.n_add) as usize,
        );
        let (cond_num, num): (&[RawNumPre], &[RawNumEff]) = match self.nums.get(r.num as usize) {
            Some((cn, n)) => (cn.as_slice(), n.as_slice()),
            None => (&[], &[]),
        };
        CondView {
            cond_pos: &self.lits[a..b],
            cond_neg: &self.lits[b..c],
            add: &self.lits[c..d],
            del: &self.lits[d..d + r.n_del as usize],
            cond_num,
            num,
        }
    }
    /// Every row's adds, in row order.
    fn adds(&self) -> impl Iterator<Item = u32> + '_ {
        self.rows.iter().flat_map(|r| {
            let lo = (r.lo + r.n_pos + r.n_neg) as usize;
            self.lits[lo..lo + r.n_add as usize].iter().copied()
        })
    }
}

/// A candidate ground operator as Phase B hands it to Phase C (produced in
/// parallel, interned later). PACKED since 0.32 Lane G: its atoms are `u32`
/// indexes into its enumeration's atom table (`tab` names which), laid out
/// `pos | neg | add | del` in one vector. The string form it replaces held
/// every atom as its own `(String, Vec<String>)` -- 112 allocations an op on
/// caldera, 8.4 GB for the 2.1M candidates of instance 3, of which 8,497
/// are reachable.
struct RawOp {
    display: String,
    lits: Vec<u32>,
    n_pos: u32,
    n_neg: u32,
    n_add: u32,
    num_pre: Vec<RawNumPre>,
    num: Vec<RawNumEff>,
    cond: CondRows,
    multi: bool,
    /// This op applies the domain's shared monitor block (0.8 Phase 2).
    monitored: bool,
    /// Which atom table `lits` and `cond.lits` index (set when the chunk is
    /// collected; see `ground_v`'s `tabs`).
    tab: u32,
}

impl RawOp {
    fn pos(&self) -> &[u32] {
        &self.lits[..self.n_pos as usize]
    }
    fn neg(&self) -> &[u32] {
        &self.lits[self.n_pos as usize..(self.n_pos + self.n_neg) as usize]
    }
    fn add(&self) -> &[u32] {
        let lo = (self.n_pos + self.n_neg) as usize;
        &self.lits[lo..lo + self.n_add as usize]
    }
    fn del(&self) -> &[u32] {
        &self.lits[(self.n_pos + self.n_neg + self.n_add) as usize..]
    }
}

/// A join literal: predicate and argument terms.
type JoinLit = (Sym, Vec<Term>);
/// Per parameter of one action: object -> its indexes in the parameter's
/// restricted domain.
type DomPos = Vec<FxHashMap<Sym, Vec<u32>>>;

/// Put one action's ops -- one fixpoint round's, from several literal passes
/// -- in the order ONE enumeration emits them: row-major over the
/// parameters' restricted domains. `pos[p]` maps an object to its indexes in
/// parameter `p`'s domain.
///
/// Indexes, plural: a domain may list an object twice (pathways'
/// per-instance domains declare a constant the problem declares again), and
/// the enumeration then emits that binding once per copy, each at its own
/// place in the order. An op's binding is read off its display, which
/// cannot say which copy it was; but all of a binding's ops come from one
/// pass, in order, so the `t`-th of them is copy `t / c` (`c` ops a copy:
/// the binding's DNF conjuncts), and the copies run in row-major order
/// over the index lists. Stable, so a copy's conjuncts stay in DNF order.
fn in_binding_order(ops: Vec<RawOp>, n_params: usize, pos: &DomPos) -> Vec<RawOp> {
    let order: Vec<usize> = {
        let args: Vec<Vec<&str>> = ops
            .iter()
            .map(|op| {
                let words: Vec<&str> = op.display.split_whitespace().collect();
                words[words.len().saturating_sub(n_params)..].to_vec()
            })
            .collect();
        let mut total: FxHashMap<&[&str], u32> = FxHashMap::default();
        for a in &args {
            *total.entry(a.as_slice()).or_default() += 1;
        }
        let mut seen: FxHashMap<&[&str], u32> = FxHashMap::default();
        let keys: Vec<Vec<u32>> = args
            .iter()
            .map(|a| {
                let t = {
                    let e = seen.entry(a.as_slice()).or_default();
                    *e += 1;
                    *e - 1
                };
                let lists: Vec<&[u32]> = a
                    .iter()
                    .zip(pos)
                    .map(|(w, m)| m.get(*w).map(Vec::as_slice).unwrap_or(&[]))
                    .collect();
                let copies: u32 = lists.iter().map(|l| l.len().max(1) as u32).product();
                let per_copy = (total[a.as_slice()] / copies).max(1);
                let mut copy = t / per_copy;
                let mut key = vec![u32::MAX; lists.len()];
                for p in (0..lists.len()).rev() {
                    let l = lists[p];
                    if !l.is_empty() {
                        key[p] = l[copy as usize % l.len()];
                        copy /= l.len() as u32;
                    }
                }
                key
            })
            .collect();
        let mut order: Vec<usize> = (0..ops.len()).collect();
        order.sort_by(|&x, &y| keys[x].cmp(&keys[y]));
        order
    };
    let mut slots: Vec<Option<RawOp>> = ops.into_iter().map(Some).collect();
    order
        .into_iter()
        .map(|i| slots[i].take().expect("a permutation"))
        .collect()
}

/// What one `ground_action` call returns: its candidate ops and the atom
/// table they index.
#[derive(Default)]
struct RawChunk {
    ops: Vec<RawOp>,
    atoms: Vec<Atom>,
    /// The enumeration passed its binding cap and stopped: no ops.
    capped: bool,
}

/// The armed wall, shared across Phase B's parallel workers (0.22
/// Phase 2 lever 1): 2048 spends 67–74 s of a 60 s budget inside the
/// binding enumeration with no clock check at all (solo receipts,
/// docs/roadmap-0.22.md). Each worker counts binding nodes through a
/// [`WallTick`] and reads the clock every 8192; the first to see the
/// deadline flips `tripped` and every enumeration unwinds. The caller
/// then returns [`Outcome::WallExhausted`] — never a partial task.
struct GroundWall {
    deadline: Option<(crate::clock::Clock, f64)>,
    /// The caller's stop flag (0.28, `Options::should_continue`). An `Arc`
    /// rather than a thread-local because THIS is the structure the worker
    /// pool sees: built once on the calling thread, shared by reference
    /// across every enumeration worker.
    cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    tripped: std::sync::atomic::AtomicBool,
    /// The MEASURED memory wall (0.28 Lane M, `crate::mem`), read at the same
    /// stride as the clock: the enumeration is where a snap-compiled
    /// pipesworld task goes from megabytes to the runner's SIGKILL, and until
    /// now it could see the wall and not the memory.
    mem: crate::mem::MemWall,
    /// Which of the two stopped it, for [`Self::why`].
    mem_tripped: std::sync::atomic::AtomicBool,
}

impl GroundWall {
    fn tripped(&self) -> bool {
        self.tripped.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// One clock read, for the PHASE checkpoints below the enumeration
    /// (0.28). The enumeration was the only part of grounding that could
    /// see the wall, and on a wide task it is not the long part: the
    /// compiled preference task of storage-qualitative i20 (142k ops)
    /// enumerates in seconds and then interns, compiles negative
    /// preconditions, prunes and packs for the better part of a minute --
    /// on a busy box, for longer than the wall, with a valid plan already
    /// in the caller's hand and no way to return it.
    fn expired_now(&self) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        if self.tripped.load(Relaxed) {
            return true;
        }
        let over = self
            .deadline
            .is_some_and(|(clock, total)| clock.elapsed_secs() >= total)
            || crate::search::cancelled(&self.cancel);
        if over {
            self.tripped.store(true, Relaxed);
        }
        over
    }

    /// [`Self::why`] for a stop BELOW the enumeration: same causes, and the
    /// clause says where. (The enumeration wording is pinned by
    /// tests/ladder_wall.rs and stays as it is.)
    fn why_in(&self, phase: &str) -> String {
        let budget = match crate::search::call_stop_reason() {
            Some(r) if r.contains("should_continue") => {
                return format!(
                    "the caller withdrew while grounding was {phase} \
                     (Options::should_continue went false): no task grounded, no verdict"
                )
            }
            Some(_) => "Options::wall_ms",
            None => "FF_TIME_LIMIT",
        };
        format!(
            "wall budget exhausted while grounding was {phase} ({budget}): \
             no task grounded, no verdict"
        )
    }

    /// Why the enumeration stopped, as the whole clause the caller reads.
    /// Never the word "unsolvable": a budget is not a proof (the 0.21
    /// honesty rider).
    ///
    /// The env-wall wording is byte-identical to 0.22 Phase 2's, and pinned
    /// by tests/ladder_wall.rs. The 0.28 per-call budgets are new causes,
    /// so they get new clauses rather than borrowing that one -- a host
    /// that withdrew should not read "FF_TIME_LIMIT".
    fn why(&self) -> &'static str {
        if self.mem_tripped.load(std::sync::atomic::Ordering::Relaxed) {
            return "memory budget reached during binding enumeration \
                    (FF_MEM_BUDGET_GB): no task grounded, no verdict";
        }
        match crate::search::call_stop_reason() {
            Some(r) if r.contains("should_continue") => {
                "the caller withdrew during binding enumeration \
                 (Options::should_continue went false): no task grounded, no verdict"
            }
            Some(_) => {
                "wall budget exhausted during binding enumeration \
                 (Options::wall_ms): no task grounded, no verdict"
            }
            None => {
                "wall budget exhausted during binding enumeration \
                 (FF_TIME_LIMIT): no task grounded, no verdict"
            }
        }
    }
}

/// One worker's counting handle on the shared [`GroundWall`]. `None`
/// wall ⇒ every check is two instructions and the enumeration is
/// byte-identical to the unchecked shape.
struct WallTick<'a> {
    wall: Option<&'a GroundWall>,
    n: u32,
    /// Bindings this enumeration may still hand out (`u64::MAX`: no cap).
    /// The overflow route's meter (0.32 Lane G): an enumeration that would
    /// pass it stops and says so in `capped`, the way a tripped wall stops
    /// one -- its partial output is discarded whole, so where it stopped
    /// never shapes a task.
    cap: u64,
    capped: bool,
}

impl WallTick<'_> {
    // 256, down from 8192 (0.26 F4.2): the stride is denominated in
    // BINDINGS, and a binding's cost is not bounded — on
    // elevator-2008-strips i29 (F4.2's ledger) 8,192 of them ran longer than
    // 20 s past a 60 s wall, so the checkpoint that exists to stop the
    // enumeration could not. A clock read every 256 bindings is invisible
    // next to one binding's DNF work and bounds the overrun by 256 of them.
    // Deterministic either way: a trip discards the partial output whole.
    const STRIDE: u32 = 256;

    /// One more binding: `true` when the cap is spent (and stays spent).
    #[inline]
    fn over_cap(&mut self) -> bool {
        if self.cap == 0 {
            self.capped = true;
            return true;
        }
        self.cap -= 1;
        false
    }

    #[inline]
    fn tripped(&mut self) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        let Some(w) = self.wall else { return false };
        self.n = self.n.wrapping_add(1);
        if self.n & (Self::STRIDE - 1) != 0 {
            return false;
        }
        if w.tripped.load(Relaxed) {
            return true;
        }
        let over = w
            .deadline
            .is_some_and(|(clock, total)| clock.elapsed_secs() >= total)
            || crate::search::cancelled(&w.cancel);
        if over {
            w.tripped.store(true, Relaxed);
            return true;
        }
        if w.mem.hit() {
            w.mem_tripped.store(true, Relaxed);
            w.tripped.store(true, Relaxed);
            return true;
        }
        false
    }

    /// [`Self::tripped`] without the stride: one clock (and memory) read NOW.
    /// For the places that are not a binding -- a sort over everything the
    /// enumeration collected -- where the next counted binding may be
    /// minutes away.
    fn tripped_now(&mut self) -> bool {
        self.n = Self::STRIDE - 1;
        self.tripped()
    }
}

/// Parse an `FF_*` threshold override: finite and positive, else the default.
fn env_f64(name: &str, default: f64) -> f64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(default)
}

/// Each parameter's typed object domain, narrowed by STATIC UNARY
/// precondition literals against init (a precond `(P ?x)` with P static
/// means ?x ranges over init's `(P ...)` objects — gripper: 150*2*2
/// instead of 154^3). Factored out of `ground_action` (0.22 Phase 7) so
/// the threshold routers price EXACTLY the space the enumeration walks:
/// the "post-restriction typed product" that `FF_MCV_THRESHOLD` and
/// `FF_FIXPOINT_THRESHOLD` are denominated in.
fn restricted_domains(
    action: &Action,
    objects_of_type: &HashMap<Sym, Vec<Sym>>,
    init_unary: &FxHashMap<Sym, FxHashSet<Sym>>,
    static_lits: &[(Sym, Vec<Term>)],
) -> Vec<Vec<Sym>> {
    let mut domains: Vec<Vec<Sym>> = action
        .params
        .iter()
        .map(|(_, ty)| objects_of_type.get(ty).cloned().unwrap_or_default())
        .collect();
    for (p, pargs) in static_lits {
        if pargs.len() == 1 {
            if let Term::Var(v) = &pargs[0] {
                if let Some(pos) = action.params.iter().position(|(pv, _)| pv == v) {
                    match init_unary.get(p) {
                        Some(allowed) => domains[pos].retain(|o| allowed.contains(o)),
                        None => domains[pos].clear(),
                    }
                }
            }
        }
    }
    domains
}

/// Post-restriction typed product — the currency of every Phase 7
/// threshold. f64 so a 435M-node 2048 product neither overflows nor
/// allocates; an empty domain prices 0.
fn typed_product(domains: &[Vec<Sym>]) -> f64 {
    domains.iter().map(|d| d.len() as f64).product()
}

/// The greedy bound-connected most-constrained-variable order (0.22
/// Phase 7 lever 1). Repeatedly pick, among unchosen parameters: first
/// any CONNECTED to the chosen set through a join literal (binding it
/// next lets that literal prune as early as possible), then any that
/// OCCURS in a join literal at all, then the rest; ties broken by
/// smallest restricted domain, then declaration index. 2048's shift
/// actions order d, r1, then each pos-at collapses its ?p to one value —
/// 21M-node subtrees become hundreds. Returns None when the greedy order
/// IS the declaration order (the plain recursion already visits
/// survivors-first there, and skips the collect+sort pass).
fn mcv_order(
    params: &[(Sym, Sym)],
    domains: &[Vec<Sym>],
    enum_lits: &[&(Sym, Vec<Term>)],
) -> Option<Vec<usize>> {
    let n = params.len();
    if n <= 1 || enum_lits.is_empty() {
        return None;
    }
    let param_pos = |v: &Sym| params.iter().position(|(pv, _)| pv == v);
    // FULL-COVER literals — every parameter appears — carry ZERO ordering
    // information: under any permutation they bind only at the last level,
    // yet in the connectivity classes they read every parameter as
    // "connected" from the first pick, degrading the tie-break to domain
    // size and drowning the partial literals' signal. The constituency is
    // the stratified pass's RUNNING-* producer tokens (0.23 Phase 6):
    // sokoban-t's PUSH-*-END carries MOVE-DIR statics that collapse the
    // walk when they drive the order, but the 6-ary token pushed them five
    // levels deep — the |d|·P·S·L² prefix that ground 2008 i21 for >10
    // minutes against a 30 s wall (1.8 s with stratification hatched off).
    // Excluded literals still PRUNE at their bound level (`levels_for` in
    // the caller reads the full enum set); only the ORDER signal drops, so
    // the survivor set — and the sorted-back emission — cannot move.
    let lit_vars: Vec<Vec<usize>> = enum_lits
        .iter()
        .map(|lit| {
            let mut vars = Vec::new();
            for t in &lit.1 {
                if let Term::Var(v) = t {
                    if let Some(p) = param_pos(v) {
                        if !vars.contains(&p) {
                            vars.push(p);
                        }
                    }
                }
            }
            vars
        })
        .filter(|vars| vars.len() < n)
        .collect();
    if lit_vars.is_empty() {
        return None;
    }
    let mut chosen = vec![false; n];
    let mut order = Vec::with_capacity(n);
    for _ in 0..n {
        let mut best: Option<(u8, usize, usize)> = None;
        for p in 0..n {
            if chosen[p] {
                continue;
            }
            let mut occurs = false;
            let mut connected = false;
            for vars in &lit_vars {
                if !vars.contains(&p) {
                    continue;
                }
                occurs = true;
                if vars.iter().any(|&q| chosen[q]) {
                    connected = true;
                    break;
                }
            }
            let class = if connected {
                0
            } else if occurs {
                1
            } else {
                2
            };
            let key = (class, domains[p].len(), p);
            if best.map_or(true, |b| key < b) {
                best = Some(key);
            }
        }
        let (_, _, p) = best.expect("some parameter is unchosen");
        chosen[p] = true;
        order.push(p);
    }
    if order.iter().enumerate().all(|(i, &p)| i == p) {
        None
    } else {
        Some(order)
    }
}

/// Enumerate parameter bindings in row-major (natural declaration) order,
/// pruning a whole subtree as soon as a STATIC precondition literal has all
/// its variables bound and fails against init. This is the join-style
/// grounding that makes grid-coordinate domains tractable: tidybot11's
/// 9-parameter actions over `sum-x/sum-y/leftof` statics enumerate ~10^8
/// raw bindings under the plain cartesian product (91 s to ground p01) but
/// only thousands survive — checking each static at the FIRST level where
/// it is fully bound visits the survivors' prefixes only (p01: 0.2 s).
/// The visiting ORDER of surviving bindings is identical to the plain
/// product's (pruning only skips bindings the post-filter would reject), so
/// the emitted op sequence — and every downstream tie-break — is
/// byte-identical.
///
/// `mcv` (0.22 Phase 7 lever 1, armed by `ground_action` above
/// `FF_MCV_THRESHOLD`): recurse instead in the [`mcv_order`] so literals
/// prune at the highest possible level — 2048's every-static-names-the-
/// last-parameter header stops costing the whole product — then SORT the
/// survivor tuples BACK to declaration row-major and emit in that order.
/// The survivor SET is order-independent (pruning only ever removes
/// post-filter rejects), so the emitted stream stays byte-identical by
/// construction; the recorded sokoban-t fixpoint regression class
/// (fact-id first-reference order shifted) is structurally impossible,
/// and tests/mcv_ground.rs pins it.
///
/// One MCV level's candidate index (0.24 Phase 6, the hash-join lever):
/// for the level's chosen literal, `map` sends the values at the
/// literal's BOUND positions (term order, constants inline) to the
/// sorted domain-index list of this level's parameter values the atom
/// set admits. `self_pos[ti]` marks the term positions the level's own
/// parameter occupies (excluded from the key; a repeated parameter must
/// read the same value at every such position to produce a candidate).
struct LevelIndex {
    /// The literal's terms at the positions the level's own parameter does
    /// not occupy: the key, read off the binding so far.
    key_slots: Vec<FlatSlot>,
    map: FxHashMap<Vec<u32>, Vec<u32>>,
}

/// Build the per-level candidate indexes for the MCV recursion. Levels
/// with no fully-bound literal get `None` (plain domain walk). Cost: ONE
/// grouped scan of the atom set (fixpoint-mode reached sets are large)
/// plus per-level index fills over each chosen predicate's own atoms —
/// paid only where `mcv` armed (typed product above the threshold, where
/// the enumeration itself dwarfs it). Keys are object ids in `objs` (0.32
/// Lane G: the enumeration no longer builds a string to ask a question).
fn build_level_index(
    params: &[(Sym, Sym)],
    domains: &[Vec<Sym>],
    order: &[usize],
    lits_at: &[Vec<&(Sym, Vec<Term>)>],
    init_atom_set: &HashSet<(Sym, Vec<Sym>)>,
    objs: &mut FlatObjs,
) -> Vec<Option<LevelIndex>> {
    let param_pos = |v: &Sym| params.iter().position(|(pv, _)| pv == v);
    // One scan of the atom set, grouped by the predicates the indexed
    // levels actually name — fixpoint-mode reached sets are large and
    // per-level scans would multiply the cost by the level count.
    let wanted: HashSet<&Sym> = lits_at
        .iter()
        .filter_map(|lits| lits.first().map(|lit| &lit.0))
        .collect();
    let mut by_pred: FxHashMap<&Sym, Vec<&Vec<Sym>>> = FxHashMap::default();
    if !wanted.is_empty() {
        for (pred, args) in init_atom_set {
            if wanted.contains(pred) {
                by_pred.entry(pred).or_default().push(args);
            }
        }
    }
    order
        .iter()
        .enumerate()
        .map(|(j, &p)| {
            // The level's literal: the first one that becomes fully bound
            // here (they all contain p by the lits_at construction; ties
            // are rare and the remaining literals still filter per
            // candidate below).
            let lit = lits_at[j].first()?;
            let self_pos: Vec<bool> = lit
                .1
                .iter()
                .map(|t| matches!(t, Term::Var(v) if param_pos(v) == Some(p)))
                .collect();
            if !self_pos.iter().any(|&b| b) {
                return None; // defensive: the literal must name p
            }
            let val_di: FxHashMap<&Sym, u32> = domains[p]
                .iter()
                .enumerate()
                .map(|(di, o)| (o, di as u32))
                .collect();
            let mut map: FxHashMap<Vec<u32>, Vec<u32>> = FxHashMap::default();
            for &args in by_pred.get(&lit.0).map(Vec::as_slice).unwrap_or(&[]) {
                if args.len() != lit.1.len() {
                    continue;
                }
                // The candidate value: the atom's value at every self
                // position (all must agree), and it must be in p's
                // (possibly restricted) domain.
                let mut cand: Option<&Sym> = None;
                let mut consistent = true;
                for (ti, is_self) in self_pos.iter().enumerate() {
                    if *is_self {
                        match cand {
                            None => cand = Some(&args[ti]),
                            Some(c) if c == &args[ti] => {}
                            Some(_) => {
                                consistent = false;
                                break;
                            }
                        }
                    }
                }
                let Some(cand) = cand else { continue };
                if !consistent {
                    continue;
                }
                let Some(&di) = val_di.get(cand) else {
                    continue;
                };
                let key: Vec<u32> = lit
                    .1
                    .iter()
                    .enumerate()
                    .filter(|(ti, _)| !self_pos[*ti])
                    .map(|(ti, _)| objs.id(&args[ti]))
                    .collect();
                let bucket = map.entry(key).or_default();
                if !bucket.contains(&di) {
                    bucket.push(di);
                }
            }
            // Sorted candidate walks keep the recursion's visit order a
            // subsequence of the plain domain walk's (order is already
            // free under the sort-back; sorted keeps it deterministic).
            for v in map.values_mut() {
                v.sort_unstable();
            }
            let key_slots: Vec<FlatSlot> = lit
                .1
                .iter()
                .enumerate()
                .filter(|(ti, _)| !self_pos[*ti])
                .map(|(_, t)| match t {
                    Term::Var(v) => {
                        FlatSlot::Param(param_pos(v).expect("enum_lits vars are params"))
                    }
                    Term::Const(c) => FlatSlot::Const(objs.id(c)),
                })
                .collect();
            Some(LevelIndex { key_slots, map })
        })
        .collect()
}

/// The binding as the string leaf wants it -- variable -> object -- built
/// only when a leaf asks (0.32 Lane G). The enumeration hands out domain
/// indexes; the map used to be kept current at every node of the recursion,
/// two string copies and a hash a node, for leaves that mostly never read
/// it.
struct LazyBinding {
    map: HashMap<Sym, Sym>,
    valid: bool,
}

impl LazyBinding {
    fn get(
        &mut self,
        params: &[(Sym, Sym)],
        domains: &[Vec<Sym>],
        idx: &[u32],
    ) -> &HashMap<Sym, Sym> {
        if !self.valid {
            for (p, (v, _)) in params.iter().enumerate() {
                let o = &domains[p][idx[p] as usize];
                match self.map.get_mut(v) {
                    Some(s) => s.clone_from(o),
                    None => {
                        self.map.insert(v.clone(), o.clone());
                    }
                }
            }
            self.valid = true;
        }
        &self.map
    }
}

/// A join literal as the enumeration asks it: is this atom in the set? The
/// answer is remembered per integer key (to a bound: past it the question
/// is asked of the set each time, as it always was), and the string atom is
/// built only for a key not seen before.
struct LitCheck<'a> {
    lit: &'a JoinLit,
    slots: Vec<FlatSlot>,
    memo: FxHashMap<FlatKey, bool>,
}

/// Remembered answers a literal: a million keys is some 40 MB.
const LIT_MEMO_CAP: usize = 1 << 20;

impl LitCheck<'_> {
    fn holds(&mut self, cur: &[u32], names: &[Sym], set: &HashSet<Atom>) -> bool {
        let val = |sl: &FlatSlot| match sl {
            FlatSlot::Param(p) => cur[*p],
            FlatSlot::Const(c) => *c,
        };
        let ask = |slots: &[FlatSlot]| {
            set.contains(&(
                self.lit.0.clone(),
                slots
                    .iter()
                    .map(|sl| names[val(sl) as usize].clone())
                    .collect::<Vec<Sym>>(),
            ))
        };
        if self.slots.len() > FLAT_KEY {
            return ask(&self.slots);
        }
        let mut key = [u32::MAX; FLAT_KEY];
        for (i, sl) in self.slots.iter().enumerate() {
            key[i] = val(sl);
        }
        if let Some(&t) = self.memo.get(&key) {
            return t;
        }
        let t = ask(&self.slots);
        if self.memo.len() < LIT_MEMO_CAP {
            self.memo.insert(key, t);
        }
        t
    }
}

/// `tick`: the wall checkpoint handle — a tripped wall abandons the
/// remaining subtree (the partial output is discarded wholesale by the
/// caller, so the abort point never shapes a task).
fn for_each_binding(
    params: &[(Sym, Sym)],
    domains: &[Vec<Sym>],
    static_lits: &[(Sym, Vec<Term>)],
    init_atom_set: &HashSet<(Sym, Vec<Sym>)>,
    tick: &mut WallTick,
    mcv: bool,
    // The binding as domain indexes, one a parameter, and the map on demand.
    mut f: impl FnMut(&[u32], &mut LazyBinding),
) {
    if domains.iter().any(|d| d.is_empty()) {
        return;
    }
    // Literals decidable DURING enumeration: every variable is a parameter.
    // Literals with quantified/unknown variables stay the caller's
    // post-filter; literals over constants only decide the whole action
    // here, once.
    let param_pos = |v: &Sym| params.iter().position(|(pv, _)| pv == v);
    let mut enum_lits: Vec<&(Sym, Vec<Term>)> = Vec::new();
    for lit in static_lits {
        let mut any_var = false;
        let mut all_known = true;
        for t in &lit.1 {
            if let Term::Var(v) = t {
                any_var = true;
                if param_pos(v).is_none() {
                    all_known = false; // quantified/unknown var: post-check only
                }
            }
        }
        match (any_var, all_known) {
            (true, true) => enum_lits.push(lit),
            // fully ground literal: decide the whole action here
            (false, true)
                if !init_atom_set
                    .contains(&(lit.0.clone(), subst_args(&lit.1, &HashMap::new()))) =>
            {
                return;
            }
            _ => {} // not decidable during enumeration; the caller's post-filter has it
        }
    }
    // INTEGERS (0.32 Lane G). The recursion used to keep a variable ->
    // object map current at every node and ask each literal by building
    // its atom, strings and all; on a task that is mostly real ops that
    // was the grounder's time (labyrinth 16 by the fixpoint rounds: 27 s,
    // three quarters of it allocation, copying and hashing of strings).
    // Now a node holds object ids, a literal is asked by integer key, and
    // the map is built at a leaf that reads it. What is visited, and in
    // what order, is unchanged.
    let mut objs = FlatObjs::default();
    let oid: Vec<Vec<u32>> = domains
        .iter()
        .map(|d| d.iter().map(|o| objs.id(o)).collect())
        .collect();
    let mut checks: Vec<LitCheck> = enum_lits
        .iter()
        .map(|lit| LitCheck {
            lit,
            slots: lit
                .1
                .iter()
                .map(|t| match t {
                    Term::Var(v) => {
                        FlatSlot::Param(param_pos(v).expect("enum_lits vars are params"))
                    }
                    Term::Const(c) => FlatSlot::Const(objs.id(c)),
                })
                .collect(),
            memo: FxHashMap::default(),
        })
        .collect();
    // For each enumerable literal (its index in `checks`): the visit-order
    // level where it becomes fully bound (identity order reproduces the
    // historical `lits_at`).
    let levels_for = |order: &[usize]| -> Vec<Vec<usize>> {
        let mut lits_at: Vec<Vec<usize>> = vec![Vec::new(); params.len()];
        for (ci, lit) in enum_lits.iter().enumerate() {
            let mut level = 0usize;
            for t in &lit.1 {
                if let Term::Var(v) = t {
                    let p = param_pos(v).expect("enum_lits vars are params");
                    let at = order.iter().position(|&q| q == p).expect("order is total");
                    level = level.max(at);
                }
            }
            lits_at[level].push(ci);
        }
        lits_at
    };
    let mut lazy = LazyBinding {
        map: HashMap::new(),
        valid: false,
    };
    let mut cur = vec![0u32; params.len()];
    let mut idx = vec![0u32; params.len()];

    if mcv {
        if let Some(order) = mcv_order(params, domains, &enum_lits) {
            let lits_at = levels_for(&order);
            // Per-level CANDIDATE LISTS (0.24 Phase 6 — the hash-join
            // lever, landed on the blockers decode's cheaper gates after
            // the 0.23 org-synth refusal): at a level where a literal
            // becomes fully bound, the values of this level's parameter
            // that can satisfy that literal are exactly the atom set's
            // values at the parameter's positions, keyed by the bound
            // positions — so the recursion iterates candidates instead of
            // the whole domain. The all-large-domain literal shape this
            // collapses is slitherlink's `CELL-EDGE ?c1 ?c2 ?n1 ?n2`
            // (nodes²·cells² product, ~one edge per node pair) and
            // folding's coordinate statics — literals MCV ordering alone
            // cannot help, because every variable is big and the literal
            // only binds at the leaf. Sound and BYTE-IDENTICAL by
            // construction: a candidate list only skips values this
            // level's own membership check would reject, the survivor set
            // is unchanged, and the sort-back below already fixes
            // emission order (the same argument that makes MCV itself
            // byte-safe; tests/mcv_ground.rs carries the battery).
            // `FF_NO_JOIN_INDEX=1` restores the plain domain walk.
            let jindex = if std::env::var("FF_NO_JOIN_INDEX").is_err() {
                let lit_refs: Vec<Vec<&(Sym, Vec<Term>)>> = lits_at
                    .iter()
                    .map(|l| l.iter().map(|&ci| enum_lits[ci]).collect())
                    .collect();
                build_level_index(params, domains, &order, &lit_refs, init_atom_set, &mut objs)
            } else {
                Vec::new()
            };
            // Survivors as DECLARATION-ORDER domain-index tuples; the
            // recursion itself walks the permuted order.
            #[allow(clippy::too_many_arguments)]
            fn mrec(
                j: usize,
                order: &[usize],
                oid: &[Vec<u32>],
                lits_at: &[Vec<usize>],
                checks: &mut [LitCheck],
                jindex: &[Option<LevelIndex>],
                names: &[Sym],
                init: &HashSet<(Sym, Vec<Sym>)>,
                cur: &mut [u32],
                idx: &mut [u32],
                tick: &mut WallTick,
                out: &mut Vec<Vec<u32>>,
            ) -> bool {
                if tick.tripped() {
                    return false;
                }
                if j == order.len() {
                    if tick.over_cap() {
                        return false;
                    }
                    out.push(idx.to_vec());
                    return true;
                }
                let p = order[j];
                if let Some(li) = jindex.get(j).and_then(|x| x.as_ref()) {
                    // Candidate walk: only values the indexed literal
                    // admits under the current bound-position key. The
                    // full lits_at check still runs per candidate (other
                    // same-level literals must hold too).
                    let key: Vec<u32> = li
                        .key_slots
                        .iter()
                        .map(|sl| match sl {
                            FlatSlot::Param(q) => cur[*q],
                            FlatSlot::Const(c) => *c,
                        })
                        .collect();
                    for &di in li.map.get(&key).map(Vec::as_slice).unwrap_or(&[]) {
                        cur[p] = oid[p][di as usize];
                        idx[p] = di;
                        let mut ok = true;
                        for &ci in &lits_at[j] {
                            if !checks[ci].holds(cur, names, init) {
                                ok = false;
                                break;
                            }
                        }
                        if ok
                            && !mrec(
                                j + 1,
                                order,
                                oid,
                                lits_at,
                                checks,
                                jindex,
                                names,
                                init,
                                cur,
                                idx,
                                tick,
                                out,
                            )
                        {
                            return false;
                        }
                    }
                    return true;
                }
                for di in 0..oid[p].len() {
                    cur[p] = oid[p][di];
                    idx[p] = di as u32;
                    let mut ok = true;
                    for &ci in &lits_at[j] {
                        if !checks[ci].holds(cur, names, init) {
                            ok = false;
                            break;
                        }
                    }
                    if ok
                        && !mrec(
                            j + 1,
                            order,
                            oid,
                            lits_at,
                            checks,
                            jindex,
                            names,
                            init,
                            cur,
                            idx,
                            tick,
                            out,
                        )
                    {
                        return false;
                    }
                }
                true
            }
            let mut survivors: Vec<Vec<u32>> = Vec::new();
            mrec(
                0,
                &order,
                &oid,
                &lits_at,
                &mut checks,
                &jindex,
                &objs.names,
                init_atom_set,
                &mut cur,
                &mut idx,
                tick,
                &mut survivors,
            );
            if tick.capped {
                return; // over the cap: the caller discards the output wholesale
            }
            // SORT BACK to declaration row-major: emission — and with it the
            // RawOp stream and the fact-intern order — is byte-identical to
            // the plain product's.
            if !sort_survivors(&mut survivors, tick) {
                return; // wall: the caller discards the output wholesale
            }
            for tup in &survivors {
                if tick.tripped() {
                    return; // wall: the caller discards the output wholesale
                }
                lazy.valid = false;
                f(tup, &mut lazy);
            }
            return;
        }
    }

    let identity: Vec<usize> = (0..params.len()).collect();
    let lits_at = levels_for(&identity);
    // Returns false iff the wall tripped — the whole recursion unwinds.
    #[allow(clippy::too_many_arguments)]
    fn rec(
        k: usize,
        oid: &[Vec<u32>],
        lits_at: &[Vec<usize>],
        checks: &mut [LitCheck],
        names: &[Sym],
        init: &HashSet<(Sym, Vec<Sym>)>,
        cur: &mut [u32],
        idx: &mut [u32],
        lazy: &mut LazyBinding,
        tick: &mut WallTick,
        f: &mut impl FnMut(&[u32], &mut LazyBinding),
    ) -> bool {
        if tick.tripped() {
            return false;
        }
        if k == oid.len() {
            if tick.over_cap() {
                return false;
            }
            lazy.valid = false;
            f(idx, lazy);
            return true;
        }
        for di in 0..oid[k].len() {
            cur[k] = oid[k][di];
            idx[k] = di as u32;
            let mut ok = true;
            for &ci in &lits_at[k] {
                if !checks[ci].holds(cur, names, init) {
                    ok = false;
                    break;
                }
            }
            if ok
                && !rec(
                    k + 1,
                    oid,
                    lits_at,
                    checks,
                    names,
                    init,
                    cur,
                    idx,
                    lazy,
                    tick,
                    f,
                )
            {
                return false;
            }
        }
        true
    }
    rec(
        0,
        &oid,
        &lits_at,
        &mut checks,
        &objs.names,
        init_atom_set,
        &mut cur,
        &mut idx,
        &mut lazy,
        tick,
        &mut f,
    );
}

/// Sort the MCV enumeration's surviving index tuples, UNDER THE WALL (the
/// 0.31 cut). This was one `sort_unstable()` with no clock in it, and it is
/// the place the grounder stopped honouring its wall: folding i5 collects its
/// survivors by 40 s of a 60 s wall, far past the box's memory, and the sort
/// over a swapped `Vec<Vec<u32>>` then ran to 257 s before the next counted
/// binding could look at the clock (the Phase 0.6 receipt's 220 s). Runs are
/// sorted as before and merged bottom-up with a clock read every run and
/// every 256 moves (a move of a swapped-out tuple is a page fault, not a
/// nanosecond: at 2^14 moves a read, organic-synthesis i6 still ran 96 s
/// over). The tuples are distinct bindings, so the order is the
/// one `sort_unstable` gave -- emission stays byte-identical. `false` = the
/// wall tripped; the tuples are gone and the caller discards its output.
fn sort_survivors(v: &mut Vec<Vec<u32>>, tick: &mut WallTick) -> bool {
    const RUN: usize = 1 << 14;
    if v.len() <= RUN {
        v.sort_unstable();
        return true;
    }
    for run in v.chunks_mut(RUN) {
        run.sort_unstable();
        if tick.tripped_now() {
            return false;
        }
    }
    let n = v.len();
    let mut src = std::mem::take(v);
    let mut dst: Vec<Vec<u32>> = Vec::with_capacity(n);
    let mut width = RUN;
    let mut moved = 0usize;
    while width < n {
        dst.clear(); // what it held was moved out: empty tuples, nothing to free
        let mut lo = 0;
        while lo < n {
            let mid = (lo + width).min(n);
            let hi = (lo + 2 * width).min(n);
            let (mut i, mut j) = (lo, mid);
            while i < mid || j < hi {
                let from_right = i == mid || (j < hi && src[j] < src[i]);
                let k = if from_right { &mut j } else { &mut i };
                dst.push(std::mem::take(&mut src[*k]));
                *k += 1;
                moved += 1;
                if moved & 0xFF == 0 && tick.tripped_now() {
                    return false;
                }
            }
            lo = hi;
        }
        std::mem::swap(&mut src, &mut dst);
        width *= 2;
    }
    *v = src;
    true
}

/// Phase B (parallelisable): all ground RawOps for a single action.
///
/// `extra_join_lits` / `join_atoms`: the stratified-grounding hook. For a
/// stratum-2 action, `extra_join_lits` are its gating literals (positive
/// preconds on producer-known predicates) and `join_atoms` is init PLUS the
/// atoms stratum 1 actually produced, so the gating literals prune binding
/// subtrees exactly like statics do. Static predicates are disjoint from
/// producer predicates (statics are never added), so checking BOTH literal
/// kinds against the union set is exact. Stratum-1 callers pass `&[]` and
/// the plain init set — byte-identical to the unstratified path.
/// THE FLAT LEAF (0.32 Lane G): a binding's precondition and effect, built
/// from templates compiled once an action instead of by walking the formula
/// with a `String` binding map.
///
/// The string leaf builds every atom of every candidate as `(String,
/// Vec<String>)` -- for the post-filter, for `to_dnf`, for the effect --
/// hashes each with SipHash against the atom set and again into the intern
/// table, and frees it; a sample of labyrinth 10 puts four tenths of the
/// grounding in malloc/free/memmove/memcmp and a tenth in SipHash. A FLAT
/// action (the precondition a conjunction of atoms, negated atoms, object
/// equalities and comparisons; the effect a conjunction of adds, deletes
/// and numeric updates; every variable a parameter; no atom wider than
/// [`FLAT_KEY`]) needs none of it: an atom is a template and the objects'
/// integer ids, and what the string leaf asked of the atom (is it in the
/// atom set, what is its id in this chunk's table) is remembered per
/// template under that integer key. The string atom is built once per
/// distinct atom, at the moment the string leaf would first have interned
/// it, so the table -- and the task -- is the same byte for byte
/// (`benchmarks/ground-diff.py`; `FF_NO_FLAT_GROUND=1` is the hatch).
const FLAT_KEY: usize = 8;
type FlatKey = [u32; FLAT_KEY];

#[derive(Clone)]
enum FlatSlot {
    Param(usize),
    Const(u32),
}

struct FlatTmpl {
    pred: Sym,
    slots: Vec<FlatSlot>,
    /// key -> is the atom in the atom set (asked lazily).
    truth: FxHashMap<FlatKey, bool>,
    /// key -> the atom's id in the chunk's table (interned lazily).
    ids: FxHashMap<FlatKey, u32>,
}

impl FlatTmpl {
    #[inline]
    fn key(&self, vals: &[u32]) -> FlatKey {
        let mut k = [u32::MAX; FLAT_KEY];
        for (i, sl) in self.slots.iter().enumerate() {
            k[i] = match sl {
                FlatSlot::Param(p) => vals[*p],
                FlatSlot::Const(c) => *c,
            };
        }
        k
    }
    fn atom(&self, key: &FlatKey, names: &[Sym]) -> Atom {
        (
            self.pred.clone(),
            key[..self.slots.len()]
                .iter()
                .map(|&i| names[i as usize].clone())
                .collect(),
        )
    }
    #[inline]
    fn truth(&mut self, key: FlatKey, names: &[Sym], set: &HashSet<Atom>) -> bool {
        if let Some(&t) = self.truth.get(&key) {
            return t;
        }
        let t = set.contains(&self.atom(&key, names));
        self.truth.insert(key, t);
        t
    }
    #[inline]
    fn id(&mut self, key: FlatKey, names: &[Sym], tab: &mut AtomIntern) -> u32 {
        if let Some(&i) = self.ids.get(&key) {
            return i;
        }
        let i = tab.id(self.atom(&key, names));
        self.ids.insert(key, i);
        i
    }
}

enum FlatPre {
    /// An atom leaf: template, negated, static (never added), deletable.
    Atom(usize, bool, bool, bool),
    /// An object (in)equality between two slots; `true` = negated.
    Eq(FlatSlot, FlatSlot, bool),
    /// `True`, or a preference (a classical planner ignores it).
    True,
    /// A numeric comparison, substituted as the string leaf does.
    Comp(CompOp, Expr, Expr),
}

enum FlatEff {
    Add(usize),
    Del(usize),
    /// A numeric effect: grounded by `ground_effect` itself.
    Num(Effect),
}

/// Objects and constants by integer id, assigned on first sight.
#[derive(Default)]
struct FlatObjs {
    ids: FxHashMap<Sym, u32>,
    names: Vec<Sym>,
}

impl FlatObjs {
    #[inline]
    fn id(&mut self, o: &Sym) -> u32 {
        if let Some(&i) = self.ids.get(o) {
            return i;
        }
        let i = self.names.len() as u32;
        self.ids.insert(o.clone(), i);
        self.names.push(o.clone());
        i
    }
}

struct FlatAction {
    objs: FlatObjs,
    tmpls: Vec<FlatTmpl>,
    /// The post-filter's literals (templates), in `join_lits` order.
    join: Vec<usize>,
    pre: Vec<FlatPre>,
    eff: Vec<FlatEff>,
}

impl FlatAction {
    /// `None` when the action is not flat (the string leaf has it).
    fn compile(
        action: &Action,
        join_lits: &[(Sym, Vec<Term>)],
        add_predicates: &HashSet<Sym>,
        del_predicates: &HashSet<Sym>,
    ) -> Option<FlatAction> {
        let mut fa = FlatAction {
            objs: FlatObjs::default(),
            tmpls: Vec::new(),
            join: Vec::new(),
            pre: Vec::new(),
            eff: Vec::new(),
        };
        for (p, a) in join_lits {
            let t = fa.tmpl(action, p, a)?;
            fa.join.push(t);
        }
        fa.pre_leaves(action, &action.precond, add_predicates, del_predicates)?;
        fa.eff_leaves(action, &action.effect)?;
        Some(fa)
    }

    fn slot(&mut self, action: &Action, t: &Term) -> Option<FlatSlot> {
        Some(match t {
            Term::Const(c) => FlatSlot::Const(self.objs.id(c)),
            Term::Var(v) => FlatSlot::Param(action.params.iter().position(|(pv, _)| pv == v)?),
        })
    }

    fn tmpl(&mut self, action: &Action, pred: &Sym, args: &[Term]) -> Option<usize> {
        if args.len() > FLAT_KEY {
            return None;
        }
        let mut slots = Vec::with_capacity(args.len());
        for t in args {
            slots.push(self.slot(action, t)?);
        }
        self.tmpls.push(FlatTmpl {
            pred: pred.clone(),
            slots,
            truth: FxHashMap::default(),
            ids: FxHashMap::default(),
        });
        Some(self.tmpls.len() - 1)
    }

    fn pre_leaves(
        &mut self,
        action: &Action,
        f: &Formula,
        add_predicates: &HashSet<Sym>,
        del_predicates: &HashSet<Sym>,
    ) -> Option<()> {
        let atom = |fa: &mut FlatAction, p: &Sym, a: &[Term], neg: bool| -> Option<()> {
            let t = fa.tmpl(action, p, a)?;
            fa.pre.push(FlatPre::Atom(
                t,
                neg,
                !add_predicates.contains(p),
                del_predicates.contains(p),
            ));
            Some(())
        };
        match f {
            Formula::And(fs) => {
                for c in fs {
                    self.pre_leaves(action, c, add_predicates, del_predicates)?;
                }
            }
            Formula::Atom(p, a) => atom(self, p, a, false)?,
            Formula::Eq(x, y) => {
                let (x, y) = (self.slot(action, x)?, self.slot(action, y)?);
                self.pre.push(FlatPre::Eq(x, y, false));
            }
            Formula::Not(inner) => match &**inner {
                Formula::Atom(p, a) => atom(self, p, a, true)?,
                Formula::Eq(x, y) => {
                    let (x, y) = (self.slot(action, x)?, self.slot(action, y)?);
                    self.pre.push(FlatPre::Eq(x, y, true));
                }
                _ => return None,
            },
            Formula::True | Formula::Pref(_, _) => self.pre.push(FlatPre::True),
            Formula::Comp(op, l, r) => self.pre.push(FlatPre::Comp(*op, l.clone(), r.clone())),
            _ => return None,
        }
        Some(())
    }

    fn eff_leaves(&mut self, action: &Action, e: &Effect) -> Option<()> {
        match e {
            Effect::And(es) => {
                for c in es {
                    self.eff_leaves(action, c)?;
                }
            }
            Effect::Add(p, a) => {
                let t = self.tmpl(action, p, a)?;
                self.eff.push(FlatEff::Add(t));
            }
            Effect::Del(p, a) => {
                let t = self.tmpl(action, p, a)?;
                self.eff.push(FlatEff::Del(t));
            }
            Effect::Num(..) => self.eff.push(FlatEff::Num(e.clone())),
            _ => return None,
        }
        Some(())
    }
}

#[allow(clippy::too_many_arguments)]
fn ground_action(
    action: &Action,
    objects_of_type: &HashMap<Sym, Vec<Sym>>,
    init_unary: &FxHashMap<Sym, FxHashSet<Sym>>,
    join_atoms: &HashSet<(Sym, Vec<Sym>)>,
    add_predicates: &HashSet<Sym>,
    del_predicates: &HashSet<Sym>,
    extra_join_lits: &[(Sym, Vec<Term>)],
    dnf_static: bool,
    // Bindings already emitted (fixpoint rounds), each as its parameters'
    // FIRST domain index of the object bound (`DomPos`'s first entry).
    skip_bindings: Option<&FxHashSet<Vec<u32>>>,
    wall: Option<&GroundWall>,
    mcv_threshold: Option<f64>,
    // Bindings this call may hand out (`u64::MAX`: no cap); see `WallTick::cap`.
    cap: u64,
) -> RawChunk {
    let static_lits = static_top_atoms(&action.precond, add_predicates);
    let param_vars: Vec<Sym> = action.params.iter().map(|(v, _)| v.clone()).collect();
    // Restrict each parameter's domain by its STATIC UNARY preconditions before
    // enumerating bindings: a precond `(P ?x)` with P static (never added by any
    // action) means ?x must be an object with `(P ?x)` in init. This avoids
    // enumerating the full cartesian product over an untyped `object` domain
    // (e.g. gripper: 154^3 instead of 150*2*2). The post-filter below still
    // checks every static literal, so the set of ground ops is identical.
    let domains = restricted_domains(action, objects_of_type, init_unary, &static_lits);
    // MCV join ordering (0.22 Phase 7 lever 1): PER-ACTION, priced on the
    // post-restriction typed product — small actions keep the plain
    // recursion (no collect+sort tax), the 2048/sokoban-t class reorders.
    let mcv = mcv_threshold.is_some_and(|t| typed_product(&domains) > t);
    // Gating literals join the static list AFTER the unary-domain restriction
    // above (that map is init-derived; a no-init gating predicate must not
    // clear a domain) but BEFORE enumeration, so they prune subtrees too.
    let mut join_lits = static_lits;
    join_lits.extend(extra_join_lits.iter().cloned());
    let mut out = Vec::new();
    let mut tab = AtomIntern::default();
    // The flat leaf folds static literals as `to_dnf` does under
    // `dnf_static`; with that hatched off the string leaf keeps the action.
    let mut flat = (dnf_static && std::env::var("FF_NO_FLAT_GROUND").is_err())
        .then(|| FlatAction::compile(action, &join_lits, add_predicates, del_predicates))
        .flatten();
    let mut vals: Vec<u32> = Vec::with_capacity(param_vars.len());
    // domain index -> the flat leaf's object id (asked once a value).
    let mut flat_ids: Vec<Vec<u32>> = domains.iter().map(|d| vec![u32::MAX; d.len()]).collect();
    // domain index -> the first index of the same object (a domain may list
    // an object twice): the key `skip_bindings` holds.
    let canon: Vec<Vec<u32>> = if skip_bindings.is_some() {
        domains
            .iter()
            .map(|d| {
                let mut first: FxHashMap<&Sym, u32> = FxHashMap::default();
                d.iter()
                    .enumerate()
                    .map(|(i, o)| *first.entry(o).or_insert(i as u32))
                    .collect()
            })
            .collect()
    } else {
        Vec::new()
    };
    let mut skip_key: Vec<u32> = Vec::with_capacity(param_vars.len());
    let mut tick = WallTick {
        wall,
        n: 0,
        cap,
        capped: false,
    };
    for_each_binding(
        &action.params,
        &domains,
        &join_lits,
        join_atoms,
        &mut tick,
        mcv,
        |idx, lazy| {
            // Fixpoint rounds (0.12 Phase 3): a binding emitted in an earlier
            // round is final — skip it wholesale (its DNF conjuncts came
            // together), so each round pays only for NEW bindings' emission.
            if let Some(skip) = skip_bindings {
                skip_key.clear();
                skip_key.extend(idx.iter().enumerate().map(|(p, &di)| canon[p][di as usize]));
                if skip.contains(skip_key.as_slice()) {
                    return;
                }
            }
            if let Some(fa) = flat.as_mut() {
                // The string leaf below, step for step, on integer keys.
                vals.clear();
                for (p, &di) in idx.iter().enumerate() {
                    let slot = &mut flat_ids[p][di as usize];
                    if *slot == u32::MAX {
                        *slot = fa.objs.id(&domains[p][di as usize]);
                    }
                    vals.push(*slot);
                }
                let FlatAction {
                    objs,
                    tmpls,
                    join,
                    pre,
                    eff,
                } = fa;
                // the post-filter
                for &t in join.iter() {
                    let k = tmpls[t].key(&vals);
                    if !tmpls[t].truth(k, &objs.names, join_atoms) {
                        return;
                    }
                }
                // the precondition: one conjunct, or statically false
                let mut pos: Vec<(usize, FlatKey)> = Vec::new();
                let mut neg: Vec<(usize, FlatKey)> = Vec::new();
                let mut num_pre: Vec<RawNumPre> = Vec::new();
                let val = |sl: &FlatSlot| match sl {
                    FlatSlot::Param(p) => vals[*p],
                    FlatSlot::Const(c) => *c,
                };
                for leaf in pre.iter() {
                    if dnf_wall_hit() {
                        return;
                    }
                    match leaf {
                        FlatPre::True => {}
                        FlatPre::Eq(x, y, negated) => {
                            if (val(x) == val(y)) == *negated {
                                return;
                            }
                        }
                        FlatPre::Comp(op, l, r) => {
                            let b = lazy.get(&action.params, &domains, idx);
                            num_pre.push((*op, subst_expr(l, b), subst_expr(r, b)));
                        }
                        FlatPre::Atom(t, negated, is_static, deletable) => {
                            let k = tmpls[*t].key(&vals);
                            if *is_static {
                                let truth = tmpls[*t].truth(k, &objs.names, join_atoms);
                                match (truth, *negated) {
                                    (false, false) => return,
                                    (false, true) => continue,
                                    (true, false) if !deletable => continue,
                                    (true, true) if !deletable => return,
                                    _ => {}
                                }
                            }
                            if *negated {
                                neg.push((*t, k));
                            } else {
                                pos.push((*t, k));
                            }
                        }
                    }
                }
                // the effect, interned first as the string leaf does
                let mut add_ids: Vec<u32> = Vec::new();
                let mut del_ids: Vec<u32> = Vec::new();
                let mut num: Vec<RawNumEff> = Vec::new();
                for e in eff.iter() {
                    if let FlatEff::Num(ne) = e {
                        let mut r = REff {
                            add: vec![],
                            del: vec![],
                            num: vec![],
                            cond: vec![],
                        };
                        let b = lazy.get(&action.params, &domains, idx);
                        ground_effect(ne, b, objects_of_type, &empty_conj(), &mut r, None);
                        num.append(&mut r.num);
                    }
                }
                for e in eff.iter() {
                    if let FlatEff::Add(t) = e {
                        let k = tmpls[*t].key(&vals);
                        add_ids.push(tmpls[*t].id(k, &objs.names, &mut tab));
                    }
                }
                for e in eff.iter() {
                    if let FlatEff::Del(t) = e {
                        let k = tmpls[*t].key(&vals);
                        del_ids.push(tmpls[*t].id(k, &objs.names, &mut tab));
                    }
                }
                let (n_pos, n_neg, n_add) =
                    (pos.len() as u32, neg.len() as u32, add_ids.len() as u32);
                let mut lits =
                    Vec::with_capacity(pos.len() + neg.len() + add_ids.len() + del_ids.len());
                for (t, k) in pos.into_iter().chain(neg) {
                    lits.push(tmpls[t].id(k, &objs.names, &mut tab));
                }
                lits.extend_from_slice(&add_ids);
                lits.extend_from_slice(&del_ids);
                let mut display = String::with_capacity(
                    action.name.len()
                        + idx
                            .iter()
                            .enumerate()
                            .map(|(p, &di)| domains[p][di as usize].len() + 1)
                            .sum::<usize>(),
                );
                display.push_str(&action.name);
                for (p, &di) in idx.iter().enumerate() {
                    display.push(' ');
                    display.push_str(&domains[p][di as usize]);
                }
                out.push(RawOp {
                    display,
                    lits,
                    n_pos,
                    n_neg,
                    n_add,
                    num_pre,
                    num,
                    cond: CondRows::default(),
                    multi: false,
                    monitored: action.monitored,
                    tab: 0,
                });
                return;
            }
            // The enumeration already pruned on every static literal decidable
            // during binding; this post-filter keeps the remainder (literals
            // with quantified/unknown variables) AND stays the semantic oracle
            // for the pruning — the surviving set is identical by construction.
            let b = lazy.get(&action.params, &domains, idx);
            for (p, a) in &join_lits {
                let ga = subst_args(a, b);
                if !join_atoms.contains(&(p.clone(), ga)) {
                    return;
                }
            }
            let stx = DnfStatics {
                init: join_atoms,
                add_preds: add_predicates,
                del_preds: del_predicates,
            };
            let st = dnf_static.then_some(&stx);
            let dnf = to_dnf(&action.precond, b, false, objects_of_type, st);
            if dnf.is_empty() {
                return; // the precondition is statically false: no op, nothing to ground
            }
            let multi = dnf.len() > 1;
            let mut eff = REff {
                add: vec![],
                del: vec![],
                num: vec![],
                cond: vec![],
            };
            ground_effect(
                &action.effect,
                b,
                objects_of_type,
                &empty_conj(),
                &mut eff,
                st,
            );
            let args: Vec<Sym> = param_vars.iter().map(|v| b[v].clone()).collect();
            let display = if args.is_empty() {
                action.name.clone()
            } else {
                format!("{} {}", action.name, args.join(" "))
            };
            // Pack: the effect once a binding, shared by every DNF conjunct.
            let n_add = eff.add.len() as u32;
            let eff_ids: Vec<u32> = eff
                .add
                .into_iter()
                .chain(eff.del)
                .map(|a| tab.id(a))
                .collect();
            let mut cond = CondRows::default();
            for rc in eff.cond {
                cond.push(rc, &mut tab);
            }
            for conj in dnf {
                let (n_pos, n_neg) = (conj.pos.len() as u32, conj.neg.len() as u32);
                let mut lits = Vec::with_capacity((n_pos + n_neg) as usize + eff_ids.len());
                lits.extend(conj.pos.into_iter().chain(conj.neg).map(|a| tab.id(a)));
                lits.extend_from_slice(&eff_ids);
                out.push(RawOp {
                    display: display.clone(),
                    lits,
                    n_pos,
                    n_neg,
                    n_add,
                    num_pre: conj.num,
                    num: eff.num.clone(),
                    cond: cond.clone(),
                    multi,
                    monitored: action.monitored,
                    tab: 0,
                });
            }
        },
    );
    if tick.capped {
        return RawChunk {
            capped: true,
            ..Default::default()
        };
    }
    RawChunk {
        ops: out,
        atoms: tab.finish(),
        capped: false,
    }
}

/// THE HEAP PROFILE BY FIELD (0.32 Lane G, `FF_GROUND_DEBUG=1`): the bytes
/// Phase B's candidate ops hold on the heap when enumeration ends, named by
/// the field that owns them, and the allocations behind them (the allocator
/// rounds each to 16 bytes, so the count is its own cost). A walk over
/// capacities: exact for what the ops own, silent about the allocator's
/// slack. This is the receipt that named the string form's fat field
/// (`probes-0.32/ground/`): caldera 3, 8.4 GB in 235M allocations, 44 % of
/// it positive-precondition atoms. Never affects the grounding.
fn raw_bytes_debug(raws: &[RawOp], tabs: &[Vec<Atom>]) {
    if std::env::var("FF_GROUND_DEBUG").is_err() {
        return;
    }
    use std::mem::size_of;
    // (bytes, allocations)
    type Acc = (usize, usize);
    fn flat<T>(acc: &mut Acc, v: &Vec<T>) {
        if v.capacity() > 0 {
            acc.0 += v.capacity() * size_of::<T>();
            acc.1 += 1;
        }
    }
    let mut f: [(&str, Acc); 8] = [
        ("display", (0, 0)),
        ("literals (pos|neg|add|del)", (0, 0)),
        ("pre num", (0, 0)),
        ("eff num", (0, 0)),
        ("cond literals", (0, 0)),
        ("cond rows", (0, 0)),
        ("cond num", (0, 0)),
        ("atom tables (the strings)", (0, 0)),
    ];
    let mut rows = 0usize;
    for r in raws {
        if r.display.capacity() > 0 {
            f[0].1 .0 += r.display.capacity();
            f[0].1 .1 += 1;
        }
        flat(&mut f[1].1, &r.lits);
        flat(&mut f[2].1, &r.num_pre);
        flat(&mut f[3].1, &r.num);
        flat(&mut f[4].1, &r.cond.lits);
        flat(&mut f[5].1, &r.cond.rows);
        flat(&mut f[6].1, &r.cond.nums);
        rows += r.cond.len();
    }
    let mut n_atoms = 0usize;
    for tab in tabs {
        flat(&mut f[7].1, tab);
        n_atoms += tab.len();
        for (p, a) in tab {
            let acc = &mut f[7].1;
            acc.0 += p.capacity() + a.capacity() * size_of::<Sym>();
            acc.1 += (p.capacity() > 0) as usize + (a.capacity() > 0) as usize;
            for x in a {
                acc.0 += x.capacity();
                acc.1 += (x.capacity() > 0) as usize;
            }
        }
    }
    let total: usize = f.iter().map(|x| x.1 .0).sum::<usize>() + std::mem::size_of_val(raws);
    let allocs: usize = f.iter().map(|x| x.1 .1).sum();
    eprintln!(
        "ground raw: {} candidate ops, {} conditional-effect rows, {} atoms in {} tables, \
         {} bytes owned in {} allocations, resident {}",
        raws.len(),
        rows,
        n_atoms,
        tabs.len(),
        total,
        allocs,
        crate::mem::resident_bytes().map_or("?".to_string(), |b| b.to_string())
    );
    for (name, (bytes, n)) in f {
        if bytes > 0 {
            eprintln!(
                "ground raw:   {:<30} {:>14} bytes {:>5.1} %  {:>11} allocations",
                name,
                bytes,
                100.0 * bytes as f64 / total.max(1) as f64,
                n
            );
        }
    }
}

// ----- sequential interner for phase C -------------------------------------

struct Interner {
    fact_id: FxHashMap<(Sym, Vec<Sym>), u32>,
    fact_names: Vec<String>,
    fluent_id: FxHashMap<(Sym, Vec<Sym>), u32>,
}
impl Interner {
    fn fact(&mut self, key: &(Sym, Vec<Sym>)) -> u32 {
        if let Some(&id) = self.fact_id.get(key) {
            return id;
        }
        let id = self.fact_names.len() as u32;
        let disp = if key.1.is_empty() {
            format!("({})", key.0)
        } else {
            format!("({} {})", key.0, key.1.join(" "))
        };
        self.fact_names.push(disp);
        self.fact_id.insert(key.clone(), id);
        id
    }
    fn fluent(&mut self, name: &str, args: &[Sym]) -> u32 {
        let key = (name.to_string(), args.to_vec());
        if let Some(&id) = self.fluent_id.get(&key) {
            return id;
        }
        let id = self.fluent_id.len() as u32;
        self.fluent_id.insert(key, id);
        id
    }
    fn resolve_expr(&mut self, e: &Expr, reads: &mut Vec<u32>) -> NExpr {
        match e {
            Expr::Num(n) => NExpr::Num(*n),
            Expr::Fluent(f, a) => {
                let args: Vec<Sym> = a
                    .iter()
                    .map(|t| match t {
                        Term::Const(c) => c.clone(),
                        Term::Var(v) => v.clone(),
                    })
                    .collect();
                let id = self.fluent(f, &args);
                reads.push(id);
                NExpr::Fluent(id)
            }
            Expr::Add(x, y) => NExpr::Add(
                Box::new(self.resolve_expr(x, reads)),
                Box::new(self.resolve_expr(y, reads)),
            ),
            Expr::Sub(x, y) => NExpr::Sub(
                Box::new(self.resolve_expr(x, reads)),
                Box::new(self.resolve_expr(y, reads)),
            ),
            Expr::Mul(x, y) => NExpr::Mul(
                Box::new(self.resolve_expr(x, reads)),
                Box::new(self.resolve_expr(y, reads)),
            ),
            Expr::Div(x, y) => NExpr::Div(
                Box::new(self.resolve_expr(x, reads)),
                Box::new(self.resolve_expr(y, reads)),
            ),
            Expr::Neg(x) => NExpr::Neg(Box::new(self.resolve_expr(x, reads))),
        }
    }
}

/// A mid-form operator: fact ids interned, numeric resolved, neg still string.
#[allow(clippy::type_complexity)]
struct MidOp {
    display: String,
    pre_pos: Vec<u32>,
    neg: Vec<(Sym, Vec<Sym>)>,
    pre_num: Vec<NumPre>,
    add: Vec<u32>,
    del: Vec<u32>,
    add_atoms: Vec<(Sym, Vec<Sym>)>,
    del_atoms: Vec<(Sym, Vec<Sym>)>,
    num_eff: Vec<NumEff>,
    reads: Vec<u32>,
    /// interned conditional effects (negative conditions checked directly at
    /// apply time, so they need no complementary-fact compilation)
    cond: Vec<CondEff>,
    /// per-conditional-effect (add_atoms, del_atoms) — kept for complementary
    /// toggling of negated facts in the final-op pass
    cond_atoms: Vec<CondAtoms>,
    /// this op applies the shared monitor block (0.8 Phase 2)
    monitored: bool,
}

/// A conditional effect's `(add_atoms, del_atoms)` string form, kept for
/// complementary-fact toggling in the final-op pass.
type CondAtoms = (Vec<(Sym, Vec<Sym>)>, Vec<(Sym, Vec<Sym>)>);

/// Intern one string-form conditional effect (shared by the per-op Phase-C
/// loop and the shared monitor block). Returns the interned [`CondEff`] plus
/// its [`CondAtoms`]. Condition reads are NOT recorded as op reads: an
/// undefined fluent in a condition means it simply won't fire.
fn intern_cond(intern: &mut Interner, rc: &RCondEff) -> (CondEff, CondAtoms) {
    intern_cond_parts(
        intern,
        rc.cond_pos.iter(),
        rc.cond_neg.iter(),
        &rc.cond_num,
        rc.add.iter(),
        rc.del.iter(),
        &rc.num,
    )
}

/// [`intern_cond`] over borrowed atoms, whatever holds them (a string-form
/// row, or a packed row's atom-table entries). The intern ORDER is the
/// contract -- condition, then adds, dels, numerics -- since first reference
/// is what numbers a fact.
fn intern_cond_parts<'a>(
    intern: &mut Interner,
    cond_pos: impl Iterator<Item = &'a Atom>,
    cond_neg: impl Iterator<Item = &'a Atom>,
    rc_cond_num: &[RawNumPre],
    add: impl Iterator<Item = &'a Atom>,
    del: impl Iterator<Item = &'a Atom>,
    rc_num: &[RawNumEff],
) -> (CondEff, CondAtoms) {
    let cond_pos: Vec<u32> = cond_pos.map(|k| intern.fact(k)).collect();
    let cond_neg: Vec<u32> = cond_neg.map(|k| intern.fact(k)).collect();
    let mut cond_num = Vec::new();
    for (op, l, rr) in rc_cond_num {
        let mut rd = Vec::new();
        let lhs = intern.resolve_expr(l, &mut rd);
        let rhs = intern.resolve_expr(rr, &mut rd);
        cond_num.push(NumPre { op: *op, lhs, rhs });
    }
    let add_atoms: Vec<Atom> = add.cloned().collect();
    let del_atoms: Vec<Atom> = del.cloned().collect();
    let cadd: Vec<u32> = add_atoms.iter().map(|k| intern.fact(k)).collect();
    let cdel: Vec<u32> = del_atoms.iter().map(|k| intern.fact(k)).collect();
    let mut cnum = Vec::new();
    for (op, fname, fargs, val) in rc_num {
        let target = intern.fluent(fname, fargs);
        let mut rd = Vec::new();
        let value = intern.resolve_expr(val, &mut rd);
        cnum.push(NumEff {
            op: *op,
            target,
            value,
        });
    }
    (
        CondEff {
            cond_pos,
            cond_neg,
            cond_num,
            add: cadd,
            del: cdel,
            num: cnum,
        },
        (add_atoms, del_atoms),
    )
}

/// Grounding entry. `ground` does PDDL goal simplification (TRUE/FALSE early
/// exits); `ground_task` forces a Task even for trivial/unreachable goals — for
/// validators that must execute a plan regardless of goal triviality.
///
/// The solve entries (`ground`, `ground_stratified`) fold+compact the fluent
/// space (0.21 Phase 6); the session entry (`ground_fixpoint`) and the
/// validator entry (`ground_task`) keep FULL fluent tables — `set_fluent` on
/// an op-untouched fluent must stay live (the MCP world-edit contract,
/// pinned by session.rs tests).
pub fn ground(domain: &Domain, problem: &Problem, threads: usize) -> Outcome {
    ground_v(domain, problem, threads, false, false, false, true, true)
}

/// Like [`ground_stratified`] with reached-restricted FIXPOINT enumeration
/// (0.12 Phase 3): enumeration cost tracks the REACHABLE op set instead of
/// the typed product (elevator-11 p04: 5.7 GB → 48.8 MB transient). The
/// SURVIVING op set is identical to the other entries, but fact-id
/// first-reference order shifts (doomed candidates are never enumerated, so
/// they no longer intern atoms early) — search tie-breaks move with it,
/// which cost sokoban-t real coverage in the corpus A/B. The corpus solve
/// paths therefore stay on [`ground_stratified`]; the temporal SESSION (the
/// game track) uses this entry, where the memory win is the point and no
/// scoreboard baseline is disturbed. `FF_NO_FIXPOINT_GROUND=1` falls back.
pub fn ground_fixpoint(domain: &Domain, problem: &Problem, threads: usize) -> Outcome {
    ground_v(domain, problem, threads, false, true, true, false, false)
}

/// Like [`ground`], with stratified Phase B (see the block in `ground_v`):
/// actions gated on producer-known predicates ground join-restricted to the
/// atoms stratum 1 produced. Same post-reachability op set and order; fact-id
/// first-reference order may differ from [`ground`], so the classical path
/// stays on the plain entry. This UNWALLED form is the temporal
/// RE-GROUND-FOR-VERIFICATION entry (`temporal::validate`, plus the
/// inspection probes): a plan already found must still be groundable after
/// the wall. The temporal SOLVE paths use [`ground_stratified_walled`].
pub fn ground_stratified(domain: &Domain, problem: &Problem, threads: usize) -> Outcome {
    ground_v(domain, problem, threads, false, true, false, true, false)
}

/// [`ground_stratified`] with the 0.22 grounding wall armed (0.23 Phase 6):
/// the temporal SOLVE entry — temporal.rs's `solve_inner` and tresolve's
/// decomposer — pays the same honest budget exit the plain classical entry
/// does. The 0.22 finding that demanded it: sokoban-t 2008 i21 spent >10
/// minutes in snap grounding against a 30 s wall, because the wall armed
/// ONLY on the plain `ground` entry. The Phase 2 constraints gate composes:
/// a monitor-compiled pair routes through this same entry, so a constrained
/// bindstorm gets the same honest exit. Unarmed `FF_TIME_LIMIT` or
/// `FF_NO_RUNG_WALLCAP=1` ⇒ byte-identical to [`ground_stratified`].
pub fn ground_stratified_walled(domain: &Domain, problem: &Problem, threads: usize) -> Outcome {
    ground_v(domain, problem, threads, false, true, false, true, true)
}

/// Always return the grounded Task (skips goal TRUE/FALSE/undefined verdicts);
/// None only on a fatal empty-type error.
pub fn ground_task(domain: &Domain, problem: &Problem, threads: usize) -> Option<PackedTask> {
    match ground_v(domain, problem, threads, true, false, false, false, false) {
        Outcome::Task(t) => Some(t),
        _ => None,
    }
}

/// Build the `type -> objects` map honoring the type hierarchy (subtypes
/// included; `OBJECT` is every object). Shared by grounding and the PDDL3
/// compiler's forall-preference expansion.
pub fn objects_by_type(domain: &Domain, problem: &Problem) -> HashMap<Sym, Vec<Sym>> {
    let mut type_parent: HashMap<Sym, Sym> = domain.type_parent.iter().cloned().collect();
    let mut all_objects: Vec<(Sym, Sym)> = domain.constants.clone();
    all_objects.extend(problem.objects.iter().cloned());
    let ensure = |ty: &Sym, tp: &mut HashMap<Sym, Sym>| {
        if ty != "OBJECT" && !tp.contains_key(ty) {
            tp.insert(ty.clone(), "OBJECT".to_string());
        }
    };
    for (_, ty) in &all_objects {
        ensure(ty, &mut type_parent);
    }
    for (_, ty) in &domain.type_parent {
        ensure(ty, &mut type_parent);
    }
    let is_sub = |a: &Sym, b: &Sym, tp: &HashMap<Sym, Sym>| -> bool {
        if b == "OBJECT" {
            return true;
        }
        // Hop-bounded walk: the parser rejects cyclic (:types ...) input,
        // but Domain fields are public — a programmatically-built cycle
        // must degrade to "not a subtype", never a hang.
        let mut cur = a.clone();
        let mut hops = 0usize;
        loop {
            if &cur == b {
                return true;
            }
            match tp.get(&cur) {
                Some(p) => cur = p.clone(),
                None => return false,
            }
            hops += 1;
            if hops > tp.len() {
                return false;
            }
        }
    };
    let mut type_names: HashSet<Sym> = type_parent.keys().cloned().collect();
    type_names.insert("OBJECT".to_string());
    let mut objects_of_type: HashMap<Sym, Vec<Sym>> = HashMap::new();
    for tn in &type_names {
        let v: Vec<Sym> = all_objects
            .iter()
            .filter(|(_, oty)| is_sub(oty, tn, &type_parent))
            .map(|(o, _)| o.clone())
            .collect();
        objects_of_type.insert(tn.clone(), v);
    }
    objects_of_type
}

#[allow(clippy::too_many_arguments)]
fn ground_v(
    domain: &Domain,
    problem: &Problem,
    threads: usize,
    validate: bool,
    stratified: bool,
    fixpoint: bool,
    fold_fluents: bool,
    walled: bool,
) -> Outcome {
    // A declared memory budget arms the same checkpoint (0.28 Lane M) -- on
    // EVERY entry, like the per-call budget below and for its reason: `arm`
    // is live only inside bounded work, and bounded work is where the
    // validator entry is no longer "a plan found is a plan": since Lane S the
    // scorer grounds BEFORE the chase, as optional work on a banked row, and
    // pipesworld-complex i16 took that grounding from 0.2 GB to 6.4 with the
    // plan in hand and this wall looking the other way. Outside a scope the
    // validator still grounds a found plan's task whatever it costs.
    let mem = crate::mem::MemWall::arm();
    if mem.hit() {
        // Already over (or this scope already tripped): refuse at the door.
        // The setup below is seconds and hundreds of MB before the first
        // binding is counted.
        if std::env::var("FF_WALL_DEBUG").is_ok() {
            eprintln!("wall: grounding MEMORY checkpoint at entry (no task, no verdict)");
        }
        return Outcome::WallExhausted(
            "memory budget reached before grounding began (FF_MEM_BUDGET_GB): \
             no task grounded, no verdict"
                .into(),
        );
    }
    // ---- type system ----
    let objects_of_type = objects_by_type(domain, problem);

    // Empty types are TOLERATED (standard PDDL): a predicate, function, or action
    // parameterized by a type with no objects simply grounds to zero instances.
    // This lets a problem use a SUBSET of a broad "universal" domain's types (e.g.
    // a smithing contract that declares no building `slot`s) without the whole task
    // failing — important for decomposing one big domain into many sub-tasks.
    // (The `EmptyType` outcome is retained for callers but no longer raised here.)

    let mut add_predicates: HashSet<Sym> = HashSet::new();
    fn collect_add(e: &Effect, out: &mut HashSet<Sym>) {
        match e {
            Effect::Add(p, _) => {
                out.insert(p.clone());
            }
            Effect::And(v) => v.iter().for_each(|x| collect_add(x, out)),
            // predicates added by conditional/universal effects are NOT static
            // inertia — must recurse so the static-precondition guard does not
            // wrongly prune actions whose precondition reads them.
            Effect::When(_, inner) => collect_add(inner, out),
            Effect::Forall(_, inner) => collect_add(inner, out),
            _ => {}
        }
    }
    for a in &domain.actions {
        collect_add(&a.effect, &mut add_predicates);
    }
    // the shared monitor block's conditional adds are not static inertia either
    for e in &domain.monitors {
        collect_add(e, &mut add_predicates);
    }
    // deleted predicates: the True-side folding guard in `DnfStatics`
    let mut del_predicates: HashSet<Sym> = HashSet::new();
    fn collect_del(e: &Effect, out: &mut HashSet<Sym>) {
        match e {
            Effect::Del(p, _) => {
                out.insert(p.clone());
            }
            Effect::And(v) => v.iter().for_each(|x| collect_del(x, out)),
            Effect::When(_, inner) => collect_del(inner, out),
            Effect::Forall(_, inner) => collect_del(inner, out),
            _ => {}
        }
    }
    for a in &domain.actions {
        collect_del(&a.effect, &mut del_predicates);
    }
    for e in &domain.monitors {
        collect_del(e, &mut del_predicates);
    }
    let init_atom_set: HashSet<(Sym, Vec<Sym>)> = problem.init_atoms.iter().cloned().collect();
    // predicate -> objects appearing in a unary init atom `(P o)`, for static
    // parameter-domain restriction in `ground_action`.
    let mut init_unary: FxHashMap<Sym, FxHashSet<Sym>> = FxHashMap::default();
    for (p, args) in &problem.init_atoms {
        if args.len() == 1 {
            init_unary
                .entry(p.clone())
                .or_default()
                .insert(args[0].clone());
        }
    }

    // DNF static resolution (see `DnfStatics`); one env read for all actions.
    let dnf_static = std::env::var("FF_NO_DNF_STATIC").is_err();

    // MCV join ordering (0.22 Phase 7 lever 1); one env read for all
    // actions, priced per action inside `ground_action`. `FF_NO_MCV_JOIN=1`
    // is the hatch; the default threshold keeps every small action on the
    // untouched plain recursion.
    let mcv_threshold: Option<f64> = std::env::var("FF_NO_MCV_JOIN")
        .is_err()
        .then(|| env_f64("FF_MCV_THRESHOLD", 1e6));

    // ---- Phase B: parallel per-action grounding (optionally stratified) ----
    //
    // Stratified grounding (opt-in via `ground_stratified`; the temporal snap
    // path uses it): an action whose precondition is gated on a PRODUCER-KNOWN
    // predicate — dynamic, zero init atoms, added only by stratum-1 actions —
    // grounds in a second pass, join-restricted to the atoms stratum 1
    // actually produced. The motivating case is the snap compilation's END
    // actions: BOARD-END's 5-ary RUNNING-BOARD token otherwise enumerates the
    // full typed space (elevator-08-t p22: 470k raw candidates, ~40 s and
    // ~8 GB transient, OOM under parallel jobs) when the only atoms that can
    // ever hold are the ones its START mints. The post-reachability op SET is
    // identical (reachability already killed producer-less candidates — this
    // just never enumerates them); raw-op ORDER is preserved by splicing each
    // action's ops back at its original index. Fact-id FIRST-REFERENCE order
    // can shift (a dropped candidate no longer mints its atoms early), which
    // is why the classical path keeps this off — its exact fixtures pin
    // today's ids. `FF_NO_STRAT_GROUND=1` disables for A/B measurement.
    let n_actions = domain.actions.len();
    // The grounding wall checkpoint (0.22 Phase 2 lever 1), armed on the
    // SOLVE entries only — `walled`: the plain classical `ground` and,
    // since 0.23 Phase 6, the temporal solve-side `ground_stratified_walled`
    // (the sokoban-t 2008 i21 receipt: >10 minutes of snap grounding
    // against a 30 s wall). The validator entry must still ground a found
    // plan's task after the wall (a plan found is a plan, never
    // discarded), and the session entry keeps its own budget discipline
    // (0.23's tier). Unarmed `FF_TIME_LIMIT` or `FF_NO_RUNG_WALLCAP=1` ⇒
    // `None` ⇒ byte-identical enumeration.
    //
    // 0.28: the PER-CALL budget (`Options::wall_ms` / `should_continue`)
    // arms the same checkpoint on every entry, `walled` or not, and is NOT
    // subject to `FF_NO_RUNG_WALLCAP` — that hatch governs the env wall, and
    // a budget the caller passed in code outranks it. This is the half
    // `max_evaluated` never bounded: a cap on evaluated STATES cannot stop
    // an enumeration that has not produced a state yet.
    let budget = crate::search::call_budget();
    let env_wall = (walled && crate::search::rung_wallcap_on())
        .then(crate::search::wall_deadline)
        .flatten();
    let deadline = crate::search::sooner_deadline(env_wall, budget.deadline);
    let gwall: Option<GroundWall> = (deadline.is_some() || budget.cancel.is_some() || mem.armed())
        .then(|| GroundWall {
            deadline,
            cancel: budget.cancel.clone(),
            tripped: std::sync::atomic::AtomicBool::new(false),
            mem,
            mem_tripped: std::sync::atomic::AtomicBool::new(false),
        });
    // Threshold-routed fixpoint (0.22 Phase 7 lever 2): the PLAIN solve
    // entry routes into the fixpoint enumeration below when any action's
    // post-restriction typed product exceeds `FF_FIXPOINT_THRESHOLD`
    // (default 1e13) — organic-synthesis's all-dynamic precondition
    // predicates finally give the join something to hold (static
    // pruning has nothing there; the 0.21 receipt stands: memory flat,
    // time is the wall). 1e13, not the scoped 1e8: ground-audit.py's
    // first sweep found currently-SOLVED products up to 1.62e12
    // (data-network's PROCESS), so any lower bar re-routes solved
    // domains — the recorded sokoban-t regression class — and caldera
    // (6.4e10) therefore stays UNROUTED this cycle, its pot forfeited
    // to a selectivity-aware gate. Fact-id first-reference order
    // shifts ONLY for tasks that today ground NOTHING inside the
    // budget — vacuous —
    // and benchmarks/ground-audit.py asserts every currently-solved
    // domain on all thirteen boards sits BELOW the threshold (agricola,
    // 246,879 plain-path ops, is the named near-threshold negative
    // control). The temporal entries keep their own routing (`stratified`
    // snap, `fixpoint` session); the validator entry never routes.
    let routed_fixpoint = !fixpoint
        && !validate
        && !stratified
        && std::env::var("FF_NO_FIXPOINT_GROUND").is_err()
        && {
            let thr = env_f64("FF_FIXPOINT_THRESHOLD", 1e13);
            let max_product = domain
                .actions
                .iter()
                .map(|a| {
                    let sl = static_top_atoms(&a.precond, &add_predicates);
                    typed_product(&restricted_domains(a, &objects_of_type, &init_unary, &sl))
                })
                .fold(0.0f64, f64::max);
            let hit = max_product > thr;
            if hit && std::env::var("FF_WALL_DEBUG").is_ok() {
                eprintln!(
                    "ground: fixpoint route armed (max post-restriction typed \
                     product {max_product:.3e} > {thr:.0e})"
                );
            }
            hit
        };
    // Reached-restricted FIXPOINT grounding (0.12 Phase 3, temporal entry
    // + the Phase 7 route above, `FF_NO_FIXPOINT_GROUND=1` falls back):
    // every action joins its positive dynamic top-level literals against the
    // atoms REACHED so far (init + emitted ops' adds), rounds to fixpoint,
    // bindings deduped across rounds. Enumeration cost tracks the REACHABLE
    // op set instead of the typed product — elevator-11 p04 enumerated ~100×
    // its reachable set (158 s, 11.1 GB transient for a 16.7k-op task).
    // Subsumes the producer-known stratification (RUNNING-* literals are
    // dynamic literals like any other). Dense-reachable domains (the bazaar
    // fixture: 197k of 211k candidates real) pay only the round overhead.
    // MCV stays active INSIDE each round's enumeration, and within-round
    // emission keeps the sort-back (the composition tests/mcv_ground.rs).
    // The atom tables the candidate ops index (`RawOp::tab`), one per
    // `ground_action` call that returned ops.
    let mut tabs: Vec<Vec<Atom>> = Vec::new();
    // SEMI-NAIVE ROUNDS (0.32 Lane G; `FF_NO_SEMINAIVE=1` is the hatch). A
    // round used to re-enumerate every action against everything reached
    // and throw away the bindings it had already emitted: the work was
    // rounds x task, and a chain domain has many rounds (openstacks 29:
    // 0.8 s on the plain route, 13.7 s here). A binding that is NEW in a
    // round must match at least one of its gating literals against an atom
    // that was new in the round before, so from round two on each action
    // is enumerated once per gating literal with THAT literal joined
    // against the new atoms only -- they sit in the join set a second time
    // under a marked predicate name no PDDL can spell, and the literal is
    // renamed to it -- and every other literal against everything reached.
    // The round's new ops are then put in binding order (row-major over
    // the restricted domains), which is the order the full re-enumeration
    // emitted them in: the op stream is the same, op for op.
    let route_rounds_dbg = std::env::var("FF_GROUND_DEBUG").is_ok();
    let run_fixpoint = |tabs: &mut Vec<Vec<Atom>>, canon: bool| -> Vec<RawOp> {
        const MARK: &str = "\u{1}new ";
        let semi = std::env::var("FF_NO_SEMINAIVE").is_err();
        let dyn_lits: Vec<Vec<(Sym, Vec<Term>)>> = domain
            .actions
            .iter()
            .map(|a| gating_top_atoms(&a.precond, &add_predicates))
            .collect();
        // Everything reached, plus (semi-naive) the last round's new atoms
        // again under the marked name.
        let mut reached = init_atom_set.clone();
        let mut delta: Vec<Atom> = Vec::new();
        let mut emitted: Vec<FxHashSet<Vec<u32>>> =
            (0..n_actions).map(|_| FxHashSet::default()).collect();
        let mut per_action: Vec<Vec<RawOp>> = (0..n_actions).map(|_| Vec::new()).collect();
        // Per action, per parameter: object -> its index in the restricted
        // domain (the binding order's key). Built on the first round that
        // needs it.
        let build_dom_pos = || -> Vec<DomPos> {
            domain
                .actions
                .iter()
                .map(|a| {
                    let sl = static_top_atoms(&a.precond, &add_predicates);
                    restricted_domains(a, &objects_of_type, &init_unary, &sl)
                        .iter()
                        .map(|d| {
                            let mut m: FxHashMap<Sym, Vec<u32>> = FxHashMap::default();
                            for (i, o) in d.iter().enumerate() {
                                m.entry(o.clone()).or_default().push(i as u32);
                            }
                            m
                        })
                        .collect()
                })
                .collect()
        };
        let dom_pos: Vec<DomPos> = build_dom_pos();
        let mut round = 0usize;
        loop {
            round += 1;
            // Incremental only while the new atoms are a small part of what
            // is reached: when most of it is new, one literal pass per
            // gating literal finds every binding several times over and the
            // full round is the cheaper one (caldera 12, 924k ops in a few
            // fat rounds: 11.8 s by full rounds, 15.2 s incrementally). The
            // two give the same ops in the same order, so a round is free
            // to choose.
            let incremental = semi && round > 1 && delta.len() * 4 < reached.len();
            let round_t0 = std::time::Instant::now();
            // One job per action -- or, incrementally, per (action, gating
            // literal whose predicate gained an atom last round).
            let jobs: Vec<(usize, Vec<JoinLit>)> = if !incremental {
                (0..n_actions)
                    .map(|ai| (ai, dyn_lits[ai].clone()))
                    .collect()
            } else {
                let new_preds: HashSet<&Sym> = delta.iter().map(|(p, _)| p).collect();
                let mut jobs = Vec::new();
                for (ai, lits) in dyn_lits.iter().enumerate() {
                    for i in 0..lits.len() {
                        if new_preds.contains(&lits[i].0) {
                            let mut marked = lits.clone();
                            marked[i].0 = format!("{MARK}{}", marked[i].0);
                            jobs.push((ai, marked));
                        }
                    }
                }
                jobs
            };
            let chunks: Vec<RawChunk> = par::par_map(&jobs, threads, |(ai, lits)| {
                ground_action(
                    &domain.actions[*ai],
                    &objects_of_type,
                    &init_unary,
                    &reached,
                    &add_predicates,
                    &del_predicates,
                    lits,
                    dnf_static,
                    Some(&emitted[*ai]),
                    gwall.as_ref(),
                    mcv_threshold,
                    u64::MAX,
                )
            });
            let enum_secs = round_t0.elapsed().as_secs_f64();
            let mut next_delta: Vec<Atom> = Vec::new();
            let mut round_ops: Vec<Vec<RawOp>> = (0..n_actions).map(|_| Vec::new()).collect();
            for ((ai, _), chunk) in jobs.iter().zip(chunks) {
                let ai = *ai;
                let RawChunk { ops, atoms, .. } = chunk;
                if ops.is_empty() {
                    continue;
                }
                let tab = tabs.len() as u32;
                // The binding is the display's LAST `n` words. (It was "all
                // but the first" until 0.32, which is not the binding when
                // the action's own name has a space in it: such an op was
                // never recognised as emitted, and came out once a round --
                // pathways-metric-time grounded every op twice.)
                let n_params = domain.actions[ai].params.len();
                // Bindings first emitted by THIS chunk: a binding's DNF
                // conjuncts are several ops with one binding, and all of
                // them are kept; the same binding from a later literal's
                // pass is a repeat, and none are.
                let mut fresh: FxHashSet<Vec<u32>> = FxHashSet::default();
                for mut op in ops {
                    // ... as each word's first index in its parameter's
                    // domain, the key `ground_action` skips by.
                    let words: Vec<&str> = op.display.split_whitespace().collect();
                    let args: Vec<u32> = words[words.len().saturating_sub(n_params)..]
                        .iter()
                        .zip(&dom_pos[ai])
                        .map(|(w, m)| {
                            m.get(*w)
                                .and_then(|l| l.first())
                                .copied()
                                .unwrap_or(u32::MAX)
                        })
                        .collect();
                    if !fresh.contains(&args) {
                        if !emitted[ai].insert(args.clone()) {
                            continue;
                        }
                        fresh.insert(args);
                    }
                    for id in op.add().iter().copied().chain(op.cond.adds()) {
                        let (p, a) = &atoms[id as usize];
                        if add_predicates.contains(p) && reached.insert((p.clone(), a.clone())) {
                            next_delta.push((p.clone(), a.clone()));
                        }
                    }
                    op.tab = tab;
                    round_ops[ai].push(op);
                }
                tabs.push(atoms);
            }
            for (ai, mut ops) in round_ops.into_iter().enumerate() {
                if incremental && !ops.is_empty() {
                    ops = in_binding_order(ops, domain.actions[ai].params.len(), &dom_pos[ai]);
                }
                per_action[ai].extend(ops);
            }
            if route_rounds_dbg {
                eprintln!(
                    "ground round {round}: {} ({} jobs), {} ops so far, {} reached, {} new atoms, {:.2} s ({enum_secs:.2} enumerating)",
                    if incremental { "incremental" } else { "full" },
                    jobs.len(),
                    per_action.iter().map(Vec::len).sum::<usize>(),
                    reached.len(),
                    next_delta.len(),
                    round_t0.elapsed().as_secs_f64()
                );
            }
            if next_delta.is_empty() {
                break;
            }
            if semi {
                for (p, a) in delta.drain(..) {
                    reached.remove(&(format!("{MARK}{p}"), a));
                }
                for (p, a) in &next_delta {
                    reached.insert((format!("{MARK}{p}"), a.clone()));
                }
            }
            delta = next_delta;
        }
        // THE PLAIN ORDER (0.32 Lane G, the overflow route only). Rounds
        // order an action's ops by when they became reachable, and a task
        // whose ops are the plain route's in another order is searched
        // differently: the second A/B (`route-ab2.txt`) gained labyrinth 7,
        // 9 and 13 and lost labyrinth 16 and thoughtful 2 that way, every
        // one of them the same in three passes, none of them grounding
        // time. So an action's ops, all rounds together, are put back in
        // binding order -- the order the plain enumeration emits the same
        // bindings in -- and the route hands the search the plain task.
        if canon {
            for (ai, ops) in per_action.iter_mut().enumerate() {
                let n = domain.actions[ai].params.len();
                *ops = in_binding_order(std::mem::take(ops), n, &dom_pos[ai]);
            }
        }
        per_action.into_iter().flatten().collect::<Vec<RawOp>>()
    };
    let fix_on = std::env::var("FF_NO_FIXPOINT_GROUND").is_err();
    let fixpoint_raws: Option<Vec<RawOp>> =
        (routed_fixpoint || (fixpoint && fix_on)).then(|| run_fixpoint(&mut tabs, false));
    // THE OVERFLOW ROUTE (0.32 Lane G). The plain enumeration keeps every
    // binding its static literals admit; the reachability pass then keeps
    // the few that can ever fire -- caldera 3 keeps 2.1M candidates for
    // 8,497 ops, 44 s and 8 GB before it has a task. The fixpoint
    // enumeration above joins on what is REACHED and grounds that task in a
    // second, but it numbers facts by its own first references and orders
    // an action's ops by the round they became reachable in, so it cannot
    // simply be the default: every task the boards solve would be searched
    // in a different order. So the plain route runs first, as always, under
    // a candidate meter: a task under `FF_FIXPOINT_CANDIDATES` (250,000)
    // bindings an action and in all is grounded exactly as before, byte for
    // byte. One that overflows is abandoned and grounded by the fixpoint
    // enumeration instead. Counts decide, never the clock: deterministic.
    // ON BY DEFAULT since 2026-12-06 (`route-ab5.txt`, 389 instances:
    // gained 14, lost 0). Its first A/B lost labyrinth, where every
    // candidate is a real op: the route then cost twice the plain
    // enumeration and handed the search the ops in another order. The
    // integer enumeration took the time and the plain order (below, in
    // `run_fixpoint`) the rest. `FF_NO_FIXPOINT_OVERFLOW=1` (or
    // `FF_FIXPOINT_OVERFLOW=0`) turns it off.
    let overflow_cap: Option<u64> = (!fixpoint
        && !validate
        && !stratified
        && fix_on
        && std::env::var("FF_FIXPOINT_OVERFLOW").map_or(true, |v| v != "0")
        && std::env::var("FF_NO_FIXPOINT_OVERFLOW").is_err())
    .then(|| env_f64("FF_FIXPOINT_CANDIDATES", 250_000.0) as u64);
    // The plain enumeration; `None` when it passed `cap` (see above).
    let run_plain = |cap: u64, tabs: &mut Vec<Vec<Atom>>| -> Option<Vec<RawOp>> {
        let strat_on = stratified && std::env::var("FF_NO_STRAT_GROUND").is_err();
        let mut gating_of: Vec<Vec<(Sym, Vec<Term>)>> = vec![Vec::new(); n_actions];
        if strat_on {
            // Candidate gating predicates: dynamic, no init atoms, and not added
            // by the shared monitor block (its adds bypass the action lists).
            let mut monitor_adds: HashSet<Sym> = HashSet::new();
            for e in &domain.monitors {
                collect_add(e, &mut monitor_adds);
            }
            let init_preds: HashSet<&Sym> = problem.init_atoms.iter().map(|(p, _)| p).collect();
            let candidates: HashSet<Sym> = add_predicates
                .iter()
                .filter(|p| !init_preds.contains(p) && !monitor_adds.contains(*p))
                .cloned()
                .collect();
            if !candidates.is_empty() {
                let adds_of: Vec<HashSet<Sym>> = domain
                    .actions
                    .iter()
                    .map(|a| {
                        let mut s = HashSet::new();
                        collect_add(&a.effect, &mut s);
                        s
                    })
                    .collect();
                for (ai, a) in domain.actions.iter().enumerate() {
                    gating_of[ai] = gating_top_atoms(&a.precond, &candidates);
                }
                // Fixpoint demotion: a stratum-2 action's gating predicates must
                // be produced ONLY by stratum-1 actions (multi-level chains demote
                // to stratum 1 — correct, just unoptimized).
                loop {
                    let s2_added: HashSet<&Sym> = (0..n_actions)
                        .filter(|&i| !gating_of[i].is_empty())
                        .flat_map(|i| adds_of[i].iter())
                        .collect();
                    let mut changed = false;
                    for g in gating_of.iter_mut() {
                        if !g.is_empty() && g.iter().any(|(p, _)| s2_added.contains(p)) {
                            g.clear();
                            changed = true;
                        }
                    }
                    if !changed {
                        break;
                    }
                }
            }
        }

        let idx1: Vec<usize> = (0..n_actions)
            .filter(|&i| gating_of[i].is_empty())
            .collect();
        let chunks1: Vec<RawChunk> = par::par_map(&idx1, threads, |&ai| {
            ground_action(
                &domain.actions[ai],
                &objects_of_type,
                &init_unary,
                &init_atom_set,
                &add_predicates,
                &del_predicates,
                &[],
                dnf_static,
                None,
                gwall.as_ref(),
                mcv_threshold,
                cap,
            )
        });
        if chunks1.iter().any(|c| c.capped)
            || chunks1.iter().map(|c| c.ops.len() as u64).sum::<u64>() > cap
        {
            return None;
        }
        let idx2: Vec<usize> = (0..n_actions)
            .filter(|&i| !gating_of[i].is_empty())
            .collect();
        let chunks2: Vec<RawChunk> = if idx2.is_empty() {
            Vec::new()
        } else {
            // The join universe: init plus every atom stratum 1 produced on a
            // gating predicate (unconditional AND conditional adds).
            let gating_preds: HashSet<&Sym> = idx2
                .iter()
                .flat_map(|&i| gating_of[i].iter().map(|(p, _)| p))
                .collect();
            let mut join_atoms = init_atom_set.clone();
            for chunk in &chunks1 {
                for op in &chunk.ops {
                    for id in op.add().iter().copied().chain(op.cond.adds()) {
                        let (p, a) = &chunk.atoms[id as usize];
                        if gating_preds.contains(p) {
                            join_atoms.insert((p.clone(), a.clone()));
                        }
                    }
                }
            }
            par::par_map(&idx2, threads, |&ai| {
                ground_action(
                    &domain.actions[ai],
                    &objects_of_type,
                    &init_unary,
                    &join_atoms,
                    &add_predicates,
                    &del_predicates,
                    &gating_of[ai],
                    dnf_static,
                    None,
                    gwall.as_ref(),
                    mcv_threshold,
                    cap,
                )
            })
        };
        if chunks2.iter().any(|c| c.capped) {
            return None;
        }
        // Splice both strata back in original action order — the raw-op sequence
        // (and every downstream tie-break) is ordered exactly as unstratified.
        let mut raw_chunks: Vec<RawChunk> = (0..n_actions).map(|_| RawChunk::default()).collect();
        for (&ai, ops) in idx1.iter().zip(chunks1) {
            raw_chunks[ai] = ops;
        }
        for (&ai, ops) in idx2.iter().zip(chunks2) {
            raw_chunks[ai] = ops;
        }
        // A tripped wall hands back nothing (0.31 cut): the splice below
        // moves every op the enumeration emitted, and on a task grounded
        // far past the box's memory that move alone ran half a minute past
        // the wall the workers had already seen -- for output the check
        // just below discards whole.
        if gwall.as_ref().is_some_and(|g| g.tripped()) {
            Some(Vec::new())
        } else {
            let mut all = Vec::with_capacity(raw_chunks.iter().map(|c| c.ops.len()).sum());
            for RawChunk { ops, atoms, .. } in raw_chunks {
                let tab = tabs.len() as u32;
                all.extend(ops.into_iter().map(|mut op| {
                    op.tab = tab;
                    op
                }));
                tabs.push(atoms);
            }
            Some(all)
        }
    };
    let route_dbg = |what: &str| {
        if std::env::var("FF_GROUND_DEBUG").is_ok() || std::env::var("FF_WALL_DEBUG").is_ok() {
            eprintln!("ground route: {what}");
        }
    };
    let raws: Vec<RawOp> = match (fixpoint_raws, overflow_cap) {
        (Some(r), _) => r,
        (None, None) => run_plain(u64::MAX, &mut tabs).unwrap_or_default(),
        (None, Some(n)) => match run_plain(n, &mut tabs) {
            Some(r) => r,
            None => {
                tabs.clear();
                let r = run_fixpoint(&mut tabs, std::env::var("FF_NO_ROUTE_ORDER").is_err());
                route_dbg(&format!(
                    "fixpoint, on overflow (the plain enumeration passed {n} candidates; \
                     the reached-restricted one kept {})",
                    r.len()
                ));
                r
            }
        },
    };
    // A tripped wall discards the partial Phase B output WHOLESALE:
    // the abort point depends on scheduling, and a task shaped by it
    // would be nondeterministic — honest failure or a whole task,
    // nothing in between.
    if let Some(g) = gwall.as_ref().filter(|g| g.tripped()) {
        if g.mem_tripped.load(std::sync::atomic::Ordering::Relaxed) {
            crate::mem::latch(); // a WORKER saw it; the scope is this thread's
        }
        if std::env::var("FF_WALL_DEBUG").is_ok() {
            eprintln!(
                "wall: grounding {} mid-enumeration (no task, no verdict)",
                if g.mem_tripped.load(std::sync::atomic::Ordering::Relaxed) {
                    "MEMORY checkpoint"
                } else {
                    "checkpoint expired"
                }
            );
        }
        return Outcome::WallExhausted(g.why().into());
    }
    // Coarse checkpoints for everything below (see `GroundWall::expired_now`):
    // honest failure or a whole task, nothing in between, exactly as above.
    let phase_clock = crate::clock::Clock::now();
    let phase_dbg = std::env::var("FF_GROUND_PHASES").is_ok();
    let phase_mem = mem;
    // The stop itself, quiet, for use INSIDE a phase as well as between two.
    let phase_stop = |phase: &str| -> Option<Outcome> {
        // Memory first (0.28 Lane M): a task too big for its budget is the
        // runner's SIGKILL a moment from now, and whatever the caller had in
        // hand goes with the process. Same honest stop as the wall's.
        if phase_mem.hit() {
            if std::env::var("FF_WALL_DEBUG").is_ok() {
                eprintln!("wall: grounding MEMORY checkpoint while {phase} (no task, no verdict)");
            }
            return Some(Outcome::WallExhausted(format!(
                "memory budget reached while grounding was {phase} (FF_MEM_BUDGET_GB): \
                 no task grounded, no verdict"
            )));
        }
        let g = gwall.as_ref().filter(|g| g.expired_now())?;
        if std::env::var("FF_WALL_DEBUG").is_ok() {
            eprintln!("wall: grounding checkpoint expired while {phase} (no task, no verdict)");
        }
        Some(Outcome::WallExhausted(g.why_in(phase)))
    };
    let phase_wall = |phase: &str| -> Option<Outcome> {
        if phase_dbg {
            eprintln!(
                "[ground] done {phase}: +{:.2} s",
                phase_clock.elapsed_secs()
            );
        }
        phase_stop(phase)
    };
    raw_bytes_debug(&raws, &tabs);
    let n_easy = raws.iter().filter(|r| !r.multi).count();
    let n_hard = raws.iter().filter(|r| r.multi).count();

    // ---- Phase C: intern + resolve numeric ----
    let mut intern = Interner {
        fact_id: FxHashMap::default(),
        fact_names: Vec::new(),
        fluent_id: FxHashMap::default(),
    };
    let mut mids: Vec<MidOp> = Vec::with_capacity(raws.len());
    for (ri, r) in raws.iter().enumerate() {
        // `mids` is a second copy of every op while `raws` is still alive:
        // elevator-strips i30 left the enumeration at 4.3 GB, under the line,
        // and was at 5.7 before the phase boundary below could look.
        if ri & 255 == 255 {
            if let Some(stop) = phase_stop("interning") {
                return stop;
            }
        }
        let mut reads = Vec::new();
        let tab = &tabs[r.tab as usize];
        let at = |k: &u32| &tab[*k as usize];
        let pre_pos: Vec<u32> = r.pos().iter().map(|k| intern.fact(at(k))).collect();
        let add: Vec<u32> = r.add().iter().map(|k| intern.fact(at(k))).collect();
        let del: Vec<u32> = r.del().iter().map(|k| intern.fact(at(k))).collect();
        let mut pre_num = Vec::new();
        for (op, l, rr) in &r.num_pre {
            let lhs = intern.resolve_expr(l, &mut reads);
            let rhs = intern.resolve_expr(rr, &mut reads);
            pre_num.push(NumPre { op: *op, lhs, rhs });
        }
        let mut num_eff = Vec::new();
        for (op, fname, fargs, val) in &r.num {
            let target = intern.fluent(fname, fargs);
            if *op != AssignOp::Assign {
                reads.push(target);
            }
            let value = intern.resolve_expr(val, &mut reads);
            num_eff.push(NumEff {
                op: *op,
                target,
                value,
            });
        }
        // intern conditional effects. Condition reads are NOT added to `reads`:
        // an undefined fluent in a condition means it simply won't fire, it does
        // not make the operator illegal.
        let mut cond = Vec::new();
        let mut cond_atoms = Vec::new();
        for i in 0..r.cond.len() {
            let v = r.cond.row(i);
            let (ce, atoms) = intern_cond_parts(
                &mut intern,
                v.cond_pos.iter().map(at),
                v.cond_neg.iter().map(at),
                v.cond_num,
                v.add.iter().map(at),
                v.del.iter().map(at),
                v.num,
            );
            cond.push(ce);
            cond_atoms.push(atoms);
        }
        mids.push(MidOp {
            display: r.display.clone(),
            pre_pos,
            neg: r.neg().iter().map(|k| at(k).clone()).collect(),
            pre_num,
            add,
            del,
            add_atoms: r.add().iter().map(|k| at(k).clone()).collect(),
            del_atoms: r.del().iter().map(|k| at(k).clone()).collect(),
            num_eff,
            reads,
            cond,
            cond_atoms,
            monitored: r.monitored,
        });
    }
    drop(raws);
    drop(tabs);

    if let Some(stop) = phase_wall("interning") {
        return stop;
    }
    // ---- shared monitor block (0.8 Phase 2): ground + intern ONCE ----
    // `domain.monitors` holds the trajectory-monitor transitions, fully
    // ground and byte-identical for every binding of every monitored action
    // (constraints::compile pre-expands all quantifiers). Grounding it once
    // here — instead of per ground op — is what removes the monitor-count x
    // ground-action memory product. A When whose condition folded to a
    // constant TRUE emits as an unconditional leaf; normalize those into one
    // empty-condition CondEff (fires on every application — same semantics
    // as the 0.7 per-op unconditional add).
    let mut shared_reff = REff {
        add: vec![],
        del: vec![],
        num: vec![],
        cond: vec![],
    };
    // UNDER THE WALL (0.31 cut), the goal expansion's own discipline: a
    // monitor whose condition DNF-multiplies ballooned here with no check at
    // all -- storage-preferences-complex i19 was still inside `and_merge` at
    // 240 s of a 60 s wall. Armed only where this grounding has a wall or a
    // budget to answer to (`gwall`); a grounding that must finish whatever it
    // costs (the validator's) is untouched.
    let monitors_walled = gwall.is_some() && !domain.monitors.is_empty();
    if monitors_walled {
        DNF_WALL.with(|w| {
            *w.borrow_mut() = DnfWall {
                armed: true,
                hit: false,
                produced: 0,
                budget_bytes: crate::search::rlimit_budget(),
            }
        });
    }
    for e in &domain.monitors {
        // No static resolution here (None): the constraint fixtures pin the
        // 0.7/0.8 shared-block shapes, and monitor conditions are TRAJ-fact
        // driven anyway — nothing meaningful to fold.
        ground_effect(
            e,
            &HashMap::new(),
            &objects_of_type,
            &empty_conj(),
            &mut shared_reff,
            None,
        );
        if monitors_walled && DNF_WALL.with(|w| w.borrow().hit) {
            break;
        }
    }
    if monitors_walled {
        let hit = DNF_WALL.with(|w| {
            let hit = w.borrow().hit;
            *w.borrow_mut() = DnfWall {
                armed: false,
                hit: false,
                produced: 0,
                budget_bytes: usize::MAX,
            };
            hit
        });
        if hit {
            if std::env::var("FF_WALL_DEBUG").is_ok() {
                eprintln!(
                    "wall: grounding stopped in the monitor block's DNF (no task, no verdict)"
                );
            }
            return Outcome::WallExhausted(format!(
                "the trajectory monitors' DNF expansion ({} monitor effects) exceeded the \
                 declared budget{}: no task grounded, no verdict",
                domain.monitors.len(),
                crate::search::call_budget_label()
                    .map(|why| format!(" ({why})"))
                    .unwrap_or_default()
            ));
        }
    }
    debug_assert!(
        shared_reff.num.is_empty(),
        "the monitor block carries no numeric effects"
    );
    if !shared_reff.add.is_empty() || !shared_reff.del.is_empty() {
        let add = std::mem::take(&mut shared_reff.add);
        let del = std::mem::take(&mut shared_reff.del);
        shared_reff.cond.push(RCondEff {
            cond_pos: vec![],
            cond_neg: vec![],
            cond_num: vec![],
            add,
            del,
            num: vec![],
        });
    }
    let mut shared_cond: Vec<CondEff> = Vec::with_capacity(shared_reff.cond.len());
    let mut shared_cond_atoms = Vec::with_capacity(shared_reff.cond.len());
    for rc in &shared_reff.cond {
        let (ce, atoms) = intern_cond(&mut intern, rc);
        shared_cond.push(ce);
        shared_cond_atoms.push(atoms);
    }

    if let Some(stop) = phase_wall("grounding the monitor block") {
        return stop;
    }
    // ---- defined-fluents fixpoint + illegal-op pruning ----
    let n_fluents_pre = intern.fluent_id.len();
    let mut fv = vec![0.0f64; n_fluents_pre];
    let mut fdef = vec![false; n_fluents_pre];
    for ((name, args), val) in &problem.init_fluents {
        let id = intern.fluent(name, args) as usize;
        if id >= fv.len() {
            fv.resize(id + 1, 0.0);
            fdef.resize(id + 1, false);
        }
        fv[id] = *val;
        fdef[id] = true;
    }
    let nfl = intern.fluent_id.len();
    if fv.len() < nfl {
        fv.resize(nfl, 0.0);
        fdef.resize(nfl, false);
    }
    // PDDL 3.1 `:action-costs` convention (0.19 Phase 1): `(total-cost)`
    // starts at 0 IMPLICITLY — IPC-2018's agricola/flashfill/settlers omit
    // `(= (total-cost) 0)` from init, and the undefined fluent killed every
    // cost-bearing action in the fixpoint below (60 instances returned
    // "unsolvable" with zero facts). Fast Downward defaults it the same
    // way. Only the exact zero-arity TOTAL-COST fluent, only when init
    // leaves it undefined — every other undefined read stays a real error.
    if let Some(&id) = intern
        .fluent_id
        .get(&("TOTAL-COST".to_string(), Vec::new()))
    {
        if !fdef[id as usize] {
            fv[id as usize] = 0.0;
            fdef[id as usize] = true;
        }
    }
    loop {
        let mut changed = false;
        for m in &mids {
            if m.reads.iter().all(|&fl| fdef[fl as usize]) {
                for ne in &m.num_eff {
                    if ne.op == AssignOp::Assign && !fdef[ne.target as usize] {
                        fdef[ne.target as usize] = true;
                        changed = true;
                    }
                }
            }
            // conditional assigns also DEFINE their target at runtime (packed.rs
            // apply sets fdef[t]=true when a conditional assign fires). Propagate
            // definedness from them too, gated on the VALUE expression being
            // defined; the condition reads must NOT gate this (an undefined
            // condition only suppresses firing, it does not preclude the assign).
            for ce in &m.cond {
                for ne in &ce.num {
                    if ne.op == AssignOp::Assign && !fdef[ne.target as usize] {
                        let mut vreads = Vec::new();
                        ne.value.collect_fluents(&mut vreads);
                        if vreads.iter().all(|&fl| fdef[fl as usize]) {
                            fdef[ne.target as usize] = true;
                            changed = true;
                        }
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }
    mids.retain(|m| m.reads.iter().all(|&fl| fdef[fl as usize]));

    if let Some(stop) = phase_wall("pruning undefined-fluent ops") {
        return stop;
    }
    // ---- negative-precondition compilation to complementary facts ----
    let mut neg_atoms: HashSet<(Sym, Vec<Sym>)> = HashSet::new();
    for m in &mids {
        for a in &m.neg {
            neg_atoms.insert(a.clone());
        }
    }
    let goal_stx = DnfStatics {
        init: &init_atom_set,
        add_preds: &add_predicates,
        del_preds: &del_predicates,
    };
    // The goal expansion runs under the armed wall (0.22 Phase 1): a goal
    // whose disjunctive items DNF-multiply (block-grouping's pairwise
    // coordinate-Eq network: 4^21 conjuncts on i3) used to balloon here
    // unchecked, 76 s past a 60 s budget, upstream of every narrating
    // driver. Armed ONLY around this call — action grounding is parallel
    // and out of scope; unarmed, the probe is a thread-local flag read.
    DNF_WALL.with(|w| {
        *w.borrow_mut() = DnfWall {
            armed: true,
            hit: false,
            produced: 0,
            budget_bytes: crate::search::rlimit_budget(),
        }
    });
    // Factored goal-check pre-pass (0.22 Phase 7, the lever Wave 1's
    // decode handed over): when the goal is a conjunction whose PER-ITEM
    // DNF sizes MULTIPLY past `FF_GOAL_FACTOR_THRESHOLD` (default 65536),
    // do not build the product at all. Single-disjunct items merge into
    // one base conjunct; each multi-disjunct item is kept whole and
    // compiled below into a chained per-item achievement check — op count
    // is the SUM of item disjunct counts (block-grouping i3: 84, not
    // 4^21). The per-item expansions are exactly the sub-expansions the
    // plain path's And-fold would run first, under the same armed wall,
    // so below the threshold — where the plain `to_dnf` call still runs —
    // behavior is byte-identical, and the honest budget exit is intact
    // above it. `FF_NO_GOAL_FACTOR=1` restores the product compilation.
    // Solve entries only: the validator must replay plans on the
    // un-factored task, and the temporal entries keep their own goals.
    let factor_enabled =
        !validate && !stratified && !fixpoint && std::env::var("FF_NO_GOAL_FACTOR").is_err();
    let st_goal = dnf_static.then_some(&goal_stx);
    let mut factored_items: Vec<Vec<Conjunct>> = Vec::new();
    let mut goal_dnf: Option<Vec<Conjunct>> = None;
    if factor_enabled {
        if let Formula::And(items) = &problem.goal {
            let factor_threshold = env_f64("FF_GOAL_FACTOR_THRESHOLD", 65536.0);
            let mut per_item: Vec<Vec<Conjunct>> = Vec::with_capacity(items.len());
            let mut product: f64 = 1.0;
            for it in items {
                let d = to_dnf(it, &HashMap::new(), false, &objects_of_type, st_goal);
                if DNF_WALL.with(|w| w.borrow().hit) {
                    break; // the budget verdict below owns this exit
                }
                if d.is_empty() {
                    product = 0.0; // one AND-item statically false => goal false
                } else {
                    product *= d.len() as f64;
                }
                per_item.push(d);
                if product == 0.0 {
                    break;
                }
            }
            if !DNF_WALL.with(|w| w.borrow().hit) {
                if product == 0.0 {
                    // Same verdict, same words, as the plain path's empty
                    // DNF — reached without building the doomed prefix
                    // product (items = [4,4,...,0] used to balloon first).
                    goal_dnf = Some(Vec::new());
                } else if product > factor_threshold {
                    let mut base = empty_conj();
                    for d in per_item {
                        if d.len() == 1 {
                            base = merge_conj(&base, &d[0]);
                        } else {
                            factored_items.push(d);
                        }
                    }
                    goal_dnf = Some(vec![base]);
                }
            }
        }
    }
    let goal_dnf: Vec<Conjunct> = match goal_dnf {
        Some(g) => g,
        None if !DNF_WALL.with(|w| w.borrow().hit) => to_dnf(
            &problem.goal,
            &HashMap::new(),
            false,
            &objects_of_type,
            st_goal,
        ),
        None => Vec::new(), // wall already hit in the pre-pass
    };
    let wall_hit = DNF_WALL.with(|w| {
        let hit = w.borrow().hit;
        *w.borrow_mut() = DnfWall {
            armed: false,
            hit: false,
            produced: 0,
            budget_bytes: usize::MAX,
        };
        hit
    });
    if wall_hit {
        return Outcome::WallExhausted(format!(
            "goal DNF expansion ({} goal items) exceeded the declared budget{}",
            match &problem.goal {
                Formula::And(fs) => fs.len(),
                _ => 1,
            },
            // Which budget, when it was the caller's own (0.28): a host that
            // withdrew should not have to tell that apart from a host that
            // ran out of time. The LABEL, not the stop reason -- this arm
            // refuses on an estimate, before any deadline has expired.
            crate::search::call_budget_label()
                .map(|why| format!(" ({why})"))
                .unwrap_or_default()
        ));
    }
    if goal_dnf.is_empty() {
        return Outcome::GoalFalse(
            "the goal simplifies to FALSE against static init (no satisfiable disjunct)".into(),
        );
    }
    // Chain disjuncts carry their own negative literals: they need the
    // same complementary-fact compilation as every other negation, and
    // the table must be complete BEFORE the per-op toggles below.
    for d in factored_items.iter().flatten() {
        for a in &d.neg {
            neg_atoms.insert(a.clone());
        }
    }
    // collect negative atoms from EVERY disjunct (a disjunctive goal is compiled
    // below; each disjunct may carry its own negative literals)
    for conj in &goal_dnf {
        for a in &conj.neg {
            neg_atoms.insert(a.clone());
        }
    }
    // In SORTED order (0.32 Lane G). This walked the `HashSet` itself, whose
    // order is a fresh random draw every process: the complementary facts
    // were numbered differently on every run, so one binary grounded one
    // problem into a different task each time (caldera 1: three runs, three
    // fingerprints under `FF_GROUND_DEBUG`). Every id-order tie-break in
    // search inherited the draw. Sorted is one of the orders it could
    // already take, and the only one that is the same twice.
    let mut neg_sorted: Vec<&(Sym, Vec<Sym>)> = neg_atoms.iter().collect();
    neg_sorted.sort_unstable();
    let mut neg_fact: HashMap<(Sym, Vec<Sym>), u32> = HashMap::new();
    for a in neg_sorted {
        let id = intern.fact_names.len() as u32;
        let disp = if a.1.is_empty() {
            format!("(NOT ({}))", a.0)
        } else {
            format!("(NOT ({} {}))", a.0, a.1.join(" "))
        };
        intern.fact_names.push(disp);
        neg_fact.insert(a.clone(), id);
    }

    // build final per-op fact lists with complementary toggles
    struct FinalOp {
        display: String,
        pre_pos: Vec<u32>,
        pre_num: Vec<NumPre>,
        add: Vec<u32>,
        del: Vec<u32>,
        num_eff: Vec<NumEff>,
        cond: Vec<CondEff>,
        monitored: bool,
    }
    let mut fops: Vec<FinalOp> = Vec::with_capacity(mids.len());
    for m in &mids {
        let mut pre_pos = m.pre_pos.clone();
        for a in &m.neg {
            pre_pos.push(neg_fact[a]);
        }
        let mut add = m.add.clone();
        let mut del = m.del.clone();
        // Complementary (NOT p) maintenance: every add of p deletes (NOT p)
        // and every del of p adds (NOT p) -- EXCEPT where the same effect
        // also adds p. PDDL applies deletes first, so an effect that both
        // deletes and adds p leaves p true, and (NOT p) must not be asserted
        // beside it. Until the 0.31 cut these were Metric-FF's blind toggles,
        // which leave p AND (NOT p) true after such an action (verified
        // against the C oracle, and wrong: tidybot's `base-cart-*` on
        // `base-obstacle`, where a plan walked through the contradiction and
        // VAL rejected it). The same-scope case is resolved here, statically;
        // a delete and an add that meet from DIFFERENT scopes (the op's own
        // effect against a firing conditional one, or two conditional ones)
        // is resolved in `PackedTask::apply`, which knows what fired.
        for a in &m.add_atoms {
            if let Some(&c) = neg_fact.get(a) {
                del.push(c);
            }
        }
        for a in &m.del_atoms {
            if m.add_atoms.contains(a) {
                continue;
            }
            if let Some(&c) = neg_fact.get(a) {
                add.push(c);
            }
        }
        // conditional effects: same complementary toggling on their add/del
        let mut cond = m.cond.clone();
        for (ce, (add_atoms, del_atoms)) in cond.iter_mut().zip(&m.cond_atoms) {
            for a in add_atoms {
                if let Some(&c) = neg_fact.get(a) {
                    ce.del.push(c);
                }
            }
            for a in del_atoms {
                if add_atoms.contains(a) {
                    continue;
                }
                if let Some(&c) = neg_fact.get(a) {
                    ce.add.push(c);
                }
            }
        }
        fops.push(FinalOp {
            display: m.display.clone(),
            pre_pos,
            pre_num: m.pre_num.clone(),
            add,
            del,
            num_eff: m.num_eff.clone(),
            cond,
            monitored: m.monitored,
        });
    }
    // shared monitor block: the same complementary toggling, applied ONCE
    for (ce, (add_atoms, del_atoms)) in shared_cond.iter_mut().zip(&shared_cond_atoms) {
        for a in add_atoms {
            if let Some(&c) = neg_fact.get(a) {
                ce.del.push(c);
            }
        }
        for a in del_atoms {
            if add_atoms.contains(a) {
                continue;
            }
            if let Some(&c) = neg_fact.get(a) {
                ce.add.push(c);
            }
        }
    }

    if let Some(stop) = phase_wall("compiling negative preconditions") {
        return stop;
    }
    // ---- disjunctive / existential goal compilation ----
    // A goal whose DNF has >1 disjunct (from `or`, `exists`, or negated numeric
    // equality) cannot be a single fact conjunction. Compile it Metric-FF style:
    // an artificial fact GOAL-REACHED with one synthetic operator per disjunct
    // (precondition = that disjunct, effect = add GOAL-REACHED); the real goal
    // becomes the single fact GOAL-REACHED.
    let goal_conj_owned: Conjunct;
    let goal_conj: &Conjunct = if goal_dnf.len() > 1 {
        let gatom = ("GOAL-REACHED".to_string(), Vec::new());
        let gid = intern.fact(&gatom);
        for conj in &goal_dnf {
            let mut pre_pos: Vec<u32> = conj.pos.iter().map(|k| intern.fact(k)).collect();
            for a in &conj.neg {
                pre_pos.push(neg_fact[a]);
            }
            let mut pre_num = Vec::new();
            for (op, l, r) in &conj.num {
                let mut rd = Vec::new();
                let lhs = intern.resolve_expr(l, &mut rd);
                let rhs = intern.resolve_expr(r, &mut rd);
                pre_num.push(NumPre { op: *op, lhs, rhs });
            }
            fops.push(FinalOp {
                display: "REACH-GOAL".to_string(),
                pre_pos,
                pre_num,
                add: vec![gid],
                del: vec![],
                num_eff: vec![],
                cond: vec![],
                monitored: false,
            });
        }
        goal_conj_owned = Conjunct {
            pos: vec![gatom],
            neg: vec![],
            num: vec![],
        };
        &goal_conj_owned
    } else {
        &goal_dnf[0]
    };

    // ---- factored goal-check compilation (0.22 Phase 7) ----
    // One PLAN-MODE fact (init-true), required by EVERY real op and
    // deleted by EVERY chain op; one GOAL-ITEM-j fact per factored item;
    // one REACH-GOAL op per ITEM DISJUNCT: pre = the disjunct's literals
    // + GOAL-ITEM-(j-1), eff = add GOAL-ITEM-j, del PLAN-MODE. The final
    // goal carries GOAL-ITEM-m.
    //
    // SOUND by the freeze argument: the first chain op deletes PLAN-MODE,
    // after which no real op applies, and chain ops touch no real fact —
    // so a plan reaching GOAL-ITEM-m checked every item against the SAME
    // final real state (suffix induction over the chain: GOAL-ITEM-j
    // exists only via a REACH op whose disjunct held in that state).
    // COMPLETE by construction: any state satisfying the original goal
    // extends with one REACH per item (pick a true disjunct each).
    // The chain is a constant-length forced suffix (m ops, any disjunct
    // choice), so plan EXISTENCE is exactly preserved; the synthetic
    // steps strip everywhere the classic REACH-GOAL closer already does.
    let mut factored_goal_fact: Option<u32> = None;
    let mut plan_mode_fact: Option<u32> = None;
    if !factored_items.is_empty() {
        let pm = intern.fact(&("PLAN-MODE".to_string(), Vec::new()));
        for op in fops.iter_mut() {
            op.pre_pos.push(pm);
        }
        let mut prev: Option<u32> = None;
        for (j, disjuncts) in factored_items.iter().enumerate() {
            let item = intern.fact(&(format!("GOAL-ITEM-{}", j + 1), Vec::new()));
            for conj in disjuncts {
                let mut pre_pos: Vec<u32> = conj.pos.iter().map(|k| intern.fact(k)).collect();
                for a in &conj.neg {
                    pre_pos.push(neg_fact[a]);
                }
                if let Some(p) = prev {
                    pre_pos.push(p);
                }
                let mut pre_num = Vec::new();
                for (op, l, r) in &conj.num {
                    let mut rd = Vec::new();
                    let lhs = intern.resolve_expr(l, &mut rd);
                    let rhs = intern.resolve_expr(r, &mut rd);
                    pre_num.push(NumPre { op: *op, lhs, rhs });
                }
                fops.push(FinalOp {
                    display: "REACH-GOAL".to_string(),
                    pre_pos,
                    pre_num,
                    add: vec![item],
                    del: vec![pm],
                    num_eff: vec![],
                    cond: vec![],
                    monitored: false,
                });
            }
            prev = Some(item);
        }
        factored_goal_fact = prev;
        plan_mode_fact = Some(pm);
    }

    if let Some(stop) = phase_wall("compiling the goal") {
        return stop;
    }
    // ---- initial state facts ----
    let mut init_ids: Vec<u32> = problem.init_atoms.iter().map(|k| intern.fact(k)).collect();
    init_ids.sort_unstable();
    init_ids.dedup();
    let n_facts = intern.fact_names.len();
    let mut init_true = vec![false; n_facts];
    for &id in &init_ids {
        init_true[id as usize] = true;
    }
    for (a, &c) in &neg_fact {
        if !init_atom_set.contains(a) {
            init_true[c as usize] = true;
        }
    }
    // PLAN-MODE starts true: real ops stay applicable until the goal
    // check chain begins (0.22 Phase 7 factored goals).
    if let Some(pm) = plan_mode_fact {
        init_true[pm as usize] = true;
    }

    if let Some(stop) = phase_wall("building the initial state") {
        return stop;
    }
    // ---- relaxed reachability (prune ops) ----
    let mut reached = init_true.clone();
    let mut live = vec![false; fops.len()];
    // the shared block's adds become reachable with the FIRST live monitored
    // op (every monitored op applies it — 0.7-equivalent fixpoint)
    let mut shared_marked = shared_cond.is_empty();
    loop {
        let mut changed = false;
        for (i, op) in fops.iter().enumerate() {
            if live[i] {
                continue;
            }
            if op.pre_pos.iter().all(|&f| reached[f as usize]) {
                live[i] = true;
                changed = true;
                for &f in &op.add {
                    reached[f as usize] = true;
                }
                // conditional adds are reachable too (over-approximate: assume the
                // condition can hold) so reachability never under-counts facts
                for ce in &op.cond {
                    for &f in &ce.add {
                        reached[f as usize] = true;
                    }
                }
                if op.monitored && !shared_marked {
                    shared_marked = true;
                    for ce in &shared_cond {
                        for &f in &ce.add {
                            reached[f as usize] = true;
                        }
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }
    let reach_ops: Vec<&FinalOp> = fops
        .iter()
        .enumerate()
        .filter(|(i, _)| live[*i])
        .map(|(_, o)| o)
        .collect();

    // ---- goal analysis ----
    let mut goal_num: Vec<NumPre> = Vec::new();
    for (op, l, r) in &goal_conj.num {
        let mut reads = Vec::new();
        let lhs = intern.resolve_expr(l, &mut reads);
        let rhs = intern.resolve_expr(r, &mut reads);
        let tf = intern.fluent_id.len();
        if fv.len() < tf {
            fv.resize(tf, 0.0);
            fdef.resize(tf, false);
        }
        for fl in &reads {
            if !fdef[*fl as usize] && !validate {
                let disp = intern
                    .fluent_id
                    .iter()
                    .find(|(_, &id)| id == *fl)
                    .map(|((name, args), _)| {
                        if args.is_empty() {
                            format!("({name})")
                        } else {
                            format!("({} {})", name, args.join(" "))
                        }
                    })
                    .unwrap_or_else(|| format!("fluent #{fl}"));
                return Outcome::GoalUndefinedFluent(disp);
            }
        }
        goal_num.push(NumPre { op: *op, lhs, rhs });
    }
    let mut goal_pos: Vec<u32> = goal_conj.pos.iter().map(|k| intern.fact(k)).collect();
    for a in &goal_conj.neg {
        goal_pos.push(neg_fact[a]);
    }
    // Factored goals: the chain's LAST item fact is the whole check —
    // GOAL-ITEM-m is reachable only through every item's disjunct, so a
    // single goal fact carries the full conjunction (0.22 Phase 7).
    if let Some(f) = factored_goal_fact {
        goal_pos.push(f);
    }
    let n_facts2 = intern.fact_names.len();
    if init_true.len() < n_facts2 {
        init_true.resize(n_facts2, false);
        reached.resize(n_facts2, false);
    }

    // inertia-based goal simplification
    let any_monitored_reachable = reach_ops.iter().any(|o| o.monitored);
    let mut deletable: HashSet<u32> = reach_ops
        .iter()
        .flat_map(|o| {
            o.del
                .iter()
                .copied()
                .chain(o.cond.iter().flat_map(|c| c.del.iter().copied()))
        })
        .collect();
    if any_monitored_reachable {
        deletable.extend(shared_cond.iter().flat_map(|c| c.del.iter().copied()));
    }
    let modified_fluents: HashSet<u32> = reach_ops
        .iter()
        .flat_map(|o| {
            o.num_eff
                .iter()
                .map(|ne| ne.target)
                .chain(o.cond.iter().flat_map(|c| c.num.iter().map(|ne| ne.target)))
        })
        .collect();
    let inertia_pos =
        |f: u32| init_true.get(f as usize).copied().unwrap_or(false) && !deletable.contains(&f);
    let mut np_reads = Vec::new();
    let inertia_num = |np: &NumPre, scratch: &mut Vec<u32>| {
        scratch.clear();
        np.lhs.collect_fluents(scratch);
        np.rhs.collect_fluents(scratch);
        eval_numpre(np, &fv, &fdef).unwrap_or(false)
            && scratch.iter().all(|fl| !modified_fluents.contains(fl))
    };
    let remaining_pos: Vec<u32> = goal_pos
        .iter()
        .copied()
        .filter(|&f| !inertia_pos(f))
        .collect();
    let remaining_num = goal_num
        .iter()
        .filter(|np| !inertia_num(np, &mut np_reads))
        .count();
    if remaining_pos.is_empty() && remaining_num == 0 && !validate {
        return Outcome::GoalTrue;
    }
    if !validate {
        for &f in &remaining_pos {
            if !reached[f as usize] {
                return Outcome::GoalFalse(format!(
                    "goal fact {} is unreachable: no surviving grounded action adds it",
                    intern.fact_names[f as usize]
                ));
            }
        }
    }

    if let Some(stop) = phase_wall("pruning unreachable ops") {
        return stop;
    }
    // ---- fact-space compaction ----
    // Phase C interned atoms from EVERY raw candidate op; reachability then
    // pruned the ops but left their fact ids behind, so `words` — and with it
    // every State bitset and visited key — was sized by the RAW atom space.
    // On temporal snap-compiled tasks the gap is catastrophic: elevator-08-t
    // p22 mints 2.35M RUNNING-* atoms from typed enumeration of unreachable
    // END candidates while ~2.4k facts are live (287 KB per state, 8 GB RSS
    // in 40 s). Keep facts that are reached, referenced by a surviving op
    // (del / conditional references may legally point at unreached facts),
    // or in the goal; renumber MONOTONICALLY so every relative order is
    // preserved and search behavior is unchanged — only ids, dims, and bytes
    // shrink. `FF_NO_FACT_COMPACT=1` restores the raw packing.
    let compact_on = std::env::var("FF_NO_FACT_COMPACT").is_err();
    let mut fact_names_all = std::mem::take(&mut intern.fact_names);
    let (fact_map, n_facts_packed, fact_names_packed): (Vec<u32>, usize, Vec<String>) =
        if compact_on {
            let mut keep = reached.clone(); // ⊇ init_true (incl. NOT-compiled facts)
            let mark_ce = |ce: &CondEff, keep: &mut Vec<bool>| {
                for &f in ce
                    .cond_pos
                    .iter()
                    .chain(ce.cond_neg.iter())
                    .chain(ce.add.iter())
                    .chain(ce.del.iter())
                {
                    keep[f as usize] = true;
                }
            };
            for op in &reach_ops {
                for &f in op.pre_pos.iter().chain(op.add.iter()).chain(op.del.iter()) {
                    keep[f as usize] = true;
                }
                for ce in &op.cond {
                    mark_ce(ce, &mut keep);
                }
            }
            // Always walk the shared block (not only when a monitored op is
            // reachable): it lands in the PackedTask either way and must never
            // carry dangling ids.
            for ce in &shared_cond {
                mark_ce(ce, &mut keep);
            }
            for &f in &goal_pos {
                keep[f as usize] = true;
            }
            let mut map = vec![u32::MAX; n_facts2];
            let mut names = Vec::new();
            for (i, &k) in keep.iter().enumerate() {
                if k {
                    map[i] = names.len() as u32;
                    names.push(std::mem::take(&mut fact_names_all[i]));
                }
            }
            let n = names.len();
            (map, n, names)
        } else {
            ((0..n_facts2 as u32).collect(), n_facts2, fact_names_all)
        };
    let remap = |f: u32| fact_map[f as usize];
    let goal_pos: Vec<u32> = goal_pos.iter().map(|&f| remap(f)).collect();
    let shared_cond: Vec<CondEff> = shared_cond
        .iter()
        .map(|ce| CondEff {
            cond_pos: ce.cond_pos.iter().map(|&f| remap(f)).collect(),
            cond_neg: ce.cond_neg.iter().map(|&f| remap(f)).collect(),
            cond_num: ce.cond_num.clone(),
            add: ce.add.iter().map(|&f| remap(f)).collect(),
            del: ce.del.iter().map(|&f| remap(f)).collect(),
            num: ce.num.clone(),
        })
        .collect();

    if let Some(stop) = phase_wall("compacting facts") {
        return stop;
    }
    // ---- pack into CSR ----
    let words = bitset::words_for(n_facts_packed);
    let mut init_bits = vec![0u64; words];
    for (i, &b) in init_true.iter().enumerate() {
        if b {
            bitset::set(&mut init_bits, remap(i as u32) as usize);
        }
    }
    let nfl_final = intern.fluent_id.len();
    if fv.len() < nfl_final {
        fv.resize(nfl_final, 0.0);
        fdef.resize(nfl_final, false);
    }

    let n_reach_actions = reach_ops.len();
    let n_reach_facts = reached.iter().filter(|&&x| x).count();
    let n_relevant_fluents = fdef.iter().filter(|&&x| x).count();

    if let Some(stop) = phase_wall("packing the initial state") {
        return stop;
    }
    // ---- static-fluent fold + fluent-space compaction (0.21 Phase 6) ----
    // Fluents never got the 0.20 fact compaction above: price/cost/duration
    // tables intern into `fv0` and clone into EVERY search node (tpp i12:
    // 20.6 KB/node, 99% of it fv+fdef, 62% static; data-network i12: 386 of
    // 387 fluents static). Two levers, hatched separately:
    //  - FOLD (`FF_NO_FLUENT_FOLD=1` off): a `Fluent` read of a
    //    DEFINED-STATIC fluent (defined in init, written by no numeric
    //    effect incl. conditional ones) substitutes the same f64
    //    bit-for-bit as `NExpr::Num`. Folding is fenced to IRRELEVANT
    //    statics: pre/goal/cond-read statics are exactly the relevant
    //    ones — they stay in `fv0` regardless (visited keys and orbit
    //    detection read `rel_fluents`, which must not move), and folding
    //    them would flip shape-sensitive dispatch (numeric_achiever's
    //    bare/linear split, `as_threshold`, `linearize`'s const
    //    detection) — the 0.20 Phase 4 byte-identity bar outranks fold
    //    coverage. Undefined statics stay unfolded (their reads must keep
    //    evaluating to None).
    //  - COMPACTION (`FF_NO_FLUENT_COMPACT=1` off): keep WRITTEN +
    //    still-referenced + relevant + metric-named fluents, renumbered
    //    MONOTONICALLY like the facts above; dropped DEFINED statics go
    //    to the task-side `static_fluents` name table for the
    //    name-resolved readers (temporal duration grounding/eval). The
    //    per-node byte models read `fv0.len()` and raise their caps for
    //    free.
    // Both levers run on the solve()/planner entries ONLY (`fold_fluents`)
    // — the session and validator entries keep FULL tables so `set_fluent`
    // on an op-untouched fluent stays live (pinned by session.rs tests).
    let fold_on = fold_fluents && std::env::var("FF_NO_FLUENT_FOLD").is_err();
    let fcompact_on = fold_fluents && std::env::var("FF_NO_FLUENT_COMPACT").is_err();

    // Relevance, in the RAW fluent space over the UNFOLDED sources — the
    // fold is fenced by it, so it is computed before any transform. Same
    // marks as always: numeric pre/cond/goal reads, then the transitive
    // closure over effect RHS reads (see the comment at the loop).
    let mut relevant_raw = vec![false; nfl_final];
    let mark = |np: &NumPre, rel: &mut [bool]| {
        let mut v = Vec::new();
        np.lhs.collect_fluents(&mut v);
        np.rhs.collect_fluents(&mut v);
        for f in v {
            if (f as usize) < rel.len() {
                rel[f as usize] = true;
            }
        }
    };
    for op in &reach_ops {
        for np in &op.pre_num {
            mark(np, &mut relevant_raw);
        }
        for ce in &op.cond {
            for np in &ce.cond_num {
                mark(np, &mut relevant_raw);
            }
        }
    }
    // numeric comparisons inside shared monitor conditions read fluents too
    if any_monitored_reachable {
        for ce in &shared_cond {
            for np in &ce.cond_num {
                mark(np, &mut relevant_raw);
            }
        }
    }
    for np in &goal_num {
        mark(np, &mut relevant_raw);
    }
    // Transitive closure: a fluent read by the RHS of a numeric effect that
    // WRITES a relevant fluent is itself relevant (it determines that target's
    // delta), so it must not be zeroed out of the visited-set key. Fixpoint over
    // a finite bool vec -> terminates. Pure write-only accumulators (walkedTime,
    // drivenTime, fuelUsed) never feed a relevant target and stay irrelevant,
    // preserving the search-termination optimization.
    loop {
        let mut changed = false;
        for op in &reach_ops {
            let neffs = op
                .num_eff
                .iter()
                .chain(op.cond.iter().flat_map(|c| c.num.iter()));
            for ne in neffs {
                if relevant_raw[ne.target as usize] {
                    let mut v = Vec::new();
                    ne.value.collect_fluents(&mut v);
                    for f in v {
                        let f = f as usize;
                        if f < relevant_raw.len() && !relevant_raw[f] {
                            relevant_raw[f] = true;
                            changed = true;
                        }
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }

    if let Some(stop) = phase_wall("closing fluent relevance") {
        return stop;
    }
    // WRITTEN = target of any surviving numeric effect (incl. conditional
    // and the shared monitor block, which lands in the task either way).
    let mut written = vec![false; nfl_final];
    {
        let mut w = |nes: &[NumEff]| {
            for ne in nes {
                written[ne.target as usize] = true;
            }
        };
        for op in &reach_ops {
            w(&op.num_eff);
            for ce in &op.cond {
                w(&ce.num);
            }
        }
        for ce in &shared_cond {
            w(&ce.num);
        }
    }
    let foldable = |f: u32| {
        let f = f as usize;
        fold_on && fdef[f] && !written[f] && !relevant_raw[f]
    };

    if let Some(stop) = phase_wall("marking written fluents") {
        return stop;
    }
    // The census — every fluent id the packed task will carry, built as
    // code from the same holders the pack loop folds (pre_num, effect
    // values, conditional numeric parts, goal_num, the shared block), so a
    // dropped id can never be referenced. The metric's fluents survive by
    // NAME (costs::metric_fluent resolves them through `fluent_id` after
    // packing, so an unwritten metric fluent must not vanish).
    fn keep_metric_fluents(
        e: &Expr,
        fluent_id: &FxHashMap<(Sym, Vec<Sym>), u32>,
        fkeep: &mut [bool],
    ) {
        match e {
            Expr::Num(_) => {}
            Expr::Fluent(name, terms) => {
                let args: Vec<Sym> = terms
                    .iter()
                    .map(|t| match t {
                        Term::Const(c) => c.clone(),
                        Term::Var(v) => v.clone(),
                    })
                    .collect();
                if let Some(&id) = fluent_id.get(&(name.clone(), args)) {
                    fkeep[id as usize] = true;
                }
            }
            Expr::Add(a, b) | Expr::Sub(a, b) | Expr::Mul(a, b) | Expr::Div(a, b) => {
                keep_metric_fluents(a, fluent_id, fkeep);
                keep_metric_fluents(b, fluent_id, fkeep);
            }
            Expr::Neg(a) => keep_metric_fluents(a, fluent_id, fkeep),
        }
    }
    let (fluent_map, nfl_packed): (Vec<u32>, usize) = if fcompact_on {
        let mut fkeep = written.clone();
        for (i, &r) in relevant_raw.iter().enumerate() {
            if r {
                fkeep[i] = true;
            }
        }
        let cite = |e: &NExpr, fkeep: &mut Vec<bool>| {
            let mut v = Vec::new();
            e.collect_fluents(&mut v);
            for f in v {
                if !foldable(f) {
                    fkeep[f as usize] = true;
                }
            }
        };
        let cite_ce = |ce: &CondEff, fkeep: &mut Vec<bool>| {
            for np in &ce.cond_num {
                cite(&np.lhs, fkeep);
                cite(&np.rhs, fkeep);
            }
            for ne in &ce.num {
                cite(&ne.value, fkeep);
            }
        };
        for op in &reach_ops {
            for np in &op.pre_num {
                cite(&np.lhs, &mut fkeep);
                cite(&np.rhs, &mut fkeep);
            }
            for ne in &op.num_eff {
                cite(&ne.value, &mut fkeep);
            }
            for ce in &op.cond {
                cite_ce(ce, &mut fkeep);
            }
        }
        for ce in &shared_cond {
            cite_ce(ce, &mut fkeep);
        }
        for np in &goal_num {
            cite(&np.lhs, &mut fkeep);
            cite(&np.rhs, &mut fkeep);
        }
        if let Some((_, e)) = &problem.metric {
            keep_metric_fluents(e, &intern.fluent_id, &mut fkeep);
        }
        // The zero-arity TOTAL-COST convention fluent is read by NAME after
        // packing even when no surviving op writes it and no metric names
        // it (the pddl3 compiler injects it and api/planner resolve it via
        // fluent_id) — the same carve-out as its implicit-zero init above.
        if let Some(&id) = intern
            .fluent_id
            .get(&("TOTAL-COST".to_string(), Vec::new()))
        {
            fkeep[id as usize] = true;
        }
        let mut map = vec![u32::MAX; nfl_final];
        let mut n = 0u32;
        for (i, &k) in fkeep.iter().enumerate() {
            if k {
                map[i] = n;
                n += 1;
            }
        }
        (map, n as usize)
    } else {
        ((0..nfl_final as u32).collect(), nfl_final)
    };
    // Dropped ids map to u32::MAX — the poison namespace: a pre-compaction
    // id surviving into a packed holder trips this assert, or lands >=
    // nfl_packed and trips the census sweep before Task construction.
    let fremap = |f: u32| -> u32 {
        let nf = fluent_map[f as usize];
        debug_assert!(
            nf != u32::MAX,
            "pre-compaction fluent id {f} survived the census"
        );
        nf
    };
    fn fold_nexpr<FB: Fn(u32) -> bool, FR: Fn(u32) -> u32>(
        e: &NExpr,
        fv: &[f64],
        foldable: &FB,
        fremap: &FR,
    ) -> NExpr {
        let rec = |x: &NExpr| Box::new(fold_nexpr(x, fv, foldable, fremap));
        match e {
            NExpr::Num(n) => NExpr::Num(*n),
            NExpr::Fluent(f) => {
                if foldable(*f) {
                    NExpr::Num(fv[*f as usize])
                } else {
                    NExpr::Fluent(fremap(*f))
                }
            }
            NExpr::Add(a, b) => NExpr::Add(rec(a), rec(b)),
            NExpr::Sub(a, b) => NExpr::Sub(rec(a), rec(b)),
            NExpr::Mul(a, b) => NExpr::Mul(rec(a), rec(b)),
            NExpr::Div(a, b) => NExpr::Div(rec(a), rec(b)),
            NExpr::Neg(a) => NExpr::Neg(rec(a)),
        }
    }
    let fold_np = |np: &NumPre| NumPre {
        op: np.op,
        lhs: fold_nexpr(&np.lhs, &fv, &foldable, &fremap),
        rhs: fold_nexpr(&np.rhs, &fv, &foldable, &fremap),
    };
    let fold_ne = |ne: &NumEff| NumEff {
        op: ne.op,
        target: fremap(ne.target),
        value: fold_nexpr(&ne.value, &fv, &foldable, &fremap),
    };
    let shared_cond: Vec<CondEff> = shared_cond
        .iter()
        .map(|ce| CondEff {
            cond_pos: ce.cond_pos.clone(),
            cond_neg: ce.cond_neg.clone(),
            cond_num: ce.cond_num.iter().map(&fold_np).collect(),
            add: ce.add.clone(),
            del: ce.del.clone(),
            num: ce.num.iter().map(&fold_ne).collect(),
        })
        .collect();
    let goal_num: Vec<NumPre> = goal_num.iter().map(&fold_np).collect();

    let mut op_display = Vec::with_capacity(n_reach_actions);
    if let Some(stop) = phase_wall("folding static fluents") {
        return stop;
    }
    let mut pre_pos = CsrBuilder::new();
    let mut add = CsrBuilder::new();
    let mut del = CsrBuilder::new();
    let mut pre_num = CsrBuilder::new();
    let mut num_eff = CsrBuilder::new();
    let mut cond_b = CsrBuilder::new();
    // add-by-fact buckets (for the heuristic hot path); the fluent-indexed
    // buckets live in the PACKED fluent space
    let mut add_buckets: Vec<Vec<u32>> = vec![Vec::new(); n_facts_packed];
    let mut neff_buckets: Vec<Vec<u32>> = vec![Vec::new(); nfl_packed];
    let mut monitored_v: Vec<bool> = Vec::with_capacity(n_reach_actions);
    let remap_ce = |ce: &CondEff| CondEff {
        cond_pos: ce.cond_pos.iter().map(|&f| remap(f)).collect(),
        cond_neg: ce.cond_neg.iter().map(|&f| remap(f)).collect(),
        cond_num: ce.cond_num.iter().map(&fold_np).collect(),
        add: ce.add.iter().map(|&f| remap(f)).collect(),
        del: ce.del.iter().map(|&f| remap(f)).collect(),
        num: ce.num.iter().map(&fold_ne).collect(),
    };
    for (oi, op) in reach_ops.iter().enumerate() {
        // The achiever index below is ops x shared-monitor-adds (roadmap
        // 0.28): on a wide preference task this ONE loop is gigabytes, and a
        // checkpoint either side of it is a checkpoint too late.
        if oi % 256 == 255 {
            if let Some(stop) = phase_stop("packing the ops") {
                return stop;
            }
        }
        op_display.push(op.display.clone());
        pre_pos.push_row(op.pre_pos.iter().map(|&f| remap(f)));
        add.push_row(op.add.iter().map(|&f| remap(f)));
        del.push_row(op.del.iter().map(|&f| remap(f)));
        pre_num.push_row(op.pre_num.iter().map(&fold_np));
        num_eff.push_row(op.num_eff.iter().map(&fold_ne));
        cond_b.push_row(op.cond.iter().map(remap_ce));
        monitored_v.push(op.monitored);
        for &f in &op.add {
            add_buckets[remap(f) as usize].push(oi as u32);
        }
        // fluent -> ops with a numeric effect on it (distinct targets, op-id order)
        let mut seen_t: Vec<u32> = Vec::new();
        for ne in &op.num_eff {
            let t = fremap(ne.target);
            if !seen_t.contains(&t) {
                seen_t.push(t);
                neff_buckets[t as usize].push(oi as u32);
            }
        }
        // conditional adds also have this op as an achiever — including the
        // shared monitor block's, in the 0.7 suffix order (own conds first)
        for ce in &op.cond {
            for &f in &ce.add {
                add_buckets[remap(f) as usize].push(oi as u32);
            }
        }
        // The shared monitor block's adds are NOT pushed per op (0.29 Lane
        // 4): they are the same for every monitored op, so `shared_add` marks
        // the facts and `monitored_ops` names the ops, and `achievers` merges
        // the two -- the ops x monitors table this loop used to build was the
        // storage-complex `mem-cap` class.
    }
    if let Some(stop) = phase_wall("packing the ops") {
        return stop;
    }
    let mut add_by_fact = CsrBuilder::new();
    for bucket in add_buckets {
        add_by_fact.push_row(bucket);
    }
    let mut shared_add = vec![false; n_facts_packed];
    for ce in &shared_cond {
        for &f in &ce.add {
            shared_add[f as usize] = true;
        }
    }
    let monitored_ops: Vec<u32> = monitored_v
        .iter()
        .enumerate()
        .filter(|(_, &m)| m)
        .map(|(oi, _)| oi as u32)
        .collect();
    let mut neff_by_fluent = CsrBuilder::new();
    for bucket in neff_buckets {
        neff_by_fluent.push_row(bucket);
    }

    // the relevant set, mapped into the packed space (monotone renumber
    // keeps `rel_fluents` sorted — visited-key order is unchanged)
    let mut relevant_fluent = vec![false; nfl_packed];
    let mut rel_fluents: Vec<u32> = Vec::new();
    for (i, &r) in relevant_raw.iter().enumerate() {
        if r {
            let nf = fremap(i as u32);
            relevant_fluent[nf as usize] = true;
            rel_fluents.push(nf);
        }
    }

    if let Some(stop) = phase_wall("indexing achievers") {
        return stop;
    }
    // fluent id -> display string (for metric / cost-fluent lookup in sgp),
    // RAW space first, then split into packed names + the dropped-static
    // side table (name-resolved duration/introspection readers).
    let mut fluent_names_raw = vec![String::new(); nfl_final];
    for ((name, args), id) in &intern.fluent_id {
        fluent_names_raw[*id as usize] = if args.is_empty() {
            format!("({})", name)
        } else {
            format!("({} {})", name, args.join(" "))
        };
    }
    let mut fv0 = Vec::with_capacity(nfl_packed);
    let mut fdef0 = Vec::with_capacity(nfl_packed);
    let mut fluent_names: Vec<String> = Vec::with_capacity(nfl_packed);
    let mut static_fluents: Vec<(String, f64)> = Vec::new();
    if fcompact_on {
        for i in 0..nfl_final {
            if fluent_map[i] != u32::MAX {
                fv0.push(fv[i]);
                fdef0.push(fdef[i]);
                fluent_names.push(std::mem::take(&mut fluent_names_raw[i]));
            } else if fdef[i] {
                static_fluents.push((std::mem::take(&mut fluent_names_raw[i]), fv[i]));
            }
            // dropped UNDEFINED fluents get no table entry: a name-resolved
            // read misses both sources, exactly like an undefined fluent
        }
    } else {
        // clone, not move: the fold closures above still borrow fv/fdef
        fv0 = fv.clone();
        fdef0 = fdef.clone();
        fluent_names = fluent_names_raw;
    }

    // Debug sweep (the poison-namespace referee): every fluent id in the
    // packed holders must live in [0, nfl_packed) — a missed remap keeps a
    // raw id, which on any compacting task lands at or past nfl_packed.
    #[cfg(debug_assertions)]
    {
        let ok = |e: &NExpr| {
            let mut v = Vec::new();
            e.collect_fluents(&mut v);
            v.into_iter().all(|f| (f as usize) < nfl_packed)
        };
        let ok_np = |np: &NumPre| ok(&np.lhs) && ok(&np.rhs);
        let ok_ne = |ne: &NumEff| (ne.target as usize) < nfl_packed && ok(&ne.value);
        let ok_ce = |ce: &CondEff| ce.cond_num.iter().all(ok_np) && ce.num.iter().all(ok_ne);
        assert!(
            pre_num.flat.iter().all(ok_np)
                && num_eff.flat.iter().all(ok_ne)
                && cond_b.flat.iter().all(ok_ce)
                && shared_cond.iter().all(ok_ce)
                && goal_num.iter().all(ok_np)
                && rel_fluents.iter().all(|&f| (f as usize) < nfl_packed),
            "a pre-compaction fluent id survived into the packed task"
        );
    }

    let pre_pos = pre_pos.finish();
    let (succ_by_fact, succ_always) =
        crate::packed::build_succ(&pre_pos, n_facts_packed, n_reach_actions);
    let task = PackedTask {
        n_facts: n_facts_packed,
        words,
        n_ops: n_reach_actions,
        op_display: op_display.into(),
        pre_pos,
        succ_by_fact,
        succ_always: succ_always.into(),
        add: add.finish(),
        del: del.finish(),
        pre_num: pre_num.finish(),
        num_eff: num_eff.finish(),
        cond: cond_b.finish(),
        shared_cond: shared_cond.into(),
        monitored: monitored_v.into(),
        add_by_fact: add_by_fact.finish(),
        shared_add: shared_add.into(),
        monitored_ops: monitored_ops.into(),
        neff_by_fluent: neff_by_fluent.finish(),
        relevant_fluent,
        rel_fluents,
        init_bits,
        fv0,
        fdef0,
        goal_pos,
        goal_num,
        // The temporal entries (stratified snap path, fixpoint session)
        // keep the numeric-precondition charge OFF — see the field docs.
        // Temporal groundings arm the charge only under `FF_NUMPRE_TEMPORAL`
        // (0.26 F3, opened by the metric-time decode); unset, the
        // short-circuit keeps the temporal h byte-identical.
        charge_pre_num: !stratified || std::env::var("FF_NUMPRE_TEMPORAL").is_ok(),
        // The end-gate pair table is a TEMPORAL think-time overlay
        // (temporal.rs `endgate_pairs`, 0.21 Phase 8) — never grounded in.
        pair_end: None,
        // Same rule for the TRPG-lite tables (temporal.rs `trpg_info`,
        // 0.23 Phase 4 probe 2) — a temporal solve-time overlay.
        trpg: None,
        comp_facts: crate::packed::comp_facts_of(&fact_names_packed, words),
        fact_names: fact_names_packed.into(),
        fluent_names: fluent_names.into(),
        static_fluents: static_fluents.into(),
        n_easy,
        n_hard,
        n_reach_facts,
        n_reach_actions,
        n_relevant_fluents,
    };
    task_fingerprint_debug(&task);
    Outcome::Task(task)
}

/// THE GROUNDED TASK'S FINGERPRINT (0.32 Lane G, `FF_GROUND_DEBUG=1`): one
/// hash over everything search reads -- fact names in id order, op names in
/// op order, every CSR column, the conditional rows, init, goal. Two builds
/// that print the same line grounded the same task byte for byte; this is
/// what a grounder change that claims "byte-identical" is held to
/// (`benchmarks/ground-diff.py`). Never affects the grounding.
fn task_fingerprint_debug(t: &PackedTask) {
    if std::env::var("FF_GROUND_DEBUG").is_err() {
        return;
    }
    use std::fmt::Write as _;
    use std::hash::{Hash, Hasher};
    // A fixed-key SipHash: the same bytes hash the same in every process.
    #[allow(deprecated)]
    struct H(std::hash::SipHasher);
    impl std::fmt::Write for H {
        fn write_str(&mut self, s: &str) -> std::fmt::Result {
            self.0.write(s.as_bytes());
            Ok(())
        }
    }
    #[allow(deprecated)]
    let mut h = H(std::hash::SipHasher::new());
    (t.n_facts, t.n_ops, t.words).hash(&mut h.0);
    t.fact_names.hash(&mut h.0);
    t.op_display.hash(&mut h.0);
    for c in [
        &t.pre_pos,
        &t.add,
        &t.del,
        &t.add_by_fact,
        &t.succ_by_fact,
        &t.neff_by_fluent,
    ] {
        c.flat.hash(&mut h.0);
        c.off.hash(&mut h.0);
    }
    t.succ_always.hash(&mut h.0);
    t.pre_num.off.hash(&mut h.0);
    t.num_eff.off.hash(&mut h.0);
    t.cond.off.hash(&mut h.0);
    t.monitored.hash(&mut h.0);
    t.init_bits.hash(&mut h.0);
    t.goal_pos.hash(&mut h.0);
    t.fluent_names.hash(&mut h.0);
    t.relevant_fluent.hash(&mut h.0);
    let _ = write!(
        h,
        "{:?}{:?}{:?}{:?}{:?}{:?}{:?}",
        t.pre_num.flat, t.num_eff.flat, t.cond.flat, t.shared_cond, t.goal_num, t.fv0, t.fdef0
    );
    eprintln!(
        "ground task: {} ops, {} facts, {} conditional-effect rows, fingerprint {:016x}",
        t.n_ops,
        t.n_facts,
        t.cond.flat.len(),
        h.0.finish()
    );
    // `FF_GROUND_DEBUG=ops`: the op stream and the fact table, in order --
    // what two fingerprints that differ are diffed on.
    if std::env::var("FF_GROUND_DEBUG").is_ok_and(|v| v == "ops") {
        for (i, d) in t.op_display.iter().enumerate() {
            eprintln!("ground op {i}: {d}");
        }
        for (i, f) in t.fact_names.iter().enumerate() {
            eprintln!("ground fact {i}: {f}");
        }
        for (i, f) in t.fluent_names.iter().enumerate() {
            eprintln!("ground fluent {i}: {f}");
        }
        for i in 0..t.n_ops {
            let (np, ne) = (t.pre_num.slice(i), t.num_eff.slice(i));
            if !np.is_empty() || !ne.is_empty() {
                eprintln!("ground op {i} num: {np:?} / {ne:?}");
            }
        }
    }
    // `FF_GROUND_DEBUG=exit`: the process ends here, at its first grounded
    // task -- a differential over a corpus pays for grounding only.
    if std::env::var("FF_GROUND_DEBUG").is_ok_and(|v| v == "exit") {
        std::process::exit(0);
    }
}

// re-export for the heuristic/search modules
pub use crate::packed::PackedTask as Task;
pub fn initial_state(t: &PackedTask) -> State {
    t.initial()
}

#[cfg(test)]
mod sort_survivors_tests {
    use super::*;

    /// The walled merge sort returns exactly `sort_unstable`'s order, on a
    /// set large enough to take the merge path several passes deep.
    #[test]
    fn the_walled_sort_is_the_plain_sort() {
        // Distinct tuples (as bindings are), in a scrambled order: a
        // multiplicative walk over a prime modulus visits each residue once.
        const N: u64 = 100_003;
        let mut v: Vec<Vec<u32>> = (1..N)
            .map(|i| {
                let x = i * 48_271 % N;
                vec![(x % 97) as u32, (x / 97) as u32, (x % 7) as u32]
            })
            .collect();
        let mut want = v.clone();
        want.sort_unstable();
        let mut tick = WallTick {
            wall: None,
            n: 0,
            cap: u64::MAX,
            capped: false,
        };
        assert!(sort_survivors(&mut v, &mut tick));
        assert_eq!(v, want);
    }

    /// A tripped wall stops it: `false`, and the tuples are not handed back.
    #[test]
    fn a_tripped_wall_stops_the_sort() {
        let wall = GroundWall {
            deadline: None,
            cancel: None,
            tripped: std::sync::atomic::AtomicBool::new(true),
            mem: crate::mem::MemWall::unarmed(),
            mem_tripped: std::sync::atomic::AtomicBool::new(false),
        };
        let mut v: Vec<Vec<u32>> = (0..40_000u32).rev().map(|i| vec![i]).collect();
        let mut tick = WallTick {
            wall: Some(&wall),
            n: 0,
            cap: u64::MAX,
            capped: false,
        };
        assert!(!sort_survivors(&mut v, &mut tick));
    }
}
