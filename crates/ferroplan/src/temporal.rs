//! PDDL2.1 temporal planning — durative actions (EPIC-Temporal).
//!
//! T2 (this module's [`compile`]): each `:durative-action` is split into two
//! instantaneous CLASSICAL actions so the existing grounder/heuristic can be
//! reused. `A-START` takes the action's `at start` conditions as its
//! precondition and applies its `at start` effects plus a `(RUNNING-A ?params)`
//! token; `A-END` requires the `at end` conditions and that token, applies the
//! `at end` effects, and deletes the token.
//!
//! The `over all` invariant and the duration are not expressible in classical
//! STRIPS, so they are kept in a side table ([`SnapInfo`]) that the decision-epoch
//! temporal search (T3) consumes: it only lets `A-END` fire `duration` after the
//! matching `A-START`, and checks the invariant holds across the interval.
//!
//! PDDL3 trajectory constraints (0.23 Phase 2; timed operators 0.24 Phase
//! 4): the solve path runs `constraints::compile_timed` over THIS module's
//! snap-compiled classical output (`solve_inner`), so monitor `When`s ride
//! every happening op and the `TRAJ-END` acceptance latch is an ordinary
//! classical op the search fires last. `within` / `always-within` lower
//! onto the `TRAJ-CLOCK` fluent the decision-epoch search stamps into every
//! state it creates (block (b)'s time advance), so their deadlines are
//! ordinary numeric conditions over the SOURCE state's epoch. Plan
//! reconstruction strips `TRAJ-END`; the emitted (ε-separated) schedule is
//! re-audited monitor-side — clock re-stamped from EMITTED times — before a
//! constrained plan is returned; and [`validate`] folds the ORIGINAL
//! constraints (timed included, over the plan's own timestamps) over its
//! replay, independent of the compiled monitors (the verify.rs convention).

use crate::types::{
    eval_numpre, Action, AssignOp, CompOp, Domain, Duration, Effect, Expr, Formula, NExpr, NumEff,
    NumPre, Problem, Sym, Term, TimeSpec,
};

/// Temporal metadata for one durative action, paired with its snap-actions.
#[derive(Clone, Debug)]
pub struct SnapInfo {
    /// Name of the generated start snap-action (e.g. `MOVE-START`).
    pub start_action: Sym,
    /// Name of the generated end snap-action (e.g. `MOVE-END`).
    pub end_action: Sym,
    /// `RUNNING-…` token predicate that pairs a start with its end.
    pub running_pred: Sym,
    /// Duration constraint (fixed `=` or an inequality range) over the action's
    /// parameters / fluents.
    pub duration: Duration,
    /// `over all` invariant that must hold across the action's execution.
    pub invariant: Formula,
    /// The action's typed parameters (for grounding the duration/invariant).
    pub params: Vec<(Sym, Sym)>,
}

/// The result of compiling durative actions to classical snap-actions.
pub struct TemporalCompiled {
    /// Domain with `durative_actions` replaced by classical start/end actions.
    pub domain: Domain,
    pub problem: Problem,
    /// One entry per original durative action.
    pub snaps: Vec<SnapInfo>,
    /// Timed initial literals as `(absolute time, synthetic applier action name)`.
    /// Each name is a 0-arg classical action added to `domain` whose effect asserts /
    /// retracts the literal; the search fires it from the agenda at `time`.
    pub til_ops: Vec<(f64, Sym)>,
}

/// Does this domain use durative actions (i.e. is it a temporal problem)?
pub fn is_temporal(domain: &Domain) -> bool {
    !domain.durative_actions.is_empty()
}

fn and_formulas(parts: Vec<Formula>) -> Formula {
    match parts.len() {
        0 => Formula::True,
        1 => parts.into_iter().next().unwrap(),
        _ => Formula::And(parts),
    }
}

fn and_effects(mut parts: Vec<Effect>) -> Effect {
    if parts.len() == 1 {
        parts.pop().unwrap()
    } else {
        Effect::And(parts)
    }
}

fn pick_conditions(da: &crate::types::DurativeAction, when: TimeSpec) -> Formula {
    and_formulas(
        da.conditions
            .iter()
            .filter(|(t, _)| *t == when)
            .map(|(_, f)| f.clone())
            .collect(),
    )
}

fn pick_effects(da: &crate::types::DurativeAction, when: TimeSpec) -> Vec<Effect> {
    da.effects
        .iter()
        .filter(|(t, _)| *t == when)
        .map(|(_, e)| e.clone())
        .collect()
}

/// Compile a temporal domain (durative actions) into a classical domain of
/// snap-actions plus the [`SnapInfo`] side table.
/// Does this expression reference the `?duration` pseudo-fluent?
fn expr_has_duration(e: &Expr) -> bool {
    match e {
        Expr::Num(_) => false,
        Expr::Fluent(f, _) => f == crate::types::DURATION_PSEUDO,
        Expr::Add(a, b) | Expr::Sub(a, b) | Expr::Mul(a, b) | Expr::Div(a, b) => {
            expr_has_duration(a) || expr_has_duration(b)
        }
        Expr::Neg(a) => expr_has_duration(a),
    }
}

/// Substitute the `?duration` pseudo-fluent with the action's duration
/// expression (PDDL2.1 duration-dependent effects/conditions).
pub(crate) fn expr_subst_duration(e: &Expr, dur: &Expr) -> Expr {
    match e {
        Expr::Num(n) => Expr::Num(*n),
        Expr::Fluent(f, _) if f == crate::types::DURATION_PSEUDO => dur.clone(),
        Expr::Fluent(f, a) => Expr::Fluent(f.clone(), a.clone()),
        Expr::Add(a, b) => Expr::Add(
            Box::new(expr_subst_duration(a, dur)),
            Box::new(expr_subst_duration(b, dur)),
        ),
        Expr::Sub(a, b) => Expr::Sub(
            Box::new(expr_subst_duration(a, dur)),
            Box::new(expr_subst_duration(b, dur)),
        ),
        Expr::Mul(a, b) => Expr::Mul(
            Box::new(expr_subst_duration(a, dur)),
            Box::new(expr_subst_duration(b, dur)),
        ),
        Expr::Div(a, b) => Expr::Div(
            Box::new(expr_subst_duration(a, dur)),
            Box::new(expr_subst_duration(b, dur)),
        ),
        Expr::Neg(a) => Expr::Neg(Box::new(expr_subst_duration(a, dur))),
    }
}

pub(crate) fn formula_map_exprs(f: &Formula, m: &impl Fn(&Expr) -> Expr) -> Formula {
    match f {
        Formula::Comp(op, l, r) => Formula::Comp(*op, m(l), m(r)),
        Formula::And(v) => Formula::And(v.iter().map(|x| formula_map_exprs(x, m)).collect()),
        Formula::Or(v) => Formula::Or(v.iter().map(|x| formula_map_exprs(x, m)).collect()),
        Formula::Not(inner) => Formula::Not(Box::new(formula_map_exprs(inner, m))),
        Formula::Forall(vs, inner) => {
            Formula::Forall(vs.clone(), Box::new(formula_map_exprs(inner, m)))
        }
        Formula::Exists(vs, inner) => {
            Formula::Exists(vs.clone(), Box::new(formula_map_exprs(inner, m)))
        }
        Formula::Pref(n, inner) => Formula::Pref(n.clone(), Box::new(formula_map_exprs(inner, m))),
        other => other.clone(),
    }
}

pub(crate) fn effect_map_exprs(e: &Effect, m: &impl Fn(&Expr) -> Expr) -> Effect {
    match e {
        Effect::Num(op, f, a, v) => Effect::Num(*op, f.clone(), a.clone(), m(v)),
        Effect::And(v) => Effect::And(v.iter().map(|x| effect_map_exprs(x, m)).collect()),
        Effect::When(c, inner) => Effect::When(
            formula_map_exprs(c, m),
            Box::new(effect_map_exprs(inner, m)),
        ),
        Effect::Forall(vs, inner) => {
            Effect::Forall(vs.clone(), Box::new(effect_map_exprs(inner, m)))
        }
        other => other.clone(),
    }
}

fn formula_has_duration(f: &Formula) -> bool {
    match f {
        Formula::Comp(_, l, r) => expr_has_duration(l) || expr_has_duration(r),
        Formula::And(v) | Formula::Or(v) => v.iter().any(formula_has_duration),
        Formula::Not(inner) | Formula::Forall(_, inner) | Formula::Exists(_, inner) => {
            formula_has_duration(inner)
        }
        Formula::Pref(_, inner) => formula_has_duration(inner),
        _ => false,
    }
}

fn effect_has_duration(e: &Effect) -> bool {
    match e {
        Effect::Num(_, _, _, v) => expr_has_duration(v),
        Effect::And(v) => v.iter().any(effect_has_duration),
        Effect::When(c, inner) => formula_has_duration(c) || effect_has_duration(inner),
        Effect::Forall(_, inner) => effect_has_duration(inner),
        _ => false,
    }
}

/// Fluent NAMES any action (classical or durative, any time spec) assigns —
/// the name-level over-approximation behind the end-side `?duration` scope
/// check in [`compile`].
fn assigned_fluent_names(domain: &Domain) -> HashSet<&Sym> {
    fn rec<'a>(e: &'a Effect, out: &mut HashSet<&'a Sym>) {
        match e {
            Effect::Num(_, f, _, _) => {
                out.insert(f);
            }
            Effect::And(v) => v.iter().for_each(|x| rec(x, out)),
            Effect::When(_, inner) | Effect::Forall(_, inner) => rec(inner, out),
            _ => {}
        }
    }
    let mut out = HashSet::new();
    for a in &domain.actions {
        rec(&a.effect, &mut out);
    }
    for da in &domain.durative_actions {
        for e in &da.effects {
            rec(&e.1, &mut out);
        }
    }
    out
}

/// Does the duration expression read any assigned (dynamic) fluent name?
fn duration_reads_assigned(e: &Expr, assigned: &HashSet<&Sym>) -> bool {
    match e {
        Expr::Num(_) => false,
        Expr::Fluent(f, _) => assigned.contains(f),
        Expr::Add(a, b) | Expr::Sub(a, b) | Expr::Mul(a, b) | Expr::Div(a, b) => {
            duration_reads_assigned(a, assigned) || duration_reads_assigned(b, assigned)
        }
        Expr::Neg(a) => duration_reads_assigned(a, assigned),
    }
}

pub fn compile(domain: &Domain, problem: &Problem) -> TemporalCompiled {
    let mut d = domain.clone();
    let mut p = problem.clone();
    let mut snaps = Vec::new();
    // Lazily built: only an action whose end-side `?duration` reads a
    // dynamic fluent needs the object table (below).
    let mut objs: Option<HashMap<Sym, Vec<Sym>>> = None;

    for da in &domain.durative_actions {
        let running = format!("RUNNING-{}", da.name);
        let start_name = format!("{}-START", da.name);
        let end_name = format!("{}-END", da.name);
        let run_args: Vec<Term> = da
            .params
            .iter()
            .map(|(p, _)| Term::Var(p.clone()))
            .collect();
        let run_types: Vec<Sym> = da.params.iter().map(|(_, t)| t.clone()).collect();

        d.predicates.push((running.clone(), run_types.clone()));
        let invariant = pick_conditions(da, TimeSpec::All);

        // PDDL2.1 `?duration` inside conditions/effects: substitute the
        // action's duration expression (the parser emits the `?DURATION`
        // pseudo-fluent). At-START substitution is exact — the effect/
        // condition evaluates against the same state the duration was fixed
        // in. At-END (or invariant) references are only exact when the
        // duration reads no fluent any action assigns (else intervening
        // effects could change the read between START and END); actions
        // outside that scope are SKIPPED — never compiled wrong.
        let start_cond0 = pick_conditions(da, TimeSpec::Start);
        let start_effs0 = pick_effects(da, TimeSpec::Start);
        let end_cond0 = pick_conditions(da, TimeSpec::End);
        let end_effs0 = pick_effects(da, TimeSpec::End);
        let uses_dur = |f: &Formula, effs: &[Effect]| {
            formula_has_duration(f) || effs.iter().any(effect_has_duration)
        };
        let start_uses = uses_dur(&start_cond0, &start_effs0);
        let end_uses = uses_dur(&end_cond0, &end_effs0) || formula_has_duration(&invariant);
        // The END side's `?duration`, when the duration reads a fluent some
        // action assigns (0.29 Lane 2): rovers' `recharge` lasts
        // `(/ (- 80 (energy ?x)) (recharge-rate ?x))` and pays
        // `(* ?duration (recharge-rate ?x))` at its end -- the whole of the
        // IPC-5 rovers metric-time board recharges this way, and until 0.29
        // every such action was SKIPPED by this compile ("never compiled
        // wrong"), so the decision-epoch search could never recharge at all
        // and the compression rung's plans, which do, failed the validator
        // by the name of an action it never had. PDDL2.1 fixes `?duration`
        // when the action STARTS, so that is what the compile does: a hidden
        // fluent `(DUR-<action> ?params)`, defined 0 at init for every
        // binding, is ASSIGNED the duration expression by the start snap
        // (exact: the start state is the one the duration is fixed in) and
        // stands in for `?duration` on the end side and in the invariant.
        let mut dur_fluent: Option<Expr> = None;
        let dur_expr = if start_uses || end_uses {
            match da.duration.chosen() {
                Some(e) if !expr_has_duration(e) => {
                    if end_uses {
                        let assigned: HashSet<&Sym> = assigned_fluent_names(domain);
                        if duration_reads_assigned(e, &assigned) {
                            let fname = format!("DUR-{}", da.name);
                            d.functions.push((fname.clone(), run_types.clone()));
                            let table = objs.get_or_insert_with(|| {
                                crate::ground::objects_by_type(domain, problem)
                            });
                            for b in bindings_of(&da.params, table) {
                                p.init_fluents.push(((fname.clone(), b), 0.0));
                            }
                            dur_fluent = Some(Expr::Fluent(fname, run_args.clone()));
                        }
                    }
                    Some(e.clone())
                }
                _ => continue, // `?duration` used but no usable duration bound
            }
        } else {
            None
        };
        // At START `?duration` is the expression itself; at END (and across
        // the interval) it is the value fixed at start -- the hidden fluent
        // where one exists, the expression where the read is static.
        let end_dur = dur_fluent.clone().or_else(|| dur_expr.clone());
        let subst_f = |f: &Formula| match &dur_expr {
            Some(dexp) => formula_map_exprs(f, &|e| expr_subst_duration(e, dexp)),
            None => f.clone(),
        };
        let subst_e = |eff: &Effect| match &dur_expr {
            Some(dexp) => effect_map_exprs(eff, &|e| expr_subst_duration(e, dexp)),
            None => eff.clone(),
        };
        let subst_f_end = |f: &Formula| match &end_dur {
            Some(dexp) => formula_map_exprs(f, &|e| expr_subst_duration(e, dexp)),
            None => f.clone(),
        };
        let subst_e_end = |eff: &Effect| match &end_dur {
            Some(dexp) => effect_map_exprs(eff, &|e| expr_subst_duration(e, dexp)),
            None => eff.clone(),
        };
        let invariant_start = subst_f(&invariant);
        let invariant = subst_f_end(&invariant);

        // start snap: (at-start conditions + invariant) -> at-start effects + token.
        // The invariant is also checked at both endpoints. Endpoint checks alone
        // were UNSOUND — a delete + re-add BETWEEN the endpoints (kiln-gap
        // fixture) passed both and failed VAL; the search's per-happening
        // transition guard ([`InvMap`], `inv_ok`) closes that for conjunctive
        // propositional invariants (0.14) and numeric comparison conjuncts
        // (0.15, fuel-gap fixture — only actual true→false flips block).
        let start_pre = and_formulas(vec![subst_f(&start_cond0), invariant_start]);
        let mut start_eff: Vec<Effect> = start_effs0.iter().map(&subst_e).collect();
        if let (Some(Expr::Fluent(fname, _)), Some(dexp)) = (&dur_fluent, &dur_expr) {
            start_eff.push(Effect::Num(
                AssignOp::Assign,
                fname.clone(),
                run_args.clone(),
                dexp.clone(),
            ));
        }
        start_eff.push(Effect::Add(running.clone(), run_args.clone()));
        d.actions.push(Action {
            name: start_name.clone(),
            params: da.params.clone(),
            precond: start_pre,
            effect: and_effects(start_eff),
            monitored: false,
        });

        // end snap: (at-end conditions + invariant + token) -> at-end effects, drop token
        let end_pre = and_formulas(vec![
            subst_f_end(&end_cond0),
            invariant.clone(),
            Formula::Atom(running.clone(), run_args.clone()),
        ]);
        let mut end_eff: Vec<Effect> = end_effs0.iter().map(&subst_e_end).collect();
        end_eff.push(Effect::Del(running.clone(), run_args.clone()));
        d.actions.push(Action {
            name: end_name.clone(),
            params: da.params.clone(),
            precond: end_pre,
            effect: and_effects(end_eff),
            monitored: false,
        });

        snaps.push(SnapInfo {
            start_action: start_name,
            end_action: end_name,
            running_pred: running,
            duration: da.duration.clone(),
            invariant,
            params: da.params.clone(),
        });
    }

    d.durative_actions.clear(); // now expressed as classical snap-actions

    // Timed initial literals → one synthetic 0-arg classical action each (precond
    // True, effect asserts/retracts the literal). This (a) registers the literal's
    // fact with the grounder and (b) makes a positive TIL relaxed-reachable, so a goal
    // achievable only via a TIL isn't pruned as a dead end. The search never *starts*
    // these (classified `Kind::Til`); it fires them from a pre-seeded agenda at `time`.
    let mut til_ops = Vec::new();
    for (k, t) in problem.til.iter().enumerate() {
        let name = format!("TIL-{k}");
        let args: Vec<Term> = t.args.iter().map(|a| Term::Const(a.clone())).collect();
        let eff = if t.add {
            Effect::Add(t.pred.clone(), args)
        } else {
            Effect::Del(t.pred.clone(), args)
        };
        d.actions.push(Action {
            name: name.clone(),
            params: Vec::new(),
            precond: Formula::True,
            effect: eff,
            monitored: false,
        });
        til_ops.push((t.time, name));
    }

    TemporalCompiled {
        domain: d,
        problem: p,
        snaps,
        til_ops,
    }
}

/// Every binding of `params` over the problem's objects, in object-table
/// order: the init rows of a hidden per-action fluent.
fn bindings_of(params: &[(Sym, Sym)], objs: &HashMap<Sym, Vec<Sym>>) -> Vec<Vec<Sym>> {
    let mut out: Vec<Vec<Sym>> = vec![Vec::new()];
    for (_, ty) in params {
        let cands: &[Sym] = objs.get(ty).map(Vec::as_slice).unwrap_or(&[]);
        let mut next = Vec::with_capacity(out.len() * cands.len());
        for b in &out {
            for c in cands {
                let mut b2 = b.clone();
                b2.push(c.clone());
                next.push(b2);
            }
        }
        out = next;
    }
    out
}

// ---------------------------------------------------------------------------
// T3: decision-epoch temporal search.
// ---------------------------------------------------------------------------

use crate::features::DemandMode;
use crate::ground::{ground_stratified, Outcome};
use crate::hash::FxHashMap;
use crate::heuristic::{relaxed_helpful, relaxed_to, Scratch};
use crate::packed::{PackedTask, State, StateKey};
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};

/// One action in a timed plan (a durative action is one step with its duration;
/// the end snap is implied).
#[derive(Clone, Debug)]
pub struct TimedStep {
    pub time: f64,
    pub action: String,
    pub duration: Option<f64>,
}

/// A timed (temporal) plan.
#[derive(Clone, Debug)]
pub struct TimedPlan {
    pub steps: Vec<TimedStep>,
    pub makespan: f64,
}

impl TimedPlan {
    /// Render in the IPC temporal plan format: `t: (action args) [duration]`.
    pub fn to_ipc(&self) -> String {
        let mut s = String::new();
        for step in &self.steps {
            s.push_str(&format!(
                "{:.3}: ({}) [{:.3}]\n",
                step.time,
                step.action.to_lowercase(),
                step.duration.unwrap_or(0.001),
            ));
        }
        s
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Kind {
    /// durative start: resolved duration (constant or parameter-dependent) + the
    /// matching end op index
    Start {
        dur: f64,
        end_op: usize,
        /// `u32::MAX` = fixed `dur` (the historical init-resolved path);
        /// otherwise an index into the state-dependent duration table
        /// (`build_kind`'s second return), evaluated per expansion.
        dexp: u32,
    },
    End,
    Classical,
    /// a synthetic timed-initial-literal applier: never started by the search (block
    /// (a) skips it), only fired from the pre-seeded agenda at its absolute time.
    Til,
    /// a start whose duration/end can't be resolved (undefined duration fluent,
    /// non-positive value, or missing end op); never applied
    Skip,
}

struct TNode {
    state: State,
    time: f64,
    /// pending ends as (absolute_end_time, end_op), kept sorted ascending.
    agenda: Vec<(f64, usize)>,
    father: usize,
    /// (op applied, time) that produced this node; None for the root.
    ev: Option<(usize, f64)>,
    /// number of happenings to reach this node (depth `g`, for the heap key).
    g: u32,
    /// FF helpful start/classical ops for this state under pruning (empty = no
    /// restriction / fall back to a full scan). Only populated in the pruned pass.
    helpful: Vec<u32>,
    /// Cumulative-availability per demand resource (init stock + everything produced
    /// along this path, clamped to the demand). Empty unless FF_TDEMAND is on. Tracks
    /// production rather than current stock so the gradient survives consumption.
    met: Vec<i32>,
    /// Fact landmarks accepted on the path to this node (bitset over the
    /// landmark list index) — the temporal LAMA term (0.11 Phase 1). Empty
    /// outside the pruned pass / under FF_NO_TLAMA.
    lm_accepted: Vec<u64>,
}

/// Mark landmarks true in `state` as accepted (the `lama.rs` shape).
fn lm_accept_into(accepted: &mut [u64], lms: &[u32], state: &State) {
    for (i, &f) in lms.iter().enumerate() {
        if accepted[i >> 6] & (1 << (i & 63)) == 0 && crate::bitset::test(&state.bits, f as usize) {
            accepted[i >> 6] |= 1 << (i & 63);
        }
    }
}

fn lm_unaccepted(accepted: &[u64], n: usize) -> i64 {
    n as i64 - accepted.iter().map(|w| w.count_ones() as i64).sum::<i64>()
}

/// Visited key. `relative` keys the agenda by (end − node.time) deltas
/// instead of absolute end times: on a TIL-free task the transition system
/// is SHIFT-INVARIANT (durations read fluents, never the clock; the goal is
/// state-only), so two nodes with equal state and equal pending-end deltas
/// have identical futures — absolute times only retime the plan. Absolute
/// keys made every retimed permutation a "new" state (turn-and-open stored
/// 175k+ nodes on a ~1k-fact instance). With TILs the clock is semantic
/// (a future TIL fires at an absolute time), so the caller passes
/// `relative = til_events.is_empty()`; `FF_TEMPORAL_ABS_KEY=1` restores
/// absolute keys everywhere.
fn tkey(
    task: &PackedTask,
    n: &TNode,
    relative: bool,
    orbit: Option<&crate::orbits::OrbitMap>,
) -> (StateKey, Vec<(i64, usize)>) {
    let base = if relative { n.time } else { 0.0 };
    let ag: Vec<(i64, usize)> = n
        .agenda
        .iter()
        .map(|&(t, o)| (((t - base) * 1000.0).round() as i64, o))
        .collect();
    match orbit {
        // Orbit canonicalization (0.14 ext Phase 10): states differing only
        // by a permutation of interchangeable members share one key.
        Some(om) => om.canonical_key(task, &n.state, &ag),
        None => (task.state_key(&n.state), ag),
    }
}

/// Evaluate a (possibly parameter-dependent) duration for one grounded
/// snap-action. The action's parameters are bound positionally to the grounded
/// args; fluents are read from the INITIAL state — IPC temporal durations depend
/// on static fluents like `(= ?duration (/ (distance ?a ?b) (speed ?v)))`, which
/// keep their init value. Returns None for a NEGATIVE duration, an undefined
/// fluent, or division by zero (the caller then skips the action).
///
/// ZERO is a legal duration (0.25 Phase 4 — the pathways decode): the
/// IPC-2006 pathways family gates everything behind `(= ?duration 0)`
/// actions, and the old `> 0.0` guard silently skipped them — thirty
/// instances then "exhausted" an empty reachable space in milliseconds
/// and booked false instant failures. A dur-0 END shares its START's
/// epoch; the decision-epoch order still fires it after the start's
/// effects, and the plan states 0 verbatim (both validators accept it
/// against the domain's own `= 0` constraint).
fn eval_duration(snap: &SnapInfo, args: &[&str], task: &PackedTask, init: &State) -> Option<f64> {
    let bind = duration_bind(snap, args);
    // Commit to the shortest feasible duration (the lower bound; the upper bound only
    // for a sole `<=`). Inequality slack is given up here in exchange for a single
    // resolved duration the decision-epoch search can schedule — see `validate`, which
    // accepts the whole `[min, max]` range.
    let d = eval_expr(snap.duration.chosen()?, &bind, task, init)?;
    if d.is_finite() && d >= 0.0 {
        Some(d)
    } else {
        None
    }
}

/// Evaluate the `[min, max]` duration bounds against the initial state (for the
/// validator). An open side stays `None` (unbounded). A bound that fails to evaluate
/// (undefined fluent, div-by-zero) also yields `None` for that side.
fn eval_duration_bounds(
    snap: &SnapInfo,
    args: &[&str],
    task: &PackedTask,
    init: &State,
) -> (Option<f64>, Option<f64>) {
    let bind = duration_bind(snap, args);
    let ev = |o: &Option<Expr>| o.as_ref().and_then(|e| eval_expr(e, &bind, task, init));
    (ev(&snap.duration.min), ev(&snap.duration.max))
}

/// Bind a snap-action's parameters positionally to the grounded args.
fn duration_bind<'a>(snap: &'a SnapInfo, args: &[&'a str]) -> HashMap<&'a str, &'a str> {
    snap.params
        .iter()
        .map(|(p, _)| p.as_str())
        .zip(args.iter().copied())
        .collect()
}

pub(crate) fn eval_expr(
    e: &Expr,
    bind: &HashMap<&str, &str>,
    task: &PackedTask,
    init: &State,
) -> Option<f64> {
    match e {
        Expr::Num(n) => Some(*n),
        Expr::Fluent(name, terms) => {
            let mut disp = String::from("(");
            disp.push_str(name);
            for t in terms {
                disp.push(' ');
                match t {
                    Term::Const(c) => disp.push_str(c),
                    Term::Var(v) => disp.push_str(bind.get(v.as_str())?),
                }
            }
            disp.push(')');
            // Two-source lookup (0.21 Phase 6): dynamic (and retained)
            // fluents live in the state; DEFINED statics the fluent
            // compaction dropped resolve from the task-side name table.
            // A miss on both sources reads as undefined, exactly like a
            // full-table undefined fluent.
            match task.fluent_id(&disp) {
                Some(id) => init.fdef[id].then(|| init.fv[id]),
                None => task.static_fluent(&disp),
            }
        }
        Expr::Add(a, b) => Some(eval_expr(a, bind, task, init)? + eval_expr(b, bind, task, init)?),
        Expr::Sub(a, b) => Some(eval_expr(a, bind, task, init)? - eval_expr(b, bind, task, init)?),
        Expr::Mul(a, b) => Some(eval_expr(a, bind, task, init)? * eval_expr(b, bind, task, init)?),
        Expr::Div(a, b) => {
            let d = eval_expr(b, bind, task, init)?;
            if d == 0.0 {
                return None;
            }
            Some(eval_expr(a, bind, task, init)? / d)
        }
        Expr::Neg(a) => Some(-eval_expr(a, bind, task, init)?),
    }
}

/// Solve a temporal (durative-action) problem by decision-epoch forward search.
/// Returns a timed plan, or None if unsolved within the node budget. Durations
/// may be constants or parameter-dependent (evaluated against the initial state);
/// the `over all` invariant is enforced at the endpoints via the snap
/// preconditions AND on every happening in between via the grounded
/// invariant transition guard (a delete + re-add between the endpoints
/// used to slip through — the kiln-gap fixture pins the fix).
pub fn solve(domain: &Domain, problem: &Problem, threads: usize) -> Option<TimedPlan> {
    solve_tiers(domain, problem, threads, false).map(|sp| sp.plan)
}

/// A solved temporal task with its preference score (0.28 Lane S).
pub struct ScoredPlan {
    pub plan: TimedPlan,
    /// [`score_soft`]'s verdict; `None` when the pair carries no preferences
    /// -- or when `unscored` says why not.
    pub score: Option<SoftScore>,
    /// The pair HAS preferences and the plan is valid, but the wall left no
    /// room to build the scorer. The row is reported rather than lost: a
    /// plan without a metric is a solve, a plan never printed is not.
    pub unscored: bool,
}

/// [`solve`] with the plan's preference score attached (0.28 Lane S) -- the
/// entry the JSON path uses. The score is the same [`score_soft`] the caller
/// used to run AFTER the solve returned; what moved is WHEN its expensive
/// half runs. See `solve_tiers`.
pub fn solve_scored(domain: &Domain, problem: &Problem, threads: usize) -> Option<ScoredPlan> {
    solve_tiers(domain, problem, threads, true)
}

fn solve_tiers(
    domain: &Domain,
    problem: &Problem,
    threads: usize,
    want_score: bool,
) -> Option<ScoredPlan> {
    // The complex-preferences tiers (0.25 Phase 2): preferences never
    // gate validity, so the router BANKS COVERAGE FIRST (soft trajectory
    // constraints dropped; goal preferences already lower to trivially-
    // true conjuncts at grounding) and then CHASES QUALITY with every
    // preference hardened on the remaining wall. plans(hardened) ⊆
    // plans(banked), so the chase can never lose the banked row — the
    // 0.24 promotion lesson, applied from birth this time. All-or-
    // nothing: a chase plan satisfies EVERY preference; partial
    // satisfaction is the named 0.26 residue. Scoring is search-
    // independent ([`score_soft`], the validate-fold machinery).
    let soft = crate::constraints::has_soft_constraints(domain, problem)
        || crate::pddl3::goal_has_pref(&problem.goal);
    if !soft {
        let plan = solve_prefless(domain, problem, threads)?;
        let score = want_score
            .then(|| score_soft(domain, problem, &plan))
            .flatten();
        return Some(ScoredPlan {
            plan,
            score,
            unscored: false,
        });
    }
    let (d2, p2, n_prefs) = pref_variant(domain, problem, &mut |_| false);
    let banked = solve_prefless(&d2, &p2, threads)?;
    // A BANKED ROW MUST CROSS THE WIRE (0.28 Lane S). Everything below this
    // line is optional work on a plan that already solves the task, and
    // until 0.28 it was charged to the same wall as the plan it was trying
    // to improve: the chase ran to the deadline, the ladder under it opened
    // further rungs past the deadline, and THEN the caller grounded the
    // original task a second time to score whatever came back
    // (pathways-complex i20: 12.7 s of scoring, all of it past the wall;
    // i7: a banked, VAL-valid plan returned at 21.94 s of a 20 s wall). The
    // board's runner kills AT the wall, so every such row read "unsolved"
    // with a solution in memory.
    //
    // So: ONE tightened deadline covers all the optional work. The scorer's
    // expensive half -- its grounding -- is paid first, while there is wall
    // to pay it with; the chase gets what is left; and both stop a reserve
    // short of the wall. If even the scorer cannot be built inside that, the
    // banked plan is returned UNSCORED rather than not at all.
    let dbg = std::env::var("FF_WALL_DEBUG").is_ok();
    let _optional_wall = crate::search::reserve_for_report(0);
    let scorer = want_score
        .then(|| SoftScorer::prepare(domain, problem))
        .flatten();
    let unscored = want_score && scorer.is_none();
    let banked_score = scorer.as_ref().and_then(|sc| sc.score(&banked));
    if crate::search::wall_hard_expired() {
        if dbg {
            eprintln!(
                "wall: preference chase skipped (the wall is inside the banked plan's reserve)"
            );
        }
        return Some(ScoredPlan {
            plan: banked,
            score: banked_score,
            unscored,
        });
    }
    match chase_prefs(domain, problem, threads, n_prefs) {
        Some(plan) => {
            let score = scorer.as_ref().and_then(|sc| sc.score(&plan));
            Some(ScoredPlan {
                plan,
                score,
                unscored,
            })
        }
        None => {
            if dbg {
                eprintln!("wall: preference chase found nothing; returning the banked plan");
            }
            Some(ScoredPlan {
                plan: banked,
                score: banked_score,
                unscored,
            })
        }
    }
}

/// The quality chase over an already-banked row: every preference hardened,
/// then the static-liveness middle tier. `None` = keep the banked plan. Runs
/// under [`solve_tiers`]'s tightened deadline, and re-reads the wall before
/// each tier so an expired chase cannot open another grounding.
fn chase_prefs(
    domain: &Domain,
    problem: &Problem,
    threads: usize,
    n_prefs: usize,
) -> Option<TimedPlan> {
    let (d1, p1, _) = pref_variant(domain, problem, &mut |_| true);
    if let Some(plan) = solve_prefless(&d1, &p1, threads) {
        return Some(plan);
    }
    if crate::search::wall_hard_expired() {
        return None;
    }
    // The static-liveness middle tier: the full chase failed, and one
    // STATICALLY-dead preference (a body peval_static proves hopeless —
    // grounding cannot see this class through the monitor lowering) must
    // not drag every satisfiable one down with it. Chase the live subset
    // when it is a strict, non-empty subset. Search-level joint
    // infeasibility (every node individually plausible) stays
    // all-or-nothing — TRUE partial optimization is the named 0.26
    // residue.
    if n_prefs >= 2 {
        let dead = crate::constraints::statically_dead_soft_nodes(domain, problem);
        if std::env::var("FF_WALL_DEBUG").is_ok() {
            eprintln!(
                "[prefs] middle tier: {}/{} statically dead",
                dead.iter().filter(|&&d| d).count(),
                n_prefs
            );
        }
        if dead.len() == n_prefs && dead.iter().any(|&d| d) && dead.iter().any(|&d| !d) {
            let (dl, pl, _) = pref_variant(domain, problem, &mut |j| !dead[j]);
            if let Some(plan) = solve_prefless(&dl, &pl, threads) {
                return Some(plan);
            }
        }
    }
    None
}

/// Build the preference-tier variant of a pair: `keep` decides each
/// preference NODE's fate (kept = hardened, dropped = gone/true) across
/// one shared counter — domain constraints, then problem constraints,
/// then the goal, a stable order the probes rely on. Returns the node
/// count alongside.
fn pref_variant(
    domain: &Domain,
    problem: &Problem,
    keep: &mut dyn FnMut(usize) -> bool,
) -> (Domain, Problem, usize) {
    let mut d = domain.clone();
    let mut p = problem.clone();
    let mut ctr = 0usize;
    d.constraints = crate::constraints::map_soft_constraints(&d.constraints, &mut ctr, keep);
    p.constraints = crate::constraints::map_soft_constraints(&p.constraints, &mut ctr, keep);
    p.goal = crate::pddl3::map_goal_prefs(&p.goal, &mut ctr, keep);
    (d, p, ctr)
}

/// The pre-tier temporal router: promoted SAT, the ladder, the
/// exhaustion rung — exactly what `solve` was before the preference
/// tiers, and what every preference-free task still runs unchanged.
fn solve_prefless(domain: &Domain, problem: &Problem, threads: usize) -> Option<TimedPlan> {
    // THE COMPRESSION RUNG (0.28 Lane T, `crate::tcompress`): tasks that do
    // not need concurrency are planned classically and put back on the
    // clock. It BANKS; the decision-epoch ladder below then runs as a
    // bounded quality chase, and the smaller makespan is returned -- so a
    // row the ladder already solved keeps its plan unless the rung's is
    // better, and a row it never solved has one. `FF_NO_TCOMPRESS=1` is the
    // byte-identity restore: with it set this function IS
    // `solve_decision_epoch`.
    let dbg = std::env::var("FF_WALL_DEBUG").is_ok();
    if let Some(why) = crate::tcompress::declines(domain, problem) {
        if dbg {
            eprintln!("wall: compression rung declined ({why})");
        }
        let plan = solve_decision_epoch(domain, problem, threads);
        if plan.is_some() {
            return plan;
        }
        // THE REFILL (0.29 Lane 3): the ladder's caps tripped with wall left
        // and nothing else will spend it on a task the compression rung
        // declined. See `refill_ladder`.
        return refill_ladder(domain, problem, threads);
    }
    // 0.32 Lane K, the order under constraints: the rung's search under the
    // monitor-compiled shadow is slow (storage-time-constraints: ~400
    // evaluations a second) and on the rows the ladder solves its plan
    // loses on makespan anyway, so on a CONSTRAINED task the ladder goes
    // first and the rung gets what the ladder left (`Bet::Rest`).
    // `FF_TCOMPRESS_TRAJ_FIRST=1` keeps the bet-first order.
    let constrained = !domain.constraints.is_empty() || !problem.constraints.is_empty();
    if constrained && std::env::var("FF_TCOMPRESS_TRAJ_FIRST").is_err() {
        if let Some(plan) = solve_decision_epoch(domain, problem, threads) {
            return Some(plan);
        }
        if crate::search::wall_remaining_secs().map_or(true, |s| s > 1.0) {
            if dbg {
                eprintln!("wall: compression rung (constrained) on what the ladder left");
            }
            if let Some(plan) =
                crate::tcompress::solve(domain, problem, threads, crate::tcompress::Bet::Rest)
            {
                return Some(plan);
            }
        }
        return refill_ladder(domain, problem, threads);
    }
    match crate::tcompress::solve(domain, problem, threads, crate::tcompress::Bet::First) {
        Some(banked) => {
            // The chase is optional work on a banked row: a quarter of what
            // is left (`FF_TCOMPRESS_CHASE_FRAC`), not the wall. Unarmed,
            // the ladder runs to its own deterministic caps, as it always
            // has.
            let chased = {
                let chase = crate::search::wall_frac_env("FF_TCOMPRESS_CHASE_FRAC", 0.25);
                let _chase_wall = crate::search::wall_remaining_secs()
                    .map(|rem| rem * (1.0 - chase.min(1.0)))
                    .and_then(crate::search::tighten_deadline);
                solve_decision_epoch(domain, problem, threads)
            };
            match chased {
                Some(plan) if plan.makespan < banked.makespan => {
                    if dbg {
                        eprintln!(
                            "wall: the ladder's makespan {:.3} beats the compression rung's {:.3}",
                            plan.makespan, banked.makespan
                        );
                    }
                    Some(plan)
                }
                _ => Some(banked),
            }
        }
        None => {
            let plan = solve_decision_epoch(domain, problem, threads);
            // A ladder that found nothing leaves the rung a second, unbounded
            // attempt: the first was a bet (a quarter of the wall, or a few
            // thousand evaluations), and nothing else is going to use what
            // is left -- the "exhausted its budgets with 46 s of wall left"
            // rows, and every unwalled failure.
            if plan.is_none() && crate::search::wall_remaining_secs().map_or(true, |s| s > 1.0) {
                if dbg {
                    eprintln!("wall: compression rung, second attempt on what the ladder left");
                }
                return crate::tcompress::solve(
                    domain,
                    problem,
                    threads,
                    crate::tcompress::Bet::Rest,
                )
                .or_else(|| refill_ladder(domain, problem, threads));
            }
            plan
        }
    }
}

/// The temporal router below the compression rung: promoted SAT, the
/// decision-epoch ladder, the exhaustion rung -- exactly what
/// `solve_prefless` was before 0.28.
fn solve_decision_epoch(domain: &Domain, problem: &Problem, threads: usize) -> Option<TimedPlan> {
    NODE_CAP_TRIPPED.with(|c| c.set(false));
    // The SAT rung's arming policy (0.24 Phase 3), per the house law (no
    // sweep arms = no evidence): `FF_NO_SAT` is the byte-identity restore
    // — with it set this function IS `solve_ladder`, byte for byte. The
    // required-concurrency detector promotes the rung EARLY on families
    // where decision-epoch search is structurally hopeless (fire-kiln /
    // match-cellar shapes); everywhere else the rung arms only at ladder
    // exhaustion with wall remaining (the 486 solved temporal rows are
    // protected structurally — they solve inside the ladder and never
    // reach the arming point), and the encoder's self-pricing is the size
    // check that keeps a hopeless CNF a milliseconds-decline.
    let sat_armed = std::env::var("FF_NO_SAT").is_err();
    let promoted = sat_armed && crate::sat::requires_concurrency(domain, problem);
    if promoted {
        // The promoted rung is a BOUNDED bet (the TLAMA / ladder-tax
        // lesson, learned again at the 0.24 cut): it gets
        // `FF_SAT_PROMO_WALL_FRAC` (default 0.5) of the REMAINING wall,
        // never all of it. Without the slice, a horizon that grinds its
        // conflict budget in pure SAT conflicts — no STN refutations, so
        // the pre-registered thrash bail never fires (match-cellar's cut
        // instances at h32) — eats the whole wall and the ladder below is
        // refused at pass entry: promotion LOSES ladder solves, the exact
        // outcome this fall-through exists to prevent. No armed wall ⇒ no
        // slice (the no-wall contract stays byte-identical).
        let slice_secs = crate::search::wall_remaining_secs()
            .map(|rem| rem * crate::search::wall_frac_env("FF_SAT_PROMO_WALL_FRAC", 0.5));
        if let Some(plan) = crate::sat::plan_temporal_within(domain, problem, threads, slice_secs) {
            return Some(plan);
        }
        // Promotion must never LOSE a solve: fall through to the ladder.
    }
    if let Some(plan) = solve_ladder(domain, problem, threads) {
        return Some(plan);
    }
    if sat_armed
        && !promoted
        && crate::search::rung_wallcap_on()
        && crate::search::wall_remaining_secs().is_some_and(|s| s > 1.0)
    {
        return crate::sat::plan_temporal(domain, problem, threads);
    }
    None
}

/// The pre-wing solve: the monolithic search plus its on-failure
/// escalation ladder — exactly what `solve` was before the SAT rung, and
/// exactly what `FF_NO_SAT` restores.
fn solve_ladder(domain: &Domain, problem: &Problem, threads: usize) -> Option<TimedPlan> {
    let ambient = crate::features::demand_mode();
    FULL_TIER_IDENTICAL.with(|c| c.set(None));
    if let Some(plan) = solve_monolithic(domain, problem, threads, ambient) {
        return Some(plan);
    }
    // On-failure escalation ladder (see `features::escalate`). Each rung runs only
    // after the previous failed, so nothing that solves above can change — the
    // ladder converts failures into solves at the cost of extra time on failures.
    // Gated off by FF_NO_ESCALATE, and by FF_NO_TDEMAND (the master pre-v0.2
    // opt-out — escalating from `Off` would contradict it). Measured (cabin):
    // crew-solo/pair + skilled-specialists solve at the Full rung; order-8/12
    // solve at the decomposer rung.
    if ambient == DemandMode::Off || !crate::features::escalate() {
        return None;
    }
    // Ladder dedup (0.26 F3): the Full tier re-runs the identical quartet
    // when the predicate-goal thresholds add nothing to the demand — the
    // numeric-tier pass function measured that while its task existed.
    // Skipped only on a positive read; an unset cell (the run never reached
    // the pass function) keeps the rung.
    let full_identical = std::env::var("FF_NO_LADDER_DEDUP").is_err()
        && FULL_TIER_IDENTICAL.with(|c| c.get()) == Some(true);
    if full_identical && std::env::var("FF_WALL_DEBUG").is_ok() {
        eprintln!("wall: ladder Full tier skipped (demand identical to the numeric tier)");
    }
    // A rung opened after the wall is work nobody can collect (0.28 Lane S):
    // the Full tier and the decomposer each re-compile and re-ground before
    // their first clock read, which is where the preference chase's overrun
    // past an expired wall was being spent.
    if crate::search::wall_hard_expired() {
        return None;
    }
    if ambient != DemandMode::Full && !full_identical {
        if let Some(plan) = solve_monolithic(domain, problem, threads, DemandMode::Full) {
            return Some(plan);
        }
        if crate::search::wall_hard_expired() {
            return None;
        }
    }
    // Decomposer rung — the ladder variant, which skips the decomposer's own
    // monolithic fallbacks (this ladder already ran that exact search at both
    // tiers) and thus also cannot recurse. Passes this ladder's own rung-0 tier
    // so the premise can't drift with the process-global override.
    crate::tresolve::solve_after_ladder(domain, problem, threads, ambient)
}

/// The monolithic temporal search at an explicit demand `tier` — the scheduling
/// phase + the plain decision-epoch search, WITHOUT the escalation ladder. This is
/// the primitive `solve` builds its ladder from and the decomposer's single-group
/// fallback (`tresolve`) terminates on.
pub(crate) fn solve_monolithic(
    domain: &Domain,
    problem: &Problem,
    threads: usize,
    tier: DemandMode,
) -> Option<TimedPlan> {
    // Concurrent scheduling phase (gated). The multi-actor search is flaky, so we
    // search a SINGLE-actor reduction (tractable) and then repack that plan onto the
    // full crew — one job per worker, resources permitting — to minimise makespan.
    // Validated + only-if-shorter inside `reschedule`, so it can only improve things;
    // if the reduction finds nothing we fall through to a normal solve.
    // Constrained tasks skip the phase (0.23 Phase 2): a repack REORDERS
    // happenings, and only the solve path's monitor audit referees monitor
    // observations against a reordered schedule — reschedule's validate does
    // not run over the monitor-compiled task.
    let constrained = !domain.constraints.is_empty() || !problem.constraints.is_empty();
    if crate::features::tconc() && !constrained {
        // ≥2 actors ⇒ the reduction is a *super-worker* (all skills), so its plan is
        // only valid for `problem` once reassigned to real skilled workers; <2 ⇒ the
        // reduction is `problem` itself, so its plan is valid as-is.
        let reduced = crate::tsched::n_actors(domain, problem) >= 2;
        let solo = crate::tsched::single_actor_problem(domain, problem);
        if let Some(plan) = solve_inner(domain, &solo, threads, tier) {
            if let Some(rp) = crate::tsched::reschedule(domain, problem, &plan) {
                return Some(rp);
            }
            if !reduced {
                return Some(plan);
            }
            // reduced but couldn't validly reschedule (e.g. a task needs a skill no
            // single worker has) — fall through to an honest full-problem search.
        }
    }
    solve_inner(domain, problem, threads, tier)
}

/// Search a temporal plan for `problem` as-is (no scheduling phase).
fn solve_inner(
    domain: &Domain,
    problem: &Problem,
    threads: usize,
    tier: DemandMode,
) -> Option<TimedPlan> {
    let mut c = compile(domain, problem);
    // Trajectory constraints on the temporal path (0.23 Phase 2; timed
    // operators since 0.24 Phase 4): the classical monitor compile rides
    // the snap-compiled task — monitor `When`s on every happening op
    // (starts, ends, TIL appliers), the TRAJ-END acceptance latch as an
    // ordinary classical op, and `within` / `always-within` lowered onto
    // the TRAJ-CLOCK fluent this search stamps below. gate() vetted the
    // block (hold-* and soft constraints already rejected by name); an Err
    // here is defensive, for direct library callers that bypassed the gate
    // — a miss, never a silently unconstrained solve.
    let constrained = !c.domain.constraints.is_empty() || !c.problem.constraints.is_empty();
    if constrained {
        match crate::constraints::compile_timed(&c.domain, &c.problem) {
            Ok((d2, p2)) => {
                c.domain = d2;
                c.problem = p2;
            }
            Err(_) => return None,
        }
    }
    // The WALLED solve entry (0.23 Phase 6): under an armed FF_TIME_LIMIT
    // the snap enumeration pays the classical entry's honest budget exit
    // (sokoban-t 2008 i21: >10 minutes of grounding against a 30 s wall).
    // WallExhausted falls into the `None` arm — a budget miss, never a
    // verdict. `validate` below stays on the unwalled entry: a plan
    // already found must still be groundable after the wall.
    let mut task = match crate::ground::ground_stratified_walled(&c.domain, &c.problem, threads) {
        Outcome::Task(t) => t,
        Outcome::GoalTrue => {
            return Some(TimedPlan {
                steps: Vec::new(),
                makespan: 0.0,
            })
        }
        _ => return None,
    };

    let (kind, dur_exprs, inv) = build_kind(&task, &c);
    task.pair_end = endgate_pairs(&kind);
    // Resolve each TIL's synthetic applier to its grounded op id (0-arg ⇒ op display
    // is the action name). A TIL whose op didn't ground is silently dropped.
    let by_display: HashMap<&str, usize> = task
        .op_display
        .iter()
        .enumerate()
        .map(|(i, d)| (d.as_str(), i))
        .collect();
    let til_events: Vec<(f64, usize)> = c
        .til_ops
        .iter()
        .filter_map(|(t, name)| by_display.get(name.as_str()).map(|&oi| (*t, oi)))
        .collect();

    // TRPG-lite (0.23 Phase 4 probe 2, opt-in `FF_TRPG=1`): arm the
    // time-stamped relaxation's tables on the task. The env is read HERE
    // and only here — the heuristic keys on the table's presence (the
    // `pair_end` rule), so flag-off is byte-identical by construction and
    // the classical groundings can never enter the timed build.
    if std::env::var("FF_TRPG").is_ok() {
        task.trpg = Some(std::sync::Arc::new(trpg_info(
            &task,
            &kind,
            &inv,
            &til_events,
        )));
    }

    // Object-symmetry orbits (0.14 ext Phase 10): detected against the COMPILED
    // lifted pair (op displays are snap-action names). None = no usable symmetry.
    // Constrained tasks stay orbit-free — the classical rule (api.rs): a
    // trajectory constraint can distinguish members over time in ways the
    // compiled artifacts alone are not re-audited for.
    let orbit = if constrained {
        None
    } else {
        crate::orbits::detect(&c.domain, &c.problem, &task)
    };
    // The monitor context (0.23 Phase 2): the TRAJ-END op the plan
    // reconstruction strips and the emitted-order audit re-applies, plus
    // the hard-VIOL facts the search prunes on. `None` when nothing was
    // compiled (or every instance was statically proven — then there is
    // nothing to audit or prune either). The VIOL scan keys on the RESERVED
    // fact namespace, which `reject_reserved_names` fences off from user
    // predicates whenever a (:constraints ...) block exists.
    let mctx = if constrained {
        task.op_display
            .iter()
            .position(|d| d == crate::constraints::END_ACTION)
            .map(|end_op| {
                let viol: Vec<u32> = (0..task.n_facts)
                    .filter(|&f| {
                        task.fact_names[f]
                            .strip_prefix("(TRAJ")
                            .and_then(|r| r.strip_suffix("-VIOL)"))
                            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
                    })
                    .map(|f| f as u32)
                    .collect();
                let pending: Vec<crate::packed::CondEff> = task
                    .shared_cond
                    .iter()
                    .filter(|ce| ce.add.iter().any(|f| viol.contains(f)))
                    .cloned()
                    .collect();
                let watch: Vec<Vec<u32>> = task
                    .shared_cond
                    .iter()
                    .map(|ce| {
                        let mut v: Vec<u32> = ce
                            .cond_pos
                            .iter()
                            .chain(ce.cond_neg.iter())
                            .copied()
                            .collect();
                        v.sort_unstable();
                        v.dedup();
                        v
                    })
                    .filter(|v| !v.is_empty())
                    .collect();
                // The clock fluent (0.24 Phase 4): present iff a timed
                // operator survived static simplification. The search
                // stamps it at every time advance below; the audit
                // re-stamps it from EMITTED times.
                let clock = task.fluent_id(&format!("({})", crate::constraints::CLOCK_FLUENT));
                MonitorCtx {
                    end_op,
                    viol,
                    pending,
                    watch,
                    clock,
                }
            })
    } else {
        None
    };

    // FF_TEVAL_BUDGET caps search evaluations — the deterministic measuring
    // stick for A/B probes (eval budgets, never wall clock). Default unlimited.
    let cap: usize = std::env::var("FF_TEVAL_BUDGET")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(usize::MAX);
    let mut budget = cap;
    let r = solve_from_seeded_orbit_audited(
        &task,
        &kind,
        &dur_exprs,
        &inv,
        &task.initial(),
        &task.goal_pos,
        &task.goal_num,
        &[],
        &til_events,
        threads,
        tier,
        &mut budget,
        crate::search::retained_bytes_budget(),
        false,
        orbit.as_ref(),
        mctx.as_ref(),
        // solve-side: no per-call deadline — the process wall (FF_TIME_LIMIT)
        // owns this entry, exactly as before 0.24.
        None,
    );
    if std::env::var("FF_ORBIT_DEBUG").is_ok() {
        eprintln!(
            "orbit: solve_inner evals {} solved {}",
            cap - budget,
            r.is_some()
        );
    }
    r.map(|p| reconcile_durations(&task, &c, p))
}

/// Post-emission duration reconciliation (0.19 Phase 5b — the 0.18
/// refuted-hypothesis debt, map-analyzer's last three VAL-reds):
/// ε-separation can move a start across another op's write to a fluent
/// its DURATION expression reads, so the committed duration disagrees
/// with the expression at the EMITTED start time and VAL fails the
/// duration constraint. Replay the emitted plan chronologically (ends
/// before starts at an epoch, `validate`'s semantics) and CLAMP each
/// state-dependent duration into the `[min, max]` the domain expression
/// yields at that emitted state (a fixed `=` collapses to a point — the
/// re-evaluated value). Corrections move that interval's end, so the
/// pass iterates to a fixpoint (cap 4 rounds); a replay failure or
/// non-convergence returns the ORIGINAL plan — those instances stay
/// honestly red rather than half-corrected. Plans without
/// state-dependent durations return untouched on the first scan.
fn reconcile_durations(task: &PackedTask, c: &TemporalCompiled, plan: TimedPlan) -> TimedPlan {
    let modified = modified_fluents(task);
    let snap_by_start: HashMap<&str, &SnapInfo> = c
        .snaps
        .iter()
        .map(|s| (s.start_action.as_str(), s))
        .collect();
    let find = |disp: &str| task.op_display.iter().position(|d| d == disp);

    let original = plan.clone();
    let mut plan = plan;
    for _round in 0..4 {
        struct H<'a> {
            time: f64,
            op: usize,
            is_start: bool,
            zero_end: bool,
            /// step index + snap + args, for state-dependent starts only
            fix: Option<(usize, &'a SnapInfo, Vec<&'a str>)>,
        }
        let mut hs: Vec<H> = Vec::new();
        let mut any_state_dep = false;
        for (si, step) in plan.steps.iter().enumerate() {
            let mut it = step.action.splitn(2, ' ');
            let head = it.next().unwrap_or("");
            let rest = it.next();
            let with = |suffix: &str| match rest {
                Some(r) => format!("{head}{suffix} {r}"),
                None => format!("{head}{suffix}"),
            };
            match step.duration {
                Some(dur) => {
                    let start_name = format!("{head}-START");
                    let Some(snap) = snap_by_start.get(start_name.as_str()) else {
                        return original;
                    };
                    let args: Vec<&str> = rest
                        .map(|r| r.split_whitespace().collect())
                        .unwrap_or_default();
                    let bind = duration_bind(snap, &args);
                    let state_dep = [&snap.duration.min, &snap.duration.max]
                        .into_iter()
                        .flatten()
                        .any(|e| {
                            ground_duration_nexpr(e, &bind, task).is_some_and(|ne| {
                                let mut v = Vec::new();
                                ne.collect_fluents(&mut v);
                                v.iter().any(|&f| modified[f as usize])
                            })
                        });
                    any_state_dep |= state_dep;
                    let (Some(sop), Some(eop)) = (find(&with("-START")), find(&with("-END")))
                    else {
                        return original;
                    };
                    hs.push(H {
                        time: step.time,
                        op: sop,
                        is_start: true,
                        zero_end: false,
                        fix: state_dep.then_some((si, *snap, args)),
                    });
                    hs.push(H {
                        time: step.time + dur,
                        op: eop,
                        is_start: false,
                        zero_end: dur.abs() < EPS / 2.0,
                        fix: None,
                    });
                }
                None => {
                    let Some(op) = find(&step.action) else {
                        return original;
                    };
                    hs.push(H {
                        time: step.time,
                        op,
                        is_start: true,
                        zero_end: false,
                        fix: None,
                    });
                }
            }
        }
        if !any_state_dep {
            return plan;
        }
        let horizon = hs.iter().map(|h| h.time).fold(0.0f64, f64::max);
        for (t, name) in &c.til_ops {
            if *t <= horizon + EPS {
                let Some(op) = find(name) else {
                    return original;
                };
                hs.push(H {
                    time: *t,
                    op,
                    is_start: false,
                    zero_end: false,
                    fix: None,
                });
            }
        }
        hs.sort_by_key(|h| {
            (
                (h.time / EPS).round() as i64,
                epoch_rank(h.is_start, h.zero_end),
            )
        });

        let mut state = task.initial();
        let mut fixes: Vec<(usize, f64)> = Vec::new();
        for h in &hs {
            if let Some((si, snap, args)) = &h.fix {
                let committed = plan.steps[*si].duration.unwrap_or(0.0);
                let (lo, hi) = eval_duration_bounds(snap, args, task, &state);
                let mut want = committed;
                if let Some(min) = lo {
                    want = want.max(min);
                }
                if let Some(max) = hi {
                    want = want.min(max);
                }
                if (want - committed).abs() > 1e-9 {
                    fixes.push((*si, want));
                }
            }
            if !task.op_applicable(h.op, &state) {
                return original;
            }
            state = task.apply(h.op, &state);
        }
        if fixes.is_empty() {
            return plan; // fixpoint: every duration agrees with its emitted state
        }
        for (si, d) in fixes {
            plan.steps[si].duration = Some(d);
        }
        plan.makespan = plan
            .steps
            .iter()
            .map(|s| s.time + s.duration.unwrap_or(0.0))
            .fold(0.0f64, f64::max);
    }
    original // did not converge in 4 rounds — never emit a half-corrected plan
}

/// The SAT wing's emission seam (0.24 Phase 3): run a decoded, freshly
/// STN-scheduled raw plan through the SAME rite a search goal pop gets —
/// the 0.22 topological ε-separation over this task's interval invariants,
/// then post-emission duration reconciliation. `epsilon_separate` and
/// `reconcile_durations` stay private; the wing takes the whole rite or
/// nothing. `floor_to_search` is false by construction: the wing declines
/// TIL tasks, so from-zero re-timing is exactly the search-plan rule.
pub(crate) fn emit_scheduled(
    task: &PackedTask,
    c: &TemporalCompiled,
    inv: &InvMap,
    plan: TimedPlan,
) -> TimedPlan {
    let separated = epsilon_separate(task, inv, plan, false, None);
    reconcile_durations(task, c, separated)
}

/// Grounded `over all` invariant facts per END op id: (positive, negative)
/// atoms that must hold strictly INSIDE the interval — the search refuses
/// any happening that deletes a positive (or adds a negative) one while
/// the interval is pending (kiln-gap fixture: endpoint-only checking
/// accepted a bake spanning a delete+re-add outage; VAL rejects it).
/// Ops with non-conjunctive invariants are absent (endpoint-only, as
/// before). Numeric conjuncts (0.15 Phase 2, the fuel-gap fixture) carry
/// their grounded comparison plus the fluent ids it reads: a happening
/// that changes a read fluent re-evaluates the comparison on the
/// post-happening state, and only an actual true→false flip blocks —
/// a fuel decrease that stays above its floor sails through.
pub(crate) type InvMap =
    crate::hash::FxHashMap<usize, (Vec<u32>, Vec<u32>, Vec<(NumPre, Vec<u32>)>)>;

/// The h-surgery probe (0.21 Phase 8, opt-in `FF_H_ENDGATE=1`): derive the
/// start→end pair table `relaxed_extract`'s end-gate discount reads from
/// `build_kind`'s classification (`u32::MAX` = not a start). `None` when the
/// flag is unset, so the flag-off heuristic is provably byte-identical —
/// the discount pass keys on the table's presence, never on the env.
pub(crate) fn endgate_pairs(kind: &[Kind]) -> Option<Vec<u32>> {
    std::env::var("FF_H_ENDGATE").is_ok().then(|| {
        kind.iter()
            .map(|k| match k {
                Kind::Start { end_op, .. } => *end_op as u32,
                _ => u32::MAX,
            })
            .collect()
    })
}

/// TRPG-lite tables (0.23 Phase 4 probe 2, opt-in `FF_TRPG=1` at the call
/// site): per-op END fire anchors and TIL floors from the snap pairing,
/// plus the over-all-invariant WINDOWS each END's relaxed payout is gated
/// on — built once per task from `build_kind`'s classification, the
/// [`InvMap`], and the TIL agenda. Two window shapes are recognized, each
/// with a sound comparison (heuristic.rs `TrpgWindow` carries the full
/// argument):
///
/// - **Envelope**: every adder of the invariant fact is a rigid START that
///   unconditionally adds it and whose own paired END deletes it (TMS's
///   `(ready ?k)`, match-cellar's `(light ?m)`) — width vs width.
/// - **Static**: the fact's only exogenous fate is a TIL delete (no adders
///   at all, or only TIL adders) — an absolute close time.
///
/// Anything else (classical adders, conditional adds, state-dependent
/// provider durations, init-true alongside providers) builds no window:
/// the relaxation stays optimistic there, never wrong-side.
pub(crate) fn trpg_info(
    task: &PackedTask,
    kind: &[Kind],
    inv: &InvMap,
    til_events: &[(f64, usize)],
) -> crate::heuristic::TrpgInfo {
    use crate::heuristic::{TrpgInfo, TrpgWindow};
    let n = task.n_ops;
    let mut start_of = vec![u32::MAX; n];
    let mut lag = vec![0.0f64; n];
    let mut floor = vec![0.0f64; n];
    for (oi, k) in kind.iter().enumerate() {
        if let Kind::Start { dur, end_op, dexp } = *k {
            // Rigid durations only; a state-dependent END stays un-anchored
            // (time-blind for that pair — the optimistic side). The min
            // guard is defensive: grounded START/END names pair 1:1 today.
            if dexp == u32::MAX && (start_of[end_op] == u32::MAX || dur < lag[end_op]) {
                start_of[end_op] = oi as u32;
                lag[end_op] = dur;
            }
        }
    }
    for &(t, oi) in til_events {
        if t > floor[oi] {
            floor[oi] = t;
        }
    }
    let mut windows: Vec<Vec<TrpgWindow>> = vec![Vec::new(); n];
    for (&end_op, (pos, _neg, _num)) in inv.iter() {
        let mut wins: Vec<TrpgWindow> = Vec::new();
        for &p in pos {
            let mut adders: Vec<usize> = task.achievers(p as usize).map(|o| o as usize).collect();
            adders.sort_unstable();
            adders.dedup();
            let init_true = crate::bitset::test(&task.init_bits, p as usize);
            let envelope = !init_true
                && !adders.is_empty()
                && adders.iter().all(|&a| match kind[a] {
                    Kind::Start {
                        end_op: ae, dexp, ..
                    } => {
                        dexp == u32::MAX
                            && task.add.slice(a).contains(&p)
                            && task.del.slice(ae).contains(&p)
                    }
                    _ => false,
                });
            if envelope {
                let providers: Vec<(u32, f64)> = adders
                    .iter()
                    .filter_map(|&a| match kind[a] {
                        Kind::Start { dur, .. } => Some((a as u32, dur)),
                        _ => None,
                    })
                    .collect();
                wins.push(TrpgWindow {
                    fact: p,
                    providers,
                    close: f64::INFINITY,
                });
                continue;
            }
            let all_til = adders.iter().all(|&a| matches!(kind[a], Kind::Til));
            if adders.is_empty() || all_til {
                let dels: Vec<f64> = til_events
                    .iter()
                    .filter(|&&(_, o)| task.del.slice(o).contains(&p))
                    .map(|&(t, _)| t)
                    .collect();
                if !dels.is_empty() {
                    // No adders: the FIRST delete is final. TIL re-adds:
                    // the LAST window's close is the optimistic bound.
                    let close = if adders.is_empty() {
                        dels.iter().cloned().fold(f64::INFINITY, f64::min)
                    } else {
                        dels.iter().cloned().fold(f64::NEG_INFINITY, f64::max)
                    };
                    wins.push(TrpgWindow {
                        fact: p,
                        providers: Vec::new(),
                        close,
                    });
                }
            }
        }
        // Deterministic window order regardless of InvMap iteration.
        wins.sort_by_key(|w| w.fact);
        windows[end_op] = wins;
    }
    TrpgInfo {
        start_of,
        lag,
        floor,
        windows,
    }
}

/// Classify every grounded op as a durative Start (with resolved duration + paired
/// end op), End, Classical, or Skip (unresolvable). Shared by `solve` and the
/// decomposer (`tresolve`), built once per grounded task. The third result
/// is the [`InvMap`] of grounded interval invariants.
pub(crate) fn build_kind(
    task: &PackedTask,
    c: &TemporalCompiled,
) -> (Vec<Kind>, Vec<NExpr>, InvMap) {
    // Durations are constant or parameter-dependent. A duration reading only
    // UNMODIFIED fluents is resolved once against the initial state (the
    // historical path, bit-identical). One reading a fluent some op assigns
    // (model-train's `(- (tail-segment-position ?pred) (head-segment-position
    // ?t))`) is STATE-DEPENDENT: its grounded `NExpr` goes in the side table
    // and the search evaluates it per expansion against the node's state.
    let init = task.initial();
    let modified = modified_fluents(task);
    let snap_by_start: HashMap<&str, &SnapInfo> = c
        .snaps
        .iter()
        .map(|s| (s.start_action.as_str(), s))
        .collect();
    let end_names: HashSet<&str> = c.snaps.iter().map(|s| s.end_action.as_str()).collect();
    let til_names: HashSet<&str> = c.til_ops.iter().map(|(_, n)| n.as_str()).collect();
    let by_display: HashMap<&str, usize> = task
        .op_display
        .iter()
        .enumerate()
        .map(|(i, d)| (d.as_str(), i))
        .collect();
    let mut dur_exprs: Vec<NExpr> = Vec::new();
    let mut inv: InvMap = InvMap::default();
    let kinds = (0..task.n_ops)
        .map(|oi| {
            let disp = &task.op_display[oi];
            let head = disp.split_whitespace().next().unwrap_or("");
            if let Some(snap) = snap_by_start.get(head) {
                let args: Vec<&str> = disp.split_whitespace().skip(1).collect();
                let end_disp = disp.replacen("-START", "-END", 1);
                let end_op = match by_display.get(end_disp.as_str()) {
                    Some(&e) => e,
                    None => return Kind::Skip,
                };
                if !matches!(snap.invariant, Formula::True) {
                    let bind = duration_bind(snap, &args);
                    let mut pos = Vec::new();
                    let mut neg = Vec::new();
                    let mut num = Vec::new();
                    if ground_inv(
                        &snap.invariant,
                        &bind,
                        task,
                        &modified,
                        &mut pos,
                        &mut neg,
                        &mut num,
                    ) && !(pos.is_empty() && neg.is_empty() && num.is_empty())
                    {
                        inv.insert(end_op, (pos, neg, num));
                    }
                }
                let nexpr = snap
                    .duration
                    .chosen()
                    .and_then(|e| ground_duration_nexpr(e, &duration_bind(snap, &args), task));
                let state_dep = nexpr.as_ref().is_some_and(|ne| {
                    let mut v = Vec::new();
                    ne.collect_fluents(&mut v);
                    v.iter().any(|&f| modified[f as usize])
                });
                if state_dep {
                    let idx = dur_exprs.len() as u32;
                    dur_exprs.push(nexpr.unwrap());
                    // dur is unused for state-dependent starts (resolved per
                    // expansion); no init positivity gate — it may only
                    // become positive later.
                    Kind::Start {
                        dur: 0.0,
                        end_op,
                        dexp: idx,
                    }
                } else {
                    match eval_duration(snap, &args, task, &init) {
                        Some(dur) => Kind::Start {
                            dur,
                            end_op,
                            dexp: u32::MAX,
                        },
                        None => Kind::Skip,
                    }
                }
            } else if end_names.contains(head) {
                Kind::End
            } else if til_names.contains(head) {
                Kind::Til
            } else {
                Kind::Classical
            }
        })
        .collect();
    (kinds, dur_exprs, inv)
}

/// Collect a conjunctive invariant's grounded (positive, negative) fact
/// atoms and numeric comparisons. `true` = the shape is supported (static
/// `Eq` conjuncts are passed over; a numeric conjunct whose expressions
/// don't ground makes the whole op fall back to endpoint-only); `false`
/// = disjunctive/quantified structure, caller keeps endpoint-only checking
/// for the whole op. An atom that grounded to no task fact is skipped:
/// statically-true facts have no deleter, never-reachable ones no adder.
fn ground_inv(
    f: &Formula,
    bind: &HashMap<&str, &str>,
    task: &PackedTask,
    modified: &[bool],
    pos: &mut Vec<u32>,
    neg: &mut Vec<u32>,
    num: &mut Vec<(NumPre, Vec<u32>)>,
) -> bool {
    match f {
        Formula::True | Formula::Eq(..) => true,
        Formula::Comp(op, lhs, rhs) => {
            let (Some(l), Some(r)) = (
                ground_duration_nexpr(lhs, bind, task),
                ground_duration_nexpr(rhs, bind, task),
            ) else {
                return false;
            };
            let np = NumPre {
                op: *op,
                lhs: l,
                rhs: r,
            };
            let mut reads = Vec::new();
            np.lhs.collect_fluents(&mut reads);
            np.rhs.collect_fluents(&mut reads);
            // A comparison over UNWRITTEN fluents can never flip — skip it
            // (start_pre / end_pre already check it at the endpoints).
            if reads.iter().any(|&f| modified[f as usize]) {
                num.push((np, reads));
            }
            true
        }
        Formula::And(fs) => fs
            .iter()
            .all(|g| ground_inv(g, bind, task, modified, pos, neg, num)),
        Formula::Atom(p, args) => {
            if let Some(fid) = ground_atom_id(p, args, bind, task) {
                pos.push(fid);
            }
            true
        }
        Formula::Not(g) => match &**g {
            Formula::Atom(p, args) => {
                if let Some(fid) = ground_atom_id(p, args, bind, task) {
                    neg.push(fid);
                }
                true
            }
            _ => false,
        },
        _ => false,
    }
}

fn ground_atom_id(
    p: &crate::types::Sym,
    args: &[Term],
    bind: &HashMap<&str, &str>,
    task: &PackedTask,
) -> Option<u32> {
    let mut disp = String::from("(");
    disp.push_str(p);
    for t in args {
        disp.push(' ');
        match t {
            Term::Const(c) => disp.push_str(c),
            Term::Var(v) => disp.push_str(bind.get(v.as_str())?),
        }
    }
    disp.push(')');
    task.fact_id(&disp).map(|x| x as u32)
}

/// Fluents any op assigns (numeric effects, incl. conditional) — a duration
/// reading one is STATE-DEPENDENT (resolved per expansion / at start time),
/// not fixable against init. Shared by `build_kind` and `validate`.
fn modified_fluents(task: &PackedTask) -> Vec<bool> {
    let mut modified = vec![false; task.fv0.len()];
    for oi in 0..task.n_ops {
        for ne in task.num_eff.slice(oi) {
            modified[ne.target as usize] = true;
        }
        for ce in task.cond_effs(oi) {
            for ne in &ce.num {
                modified[ne.target as usize] = true;
            }
        }
    }
    modified
}

/// Ground a duration expression to a fluent-id `NExpr` (params bound
/// positionally). `None` if a referenced fluent didn't ground.
fn ground_duration_nexpr(e: &Expr, bind: &HashMap<&str, &str>, task: &PackedTask) -> Option<NExpr> {
    Some(match e {
        Expr::Num(n) => NExpr::Num(*n),
        Expr::Fluent(name, terms) => {
            let mut disp = String::from("(");
            disp.push_str(name);
            for t in terms {
                disp.push(' ');
                match t {
                    Term::Const(c) => disp.push_str(c),
                    Term::Var(v) => disp.push_str(bind.get(v.as_str())?),
                }
            }
            disp.push(')');
            // Two-source (0.21 Phase 6): a compacted-away DEFINED static
            // grounds straight to its value — same f64 the full table held.
            match task.fluent_id(&disp) {
                Some(id) => NExpr::Fluent(id as u32),
                None => NExpr::Num(task.static_fluent(&disp)?),
            }
        }
        Expr::Add(a, b) => NExpr::Add(
            Box::new(ground_duration_nexpr(a, bind, task)?),
            Box::new(ground_duration_nexpr(b, bind, task)?),
        ),
        Expr::Sub(a, b) => NExpr::Sub(
            Box::new(ground_duration_nexpr(a, bind, task)?),
            Box::new(ground_duration_nexpr(b, bind, task)?),
        ),
        Expr::Mul(a, b) => NExpr::Mul(
            Box::new(ground_duration_nexpr(a, bind, task)?),
            Box::new(ground_duration_nexpr(b, bind, task)?),
        ),
        Expr::Div(a, b) => NExpr::Div(
            Box::new(ground_duration_nexpr(a, bind, task)?),
            Box::new(ground_duration_nexpr(b, bind, task)?),
        ),
        Expr::Neg(a) => NExpr::Neg(Box::new(ground_duration_nexpr(a, bind, task)?)),
    })
}

/// Goal-relevance op mask (`true` = keep). Backward closure from the goal: an op is
/// relevant if it ADDS or DELETES a relevant fact, or INCREASES a relevant resource
/// (incl. via a conditional effect); marking it pulls its preconditions (positive
/// facts, numeric `>=` thresholds) and consumed resources into the relevant set,
/// transitively. Ops that cannot contribute — e.g. `forage-food`/`gather-herbs` when
/// food/herbs are in no recipe the goal needs: unbounded accumulators that otherwise
/// explode the complete search with food=1,2,3,… states — are dropped. Applied to
/// BOTH phases: phase 1 (helpful) is usually stuck under delete-relaxation anyway;
/// the win is letting the COMPLETE phase 2 solve within the relevant subspace instead
/// of drowning in irrelevant accumulation. Sound (completeness-preserving) because a
/// pruned op neither produces nor consumes nor toggles anything any solution needs —
/// the `del`-of-relevant clause conservatively keeps re-enablers of negative
/// preconditions. Necessary travel is kept: a relevant op's `(at a l)` precond makes
/// the travel achieving it relevant, transitively along the route.
fn relevant_op_mask(
    task: &PackedTask,
    goal_pos: &[u32],
    goal_num: &[NumPre],
    tight: bool,
) -> Vec<bool> {
    let mut rel_fact: crate::hash::FxHashSet<u32> = goal_pos.iter().copied().collect();
    let mut rel_res: crate::hash::FxHashSet<u32> = goal_num
        .iter()
        .filter_map(|np| as_threshold(np).map(|(t, _)| t))
        .collect();
    // A goal this mask cannot READ must disarm it, never empty it (0.25
    // Phase 4, the pathways decode): a purely numeric goal whose LHS is
    // a SUM — `(>= (+ (available a) (available b)) k)` — matches no
    // canonical threshold, both seed sets come up empty, and the closure
    // below would mark NOTHING: every op pruned, the pass "exhausts" an
    // empty space instantly. Seed every fluent such a goal reads instead
    // — conservative (a superset is always sound), and the unreadable
    // goal keeps a meaningful mask instead of a lying one.
    if rel_fact.is_empty() && rel_res.is_empty() {
        for np in goal_num {
            let mut fs = Vec::new();
            np.lhs.collect_fluents(&mut fs);
            np.rhs.collect_fluents(&mut fs);
            rel_res.extend(fs);
        }
    }
    // TIGHT mode: a resource is "produced" only by its single best-yield producer, so
    // marking (say) `planks` relevant pulls in `saw-planks` but NOT the alternative
    // producer `haul-cargo` — which would otherwise drag the whole logistics subsystem
    // into the relevant set and re-explode. best_end[r] = that producer's op id.
    let best_end: Vec<Option<usize>> = if tight {
        (0..task.fv0.len())
            .map(|r| best_producer(task, r as u32).map(|(o, _)| o))
            .collect()
    } else {
        Vec::new()
    };
    let produces = |oi: usize, t: u32| -> bool {
        !tight || best_end.get(t as usize).copied().flatten() == Some(oi)
    };
    let mut relevant = vec![false; task.n_ops];
    loop {
        let mut changed = false;
        // range loop: the body both reads task slices by `oi` and writes `relevant[oi]`.
        #[allow(clippy::needless_range_loop)]
        for oi in 0..task.n_ops {
            if relevant[oi] {
                continue;
            }
            let touches_fact = task.add.slice(oi).iter().any(|f| rel_fact.contains(f))
                || task.del.slice(oi).iter().any(|f| rel_fact.contains(f));
            let inc_res = task.num_eff.slice(oi).iter().any(|ne| {
                matches!(ne.op, AssignOp::Increase)
                    && rel_res.contains(&ne.target)
                    && produces(oi, ne.target)
            });
            let cond_rel = task.cond_effs(oi).any(|ce| {
                ce.add.iter().any(|f| rel_fact.contains(f))
                    || ce.del.iter().any(|f| rel_fact.contains(f))
                    || ce.num.iter().any(|ne| {
                        matches!(ne.op, AssignOp::Increase) && rel_res.contains(&ne.target)
                    })
            });
            if touches_fact || inc_res || cond_rel {
                relevant[oi] = true;
                changed = true;
                for &f in task.pre_pos.slice(oi) {
                    rel_fact.insert(f);
                }
                for np in task.pre_num.slice(oi) {
                    if let Some((t, _)) = as_threshold(np) {
                        rel_res.insert(t);
                    }
                }
                for ne in task.num_eff.slice(oi) {
                    if matches!(ne.op, AssignOp::Decrease) {
                        rel_res.insert(ne.target);
                    }
                }
                for ce in task.cond_effs(oi) {
                    for &f in &ce.cond_pos {
                        rel_fact.insert(f);
                    }
                    for ne in &ce.num {
                        if matches!(ne.op, AssignOp::Decrease) {
                            rel_res.insert(ne.target);
                        }
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }
    relevant
}

/// Solve toward an ARBITRARY `(goal_pos, goal_num)` from an arbitrary `start` state
/// over a shared grounded temporal task — the reusable subplanner the decomposer
/// (`tresolve`) calls per contract. `forbidden` masks ops (sibling protection; empty
/// = none). `tier` is the demand tier this pass runs at — threaded explicitly so
/// the escalation ladder can retry at `Full` without touching process-global state.
/// `solve_monolithic` is the whole-task wrapper (start = init, goal = task goal, no
/// forbidden); `temporal::solve` is that plus the on-failure escalation ladder.
///
/// Multi-pass decision-epoch search: a fast pass restricting start/classical
/// expansion to FF helpful actions, then unrestricted complete passes on failure
/// (tight-masked → sound-masked → unmasked; see the pruning block below).
/// Phase-1 key = W_G*g + W_H*h + W_L*(unmet numeric landmarks) + the converging-
/// resource demand deficit; the complete passes use the original pure-h key.
#[allow(clippy::too_many_arguments)]
pub(crate) fn solve_from(
    task: &PackedTask,
    kind: &[Kind],
    dur_exprs: &[NExpr],
    inv: &InvMap,
    start: &State,
    goal_pos: &[u32],
    goal_num: &[NumPre],
    forbidden: &[bool],
    til_events: &[(f64, usize)],
    threads: usize,
    tier: DemandMode,
    budget: &mut usize,
    node_bytes: usize,
) -> Option<TimedPlan> {
    solve_from_seeded_orbit(
        task, kind, dur_exprs, inv, start, goal_pos, goal_num, forbidden, til_events, threads,
        tier, budget, node_bytes, false, None,
    )
}

/// [`solve_from`] with `seed_til_h`: seed every node's heuristic state with
/// the ADD effects of its still-pending TIL events, so an outage the agenda
/// will REPAIR does not read as a relaxed dead end (a think can wait
/// through it — 0.14 Phase 3). Session-only: the CLI/corpus paths pass
/// `false` and stay byte-identical.
#[allow(clippy::too_many_arguments)]
pub(crate) fn solve_from_seeded(
    task: &PackedTask,
    kind: &[Kind],
    dur_exprs: &[NExpr],
    inv: &InvMap,
    start: &State,
    goal_pos: &[u32],
    goal_num: &[NumPre],
    forbidden: &[bool],
    til_events: &[(f64, usize)],
    threads: usize,
    tier: DemandMode,
    budget: &mut usize,
    node_bytes: usize,
    seed_til_h: bool,
) -> Option<TimedPlan> {
    solve_from_seeded_orbit(
        task, kind, dur_exprs, inv, start, goal_pos, goal_num, forbidden, til_events, threads,
        tier, budget, node_bytes, seed_til_h, None,
    )
}

/// [`solve_from_seeded`] with orbit canonicalization of the visited key
/// (0.14 ext Phase 10) — passed from callers that hold the LIFTED
/// domain/problem needed for detection.
#[allow(clippy::too_many_arguments)]
pub(crate) fn solve_from_seeded_orbit(
    task: &PackedTask,
    kind: &[Kind],
    dur_exprs: &[NExpr],
    inv: &InvMap,
    start: &State,
    goal_pos: &[u32],
    goal_num: &[NumPre],
    forbidden: &[bool],
    til_events: &[(f64, usize)],
    threads: usize,
    tier: DemandMode,
    budget: &mut usize,
    node_bytes: usize,
    seed_til_h: bool,
    orbit: Option<&crate::orbits::OrbitMap>,
) -> Option<TimedPlan> {
    solve_from_seeded_orbit_audited(
        task, kind, dur_exprs, inv, start, goal_pos, goal_num, forbidden, til_events, threads,
        tier, budget, node_bytes, seed_til_h, orbit, None, None,
    )
}

/// [`solve_from_seeded`] with a per-call WALL deadline checked at the pass-
/// ladder boundaries (0.24 Phase 5, the session's budget-stamped think).
/// Coarse by design: a pass already in flight is never interrupted by THIS
/// deadline — the in-loop temporal checkpoints (0.24 Phase 6) ride the
/// process wall (`FF_TIME_LIMIT`), and folding the per-think deadline into
/// that cached copy is a named seam left for the wing integration.
/// `deadline: None` is byte-identical to [`solve_from_seeded`].
#[allow(clippy::too_many_arguments)]
pub(crate) fn solve_from_seeded_deadline(
    task: &PackedTask,
    kind: &[Kind],
    dur_exprs: &[NExpr],
    inv: &InvMap,
    start: &State,
    goal_pos: &[u32],
    goal_num: &[NumPre],
    forbidden: &[bool],
    til_events: &[(f64, usize)],
    threads: usize,
    tier: DemandMode,
    budget: &mut usize,
    node_bytes: usize,
    seed_til_h: bool,
    deadline: Option<(crate::clock::Clock, f64)>,
) -> Option<TimedPlan> {
    solve_from_seeded_orbit_audited(
        task, kind, dur_exprs, inv, start, goal_pos, goal_num, forbidden, til_events, threads,
        tier, budget, node_bytes, seed_til_h, None, None, deadline,
    )
}

/// Monitor-compile context for the temporal search (0.23 Phase 2), built by
/// `solve_inner` when the task went through `constraints::compile`.
pub(crate) struct MonitorCtx {
    /// The grounded `TRAJ-END` op: stripped from reconstructed plans,
    /// re-applied by the emitted-order audit.
    pub(crate) end_op: usize,
    /// Grounded HARD-monitor `TRAJ{i}-VIOL` fact ids. A VIOL fact has no
    /// deleter, and every hard acceptance requires its absence — a state
    /// carrying one is a dead end BY CONSTRUCTION. The search prunes such
    /// successors at birth, because the delete relaxation cannot see it:
    /// the ACC latch's `¬VIOL` is a cond_neg the relaxed exploration is
    /// optimistic about, so violated states read h=1 forever and their
    /// start-spam class floods the complete pass (the tsafe fixture drowned
    /// at the 400k node cap exactly this way while the compliant branch
    /// starved at h=2). Sound for HARD monitors only — the premise holds on
    /// the temporal path because `constraints::gate` rejects soft
    /// constraints on durative domains (revisit when the
    /// complex-preferences unlock lands soft VIOL facts here).
    pub(crate) viol: Vec<u32>,
    /// The shared monitor transitions that ADD one of those VIOL facts —
    /// the PENDING-violation conditions. Source-state observation runs one
    /// happening late, so a state where such a condition already holds is
    /// a ZOMBIE the VIOL check cannot see yet: every monitored successor
    /// flips VIOL on its next observation, and ending the plan there fails
    /// the acceptance's S_n side (each VIOL-carrying operator's acceptance
    /// conjoins exactly ¬condition over S_n) — doomed either way. Without
    /// this the deployed-before-tested class of tord sat at h=1 spawning
    /// start-copies forever while the compliant branch starved at h=2.
    pub(crate) pending: Vec<crate::packed::CondEff>,
    /// Per shared monitor transition: the FACT atoms its condition reads
    /// (cond_pos ∪ cond_neg). The audit-red re-emission hands these to
    /// ε-separation as same-slot ordering edges — a start and an end whose
    /// unconditional effects both touch one transition's read set keep the
    /// start first, the direction the ends-first tie-break cannot reach
    /// (epsmon: B-START's `q` must land before C-END's delete of `p`, or
    /// the emitted slot exposes `¬p ∧ ¬q` the search never observed).
    pub(crate) watch: Vec<Vec<u32>>,
    /// The grounded `TRAJ-CLOCK` fluent id (0.24 Phase 4 — stage c), when
    /// any timed operator survived static simplification. The search stamps
    /// the decision-epoch time into every state block (b) creates (block
    /// (a) successors inherit their parent's epoch with the state), so
    /// every state carries the time it BEGAN and a timed monitor's numeric
    /// condition reads its SOURCE state's epoch. Armed, it also floors
    /// ε-emission to search times (the TIL rule's argument: the search
    /// placed every happening at a deadline-feasible instant) and makes the
    /// audit re-stamp the replay from EMITTED times — the times VAL reads.
    pub(crate) clock: Option<usize>,
}

impl MonitorCtx {
    fn doomed_state(&self, task: &PackedTask, state: &State) -> bool {
        self.viol
            .iter()
            .any(|&f| crate::bitset::test(&state.bits, f as usize))
            || self.pending.iter().any(|ce| task.cond_holds(ce, state))
    }
}

/// [`solve_from_seeded_orbit`] with the monitor context armed (0.23
/// Phase 2): hard-VIOL states prune at generation, and every goal pop's
/// EMITTED (ε-separated) schedule is replayed monitor-side before it is
/// returned — a red replay keeps searching instead of shipping a plan whose
/// emission order broke a constraint the search order satisfied. `None` =
/// byte-identical to [`solve_from_seeded_orbit`].
#[allow(clippy::too_many_arguments)]
pub(crate) fn solve_from_seeded_orbit_audited(
    task: &PackedTask,
    kind: &[Kind],
    dur_exprs: &[NExpr],
    inv: &InvMap,
    start: &State,
    goal_pos: &[u32],
    goal_num: &[NumPre],
    forbidden: &[bool],
    til_events: &[(f64, usize)],
    threads: usize,
    tier: DemandMode,
    budget: &mut usize,
    node_bytes: usize,
    seed_til_h: bool,
    orbit: Option<&crate::orbits::OrbitMap>,
    mctx: Option<&MonitorCtx>,
    deadline: Option<(crate::clock::Clock, f64)>,
) -> Option<TimedPlan> {
    // Fail fast on statically unproducible goals — nothing any pass could reach.
    if statically_unsolvable(task, start, goal_pos, goal_num) {
        return None;
    }
    // Landmarks are ALWAYS on (phase-1 key), so seed them from the numeric goal ONLY
    // — keeping the default path byte-identical. The predicate-goal thresholds (which
    // would change default ordering) ride the FF_TDEMAND-gated demand seed instead.
    let landmarks = extract_landmarks(task, goal_num);
    // Converging-resource demand guidance (FF_TDEMAND, default OFF → empty → the
    // phase-1 key is bit-identical to the prior temporal search). Phase 2 (the
    // complete pure-h pass) is unaffected regardless, so completeness is preserved.
    let w = std::env::var("FF_TDEMAND_W")
        .ok()
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(3);
    let demand = if tier != DemandMode::Off {
        // demand seed = numeric goal (always) + numeric thresholds implied by
        // PREDICATE goals' achievers (Full tier only — so `(built-wall)` drives the
        // blocks>=4 chain). The predicate half is gated off by default because it
        // reads a renewable-pool guard (e.g. `(>= (avail) 1)`) as accumulation demand
        // and serializes concurrency domains; the numeric half is the measured win.
        let mut seed: Vec<NumPre> = goal_num.to_vec();
        if tier == DemandMode::Full {
            seed.extend(predicate_goal_thresholds(task, kind, goal_pos));
        }
        let d = compute_demand(task, kind, &seed, w);
        if std::env::var("FF_RES_DEBUG").is_ok() {
            let pretty: Vec<(String, i32)> = d
                .res
                .iter()
                .map(|&(f, a)| (task.fluent_names[f as usize].clone(), a))
                .collect();
            eprintln!("[TDEMAND] w={w} total={} resources={:?}", d.total, pretty);
        }
        d
    } else {
        Demand::empty()
    };
    // Goal-relevance pruning (default-on with the demand tiers; `FF_NOREL` disables
    // pruning alone, `FF_NO_TDEMAND` restores the pristine pre-v0.2 path entirely).
    // Two masks: SOUND (every producer of each relevant resource) and TIGHT (only the
    // single best-yield producer — drops alternative-recipe subsystems like logistics
    // for `planks`). Four passes: helpful (sound) → full+tight → full+sound →
    // full+unmasked. The tight pass solves the conjunctive/structural builds without
    // exploding; the sound pass solves within the relevant subspace instead of
    // drowning in irrelevant unbounded accumulators (food=1,2,3,…); the final
    // unmasked pass makes completeness UNCONDITIONAL — even a hypothetical mask bug
    // cannot lose coverage, it can only cost time on unsolvable inputs.
    // Graduated from the Full tier in v0.3.0: `flour >= 2` on a fully-featured hub
    // (rpg-world bread-line) needs pruning to solve at all — the default search
    // exhausted its node budget in the irrelevant-accumulator swamp.
    let on = tier != DemandMode::Off && std::env::var("FF_NOREL").is_err();
    let sound = if on {
        relevant_op_mask(task, goal_pos, goal_num, false)
    } else {
        Vec::new()
    };
    let tight = if on {
        relevant_op_mask(task, goal_pos, goal_num, true)
    } else {
        Vec::new()
    };
    let dbg = std::env::var("FF_RES_DEBUG").is_ok();
    if on && dbg {
        eprintln!(
            "[TREL] sound {}/{}  tight {}/{}",
            sound.iter().filter(|&&b| b).count(),
            sound.len(),
            tight.iter().filter(|&&b| b).count(),
            tight.len()
        );
    }
    // Ladder dedup (0.26 F3, the trucks/storage-time decode): when the
    // masks keep everything the four passes are VERBATIM re-runs of one
    // search — same task, same mask semantics (an all-true mask is the
    // unmasked pass, `allow` below), same deterministic caps — and on
    // storage-time i15 that burned ~70 % of a 60 s wall re-deriving
    // identical stats. A pass whose inputs equal an earlier pass's is
    // skipped: tight ≡ sound drops the tight pass, an all-true sound mask
    // drops the unmasked backstop (completeness is unchanged — the pass
    // that ran WAS the unmasked complete pass). `FF_NO_LADDER_DEDUP=1`
    // restores the quartet.
    let dedup = std::env::var("FF_NO_LADDER_DEDUP").is_err();
    let tight_dup = on && dedup && tight == sound;
    let sound_all = on && dedup && sound.iter().all(|&b| b);
    if dbg && (tight_dup || sound_all) {
        eprintln!(
            "[TREL] ladder dedup: tight pass {}, unmasked pass {}",
            if tight_dup {
                "skipped (≡ sound)"
            } else {
                "kept"
            },
            if sound_all {
                "skipped (sound keeps all)"
            } else {
                "kept"
            }
        );
    }
    // The escalation rung's identity read: the Full tier differs from
    // this one ONLY in the predicate-goal thresholds it adds to the demand
    // seed, so if those change nothing the Full re-run is the same quartet
    // again (trucks-time i12: `[TDEMAND] total=0` on every rung, the whole
    // ladder run twice). Computed here, where the task exists, and read
    // by `solve_ladder` after this tier fails.
    if tier == DemandMode::Numeric {
        let mut full_seed: Vec<NumPre> = goal_num.to_vec();
        full_seed.extend(predicate_goal_thresholds(task, kind, goal_pos));
        let full = compute_demand(task, kind, &full_seed, w);
        let identical = full.res == demand.res && full.total == demand.total;
        FULL_TIER_IDENTICAL.with(|c| c.set(Some(identical)));
    }
    // The budget spans the WHOLE pass ladder (a think bounds everything);
    // RefCell keeps the closure's reborrow simple in serial control flow.
    let budget = std::cell::RefCell::new(budget);
    let go = |rel: &[bool], prune: bool, tlama: bool| {
        // The per-call deadline (0.24 Phase 5): checked at PASS entry only
        // — a spent wall stops the ladder from opening another pass, and a
        // pass in flight is never interrupted by THIS deadline (the
        // in-loop checkpoints inside temporal_search, 0.24 Phase 6, read
        // the cached PROCESS wall; folding the per-think deadline into
        // that copy is the named seam, deliberately not taken here).
        if deadline
            .as_ref()
            .is_some_and(|(t0, total)| t0.elapsed_secs() >= *total)
        {
            return None;
        }
        temporal_search(
            task,
            kind,
            dur_exprs,
            inv,
            &landmarks,
            &demand,
            start,
            goal_pos,
            goal_num,
            forbidden,
            rel,
            til_events,
            prune,
            tlama,
            threads,
            &mut budget.borrow_mut(),
            node_bytes,
            seed_til_h,
            orbit,
            mctx,
        )
    };
    go(&sound, true, false)
        // The TLAMA rung (0.11 Phase 1) — MEASURED NEGATIVE, opt-in via
        // FF_TLAMA=1. Three variants, none positive: the key-term mixed
        // into the pruned pass fought h (crew 50/50 → 36/50); the unbounded
        // rung taxed the wall (sokoban-t −3); bounded at 50k nodes it
        // yielded zero new coverage anywhere. The recorded diagnosis: snap
        // tasks' fact landmarks are dominated by RUNNING-token chains that
        // accept in path order REGARDLESS of choices, so the unaccepted
        // count carries almost no branching signal on these walls — unlike
        // barman's classical landmarks, which order deep resource chains.
        .or_else(|| {
            if std::env::var("FF_TLAMA").is_ok() {
                go(&sound, true, true)
            } else {
                None
            }
        })
        .or_else(|| {
            if on && !tight_dup {
                go(&tight, false, false)
            } else {
                None
            }
        })
        .or_else(|| go(&sound, false, false))
        // Unmasked complete backstop — only distinct from the previous pass when
        // pruning is on (off ⇒ `sound` is already empty ⇒ pass 3 was unmasked)
        // and the sound mask dropped something (dedup above).
        .or_else(|| {
            if on && !sound_all {
                go(&[], false, false)
            } else {
                None
            }
        })
}

/// Static unproducibility: is some goal conjunct impossible to ever achieve because
/// NOTHING in the grounded task can move it? Two sound, instant checks:
/// - a positive goal fact not true in `start` that **no op adds** (plain or
///   conditional effect — TIL appliers are ops too, so exogenous adds count);
/// - a `>=`/`>` numeric threshold not met in `start` whose fluent **no op can
///   possibly raise** (an effect "can raise" unless it provably never does:
///   `increase` by a constant ≤ 0 or `decrease` by a constant ≥ 0; `assign`/
///   `scale-up`/`scale-down`/non-constant deltas all count as potential raisers).
///
/// A `true` here means every search pass would exhaust its budget and fail anyway —
/// e.g. rpg-world `bread-line` goals on `(bread) >= 2` but no action produces
/// `bread`, and the search burned ~45 s across passes proving it. This check makes
/// such instances (and decomposer contracts) fail in microseconds. It never changes
/// a *found* plan, only converts an exhaustive failure into an instant one.
pub(crate) fn statically_unsolvable(
    task: &PackedTask,
    start: &State,
    goal_pos: &[u32],
    goal_num: &[NumPre],
) -> bool {
    let fact_true = |f: u32| (start.bits[f as usize / 64] >> (f as usize % 64)) & 1 == 1;
    let never_raises = |ne: &NumEff| match (&ne.op, &ne.value) {
        (AssignOp::Increase, NExpr::Num(w)) => w <= &0.0,
        (AssignOp::Decrease, NExpr::Num(w)) => w >= &0.0,
        _ => false,
    };
    let some_op_adds = |g: u32| {
        (0..task.n_ops).any(|oi| {
            task.add.slice(oi).contains(&g) || task.cond_effs(oi).any(|ce| ce.add.contains(&g))
        })
    };
    let some_op_raises = |t: u32| {
        (0..task.n_ops).any(|oi| {
            task.num_eff
                .slice(oi)
                .iter()
                .any(|ne| ne.target == t && !never_raises(ne))
                || task
                    .cond
                    .slice(oi)
                    .iter()
                    .any(|ce| ce.num.iter().any(|ne| ne.target == t && !never_raises(ne)))
        })
    };
    for &g in goal_pos {
        if !fact_true(g) && !some_op_adds(g) {
            return true;
        }
    }
    for np in goal_num {
        if let Some((t, _)) = as_threshold(np) {
            let already = eval_numpre(np, &start.fv, &start.fdef) == Some(true);
            if !already && !some_op_raises(t) {
                return true;
            }
        }
    }
    false
}

/// A numeric `>=`/`>` threshold `(fluent, value)`, or `None` if `np` isn't of that
/// canonical recipe-gate shape.
fn as_threshold(np: &NumPre) -> Option<(u32, f64)> {
    match (&np.op, &np.lhs, &np.rhs) {
        (CompOp::Ge | CompOp::Gt, NExpr::Fluent(t), NExpr::Num(w)) => Some((*t, *w)),
        _ => None,
    }
}

/// Numeric `>=` thresholds implied by the achievers of the PREDICATE goal facts: for
/// each goal fact, the op that adds it (the END snap) gates on numeric preconditions
/// that live on the matching START snap — bridge END->START via the RUNNING token
/// exactly as `extract_landmarks` does, and collect those `>=` preconds. Lets a
/// predicate goal like `(built-wall)` seed the `blocks>=4` demand chain (Stage 0).
fn predicate_goal_thresholds(task: &PackedTask, kind: &[Kind], goal_pos: &[u32]) -> Vec<NumPre> {
    let mut out: Vec<NumPre> = Vec::new();
    let collect_thr = |oi: usize, out: &mut Vec<NumPre>| {
        for pre in task.pre_num.slice(oi) {
            if as_threshold(pre).is_some() {
                out.push(pre.clone());
            }
        }
    };
    for &gf in goal_pos {
        for oi in task.achievers(gf as usize) {
            let oi = oi as usize;
            collect_thr(oi, &mut out); // classical / direct numeric precond
            for &f in task.pre_pos.slice(oi) {
                for start in task.achievers(f as usize) {
                    if matches!(kind[start as usize], Kind::Start { .. }) {
                        collect_thr(start as usize, &mut out); // bridged START precond
                    }
                }
            }
        }
    }
    out
}

/// Numeric-threshold landmarks: the transitive closure of the `>=` preconditions of
/// the ops that *increase* each goal fluent. The delete-relaxed extraction drops
/// these (it never recurses on `pre_num`), so on a converging DAG — where two inputs
/// are separate numeric thresholds feeding one join — `h` goes flat. Counting how
/// many a state has NOT met gives each converging input its own descending term in
/// the phase-1 key, restoring the gradient the FF count lacks.
fn extract_landmarks(task: &PackedTask, seed: &[NumPre]) -> Vec<NumPre> {
    let mut out: Vec<NumPre> = Vec::new();
    let mut seen: HashSet<(u32, u64)> = HashSet::new();
    let mut work: Vec<NumPre> = seed.to_vec();
    let mut iters = 0usize;
    while let Some(np) = work.pop() {
        iters += 1;
        if iters > 8000 {
            break; // safety cap against accumulator cycles
        }
        let Some((t, w)) = as_threshold(&np) else {
            continue;
        };
        if !seen.insert((t, w.to_bits())) {
            continue;
        }
        out.push(np.clone());
        let add_pre_num = |oi: usize, work: &mut Vec<NumPre>| {
            for pre in task.pre_num.slice(oi) {
                if as_threshold(pre).is_some() {
                    work.push(pre.clone());
                }
            }
        };
        // recurse toward the recipe inputs of ops that INCREASE fluent `t`.
        for &oi in task.neff_by_fluent.slice(t as usize) {
            let oi = oi as usize;
            let increases = task
                .num_eff
                .slice(oi)
                .iter()
                .any(|ne| ne.target == t && matches!(ne.op, AssignOp::Increase));
            if !increases {
                continue;
            }
            // (a) classical case: numeric preconds sit on the increasing op itself.
            add_pre_num(oi, &mut work);
            // (b) snap-compiled case: the increase is on the END snap, but the
            // recipe's numeric inputs are on the matching START snap — bridge via the
            // RUNNING token (END requires it, START adds it).
            for &f in task.pre_pos.slice(oi) {
                for start in task.achievers(f as usize) {
                    add_pre_num(start as usize, &mut work);
                }
            }
        }
    }
    out
}

/// Summed DEFICIT of the landmark thresholds in `(fv, fdef)` — for each `(fluent >=
/// want)` landmark, how far below `want` the fluent is. Unlike a binary met/unmet
/// count this gives a gradient across MULTIPLE rounds (e.g. steel>=2 descends 2→1→0),
/// so deep/wide converging accumulation gets guidance, not just single assembly.
fn landmark_deficit(landmarks: &[NumPre], fv: &[f64], fdef: &[bool]) -> i64 {
    landmarks
        .iter()
        .map(|np| match as_threshold(np) {
            Some((t, want)) => {
                let cur = if fdef[t as usize] {
                    fv[t as usize]
                } else {
                    0.0
                };
                (want - cur).max(0.0).ceil() as i64
            }
            None => 0,
        })
        .sum()
}

thread_local! {
    /// The ladder-dedup identity read (0.26 F3): set by the numeric-tier
    /// pass function to whether the Full tier's demand would equal its own,
    /// cleared by `solve_ladder` before each ladder. Thread-local because
    /// the ladder and its pass function share the calling thread and
    /// nothing else may observe it.
    static FULL_TIER_IDENTICAL: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Total resource DEMAND implied by the numeric goal, regressed down the recipe
/// DAG. A `(fluent >= want)` goal needs `want` of that fluent; its best (highest-
/// yield) producer needs `ceil(want / yield)` applications, each consuming its
/// inputs — recurse. Unlike the per-recipe landmark thresholds (`ingots >= 1`), this
/// captures the FULL multi-round quantity (`steel >= 2` ⇒ ingots/coal/ore ≥ 2,
/// logs ≥ 4) that the delete-relaxed heuristic — which reuses each consumed unit —
/// never demands. `weight` 0 / empty `res` ⇒ the whole term is inert (heap key
/// bit-identical), so the default temporal path is unchanged.
struct Demand {
    res: Vec<(u32, i32)>,
    idx: FxHashMap<u32, usize>,
    total: i32,
    weight: i64,
}

impl Demand {
    fn empty() -> Self {
        Demand {
            res: Vec::new(),
            idx: FxHashMap::default(),
            total: 0,
            weight: 0,
        }
    }
}

/// The highest base-yield op that increases fluent `t` (raw resources have a gather
/// producer with no numeric inputs, so regression bottoms out there). Conditional
/// (role-bonus) increases are ignored — the base yield is the safe estimate.
fn best_producer(task: &PackedTask, t: u32) -> Option<(usize, i32)> {
    let mut best: Option<(usize, i32)> = None;
    for &oi in task.neff_by_fluent.slice(t as usize) {
        let oi = oi as usize;
        for ne in task.num_eff.slice(oi) {
            if ne.target == t && matches!(ne.op, AssignOp::Increase) {
                let y = ne.value.eval(&task.fv0, &task.fdef0).unwrap_or(0.0);
                if y > 0.0 {
                    let yi = y.ceil() as i32;
                    if best.map_or(true, |(_, by)| yi > by) {
                        best = Some((oi, yi));
                    }
                }
            }
        }
    }
    best
}

fn compute_demand(task: &PackedTask, kind: &[Kind], seed: &[NumPre], weight: i64) -> Demand {
    use crate::hash::FxHashSet;
    const MAX_ITERS: usize = 20_000;
    const CAP: i32 = 100_000; // guard against cyclic/regenerating recipe blowup
    let mut need: FxHashMap<u32, i32> = FxHashMap::default();
    let mut work: Vec<(u32, i32)> = seed
        .iter()
        .filter_map(|np| as_threshold(np).map(|(t, w)| (t, w.ceil().max(0.0) as i32)))
        .collect();
    let mut iters = 0usize;
    while let Some((t, amt)) = work.pop() {
        iters += 1;
        if iters > MAX_ITERS {
            break;
        }
        if amt <= 0 {
            continue;
        }
        let cur = need.entry(t).or_insert(0);
        let target = (*cur + amt).min(CAP);
        let delta = target - *cur; // only propagate the marginal new demand
        if delta <= 0 {
            continue;
        }
        *cur = target;
        let Some((oi, yield_t)) = best_producer(task, t) else {
            continue; // raw resource — bottoms out (stays in `need`)
        };
        let apps = (delta + yield_t - 1) / yield_t; // ceil
                                                    // Inputs = the producer's own decreases PLUS, for snap-compiled durative
                                                    // recipes, the matching START snap's decreases (the increase is on the END
                                                    // snap; the consume is on the START that adds a RUNNING token END requires).
                                                    // Bridge exactly as extract_landmarks does, filtering adders to START snaps.
        let mut consumers: FxHashSet<usize> = FxHashSet::default();
        consumers.insert(oi);
        for &f in task.pre_pos.slice(oi) {
            for start in task.achievers(f as usize) {
                if matches!(kind[start as usize], Kind::Start { .. }) {
                    consumers.insert(start as usize);
                }
            }
        }
        for op in consumers {
            for ne in task.num_eff.slice(op) {
                if matches!(ne.op, AssignOp::Decrease) {
                    let c = ne.value.eval(&task.fv0, &task.fdef0).unwrap_or(0.0);
                    if c > 0.0 {
                        work.push((ne.target, apps.saturating_mul(c.ceil() as i32)));
                    }
                }
            }
        }
    }
    let mut res: Vec<(u32, i32)> = need.into_iter().collect();
    res.sort_unstable(); // deterministic order, independent of hashmap iteration
    let mut idx = FxHashMap::default();
    let mut total = 0i32;
    for (i, &(f, a)) in res.iter().enumerate() {
        idx.insert(f, i);
        total += a;
    }
    Demand {
        res,
        idx,
        total,
        weight,
    }
}

/// The set of resources in the demand-closure of `goal_num` (the recipe inputs that
/// producing the goal consumes, transitively) — used by the decomposer to order
/// contracts so a goal that is itself an input to another goal is produced LAST.
pub(crate) fn demand_resources(task: &PackedTask, kind: &[Kind], goal_num: &[NumPre]) -> Vec<u32> {
    compute_demand(task, kind, goal_num, 1)
        .res
        .into_iter()
        .map(|(f, _)| f)
        .collect()
}

/// Root availability: initial stock of each demand resource, clamped to its demand.
fn met_root(demand: &Demand, task: &PackedTask) -> Vec<i32> {
    demand
        .res
        .iter()
        .map(|&(f, a)| {
            let cur = if task.fdef0[f as usize] {
                task.fv0[f as usize]
            } else {
                0.0
            };
            (cur.max(0.0) as i32).min(a)
        })
        .collect()
}

/// Child availability: parent's, plus op `oi`'s (unconditional) increases on demand
/// resources, clamped. Production-only (consumption never lowers it) — so a consumed
/// intermediate still counts as delivered, the key to the multi-round gradient.
fn met_child(parent: &[i32], demand: &Demand, task: &PackedTask, oi: usize) -> Vec<i32> {
    if demand.res.is_empty() {
        return Vec::new();
    }
    let mut m = parent.to_vec();
    for ne in task.num_eff.slice(oi) {
        if matches!(ne.op, AssignOp::Increase) {
            if let Some(&i) = demand.idx.get(&ne.target) {
                let v = ne.value.eval(&task.fv0, &task.fdef0).unwrap_or(0.0);
                if v > 0.0 {
                    m[i] = (m[i] + v.ceil() as i32).min(demand.res[i].1);
                }
            }
        }
    }
    m
}

#[inline]
fn demand_deficit(met: &[i32], demand: &Demand) -> i64 {
    (demand.total - met.iter().sum::<i32>()) as i64
}

/// `h`, plus — under `prune` — the Skip-filtered helpful start/classical ops for
/// `s`. `None` iff `s` is a relaxed dead end (so this also gates dead ends).
#[allow(clippy::too_many_arguments)]
fn eval_node(
    task: &PackedTask,
    kind: &[Kind],
    sc: &mut Scratch,
    s: &State,
    goal_pos: &[u32],
    goal_num: &[NumPre],
    prune: bool,
) -> Option<(i32, Vec<u32>)> {
    if prune {
        let (h, helpful) = relaxed_helpful(task, sc, &s.bits, &s.fv, &s.fdef, goal_pos, goal_num)?;
        let mut hf: Vec<u32> = helpful
            .into_iter()
            .filter(|&oi| matches!(kind[oi as usize], Kind::Start { .. } | Kind::Classical))
            .collect();
        // Drift repair (0.11 Phase 2) — MEASURED NEGATIVE, opt-in via
        // FF_LAX_HELPFUL=1. The mechanism was real (the Start-only filter
        // empties a nonempty set when relaxed plans lead through
        // agenda-fired ENDs; storage's stored helpful averaged 0.0) but the
        // repair RESTRICTS block (a) where the empty set previously meant a
        // FULL SCAN — zero new solves anywhere, sokoban-t −3 (the full scan
        // was finding what the lax set misses). Restriction and repair
        // pull opposite ways here; recorded in roadmap-0.11.
        if hf.is_empty() && std::env::var("FF_LAX_HELPFUL").is_ok() {
            hf = crate::heuristic::helpful_needed_adders(task, sc, &s.bits, &s.fv, &s.fdef)
                .into_iter()
                .filter(|&oi| matches!(kind[oi as usize], Kind::Start { .. } | Kind::Classical))
                .collect();
        }
        Some((h, hf))
    } else {
        // relaxed_to with the task goal == the old `relaxed`; with a subgoal it
        // targets the contract (used by solve_from). Byte-identical for the default.
        let h = relaxed_to(task, sc, &s.bits, &s.fv, &s.fdef, goal_pos, goal_num)?;
        Some((h, Vec::new()))
    }
}

/// Dedup and enqueue a candidate node whose heuristic `(h, helpful)` is already
/// computed. Both the serial path ([`push_node`]) and the batched parallel path
/// funnel through this on ONE thread, in input order — that serial funnel is what
/// keeps parallel evaluation byte-identical to the sequential search.
#[allow(clippy::too_many_arguments)]
fn enqueue_evaluated(
    orbit: Option<&crate::orbits::OrbitMap>,
    task: &PackedTask,
    nodes: &mut Vec<TNode>,
    heap: &mut BinaryHeap<Reverse<(i64, usize)>>,
    visited: &mut HashSet<(StateKey, Vec<(i64, usize)>)>,
    landmarks: &[NumPre],
    lms: &[u32],
    demand: &Demand,
    prune: bool,
    gkey: bool,
    relative: bool,
    n: TNode,
    h: i32,
    helpful: Vec<u32>,
) {
    let k = tkey(task, &n, relative, orbit);
    if visited.insert(k) {
        enqueue_committed(
            task, nodes, heap, landmarks, lms, demand, prune, gkey, n, h, helpful,
        );
    }
}

/// [`enqueue_evaluated`] after the visited check — callers on the orbit
/// path dedup BEFORE paying for the heuristic (a canonical key is ~4x
/// cheaper than an eval on machine-shop-sized tasks) and land here.
#[allow(clippy::too_many_arguments)]
fn enqueue_committed(
    task: &PackedTask,
    nodes: &mut Vec<TNode>,
    heap: &mut BinaryHeap<Reverse<(i64, usize)>>,
    landmarks: &[NumPre],
    lms: &[u32],
    demand: &Demand,
    prune: bool,
    gkey: bool,
    mut n: TNode,
    h: i32,
    helpful: Vec<u32>,
) {
    // Gentle h-weight (1g + 3h, vs the classical 1g+5h) keeps required-concurrency
    // branches in contention; the unit g breaks the flat-h plateau on long chains;
    // W_L counts unmet numeric-threshold landmarks, restoring a gradient on
    // converging DAGs (where the FF count goes flat). AGENDA_W is 0: penalizing open
    // intervals suppresses the very parallelism we want — keep it off.
    const W_G: i64 = 1;
    const W_H: i64 = 3;
    const W_L: i64 = 3;
    // Pruned-pass agenda term (0.15 Phase 1 probe, FF_TAGENDA_W_PRUNE=<w>):
    // the start-credit counter-account. A start drops h by ~1 the moment it
    // fires (its snap leaves the relaxed plan) while delivering nothing
    // until its END lands — with w == W_H the credit cancels at start and
    // pays at the end instead (key = g + 3·(h + agenda)), which is exactly
    // the accounting TMS's start-spam floor (best_h pinned at 110 across a
    // 13x budget ladder) says is missing. The historical AGENDA_W=0 stays
    // the default.
    let agenda_w: i64 = std::env::var("FF_TAGENDA_W_PRUNE")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    n.helpful = helpful;
    // Cumulative-availability for the demand term: parent's plus this op's
    // production. Empty (no-op) unless FF_TDEMAND is on.
    let op = n.ev.map(|(o, _)| o).unwrap_or(usize::MAX);
    n.met = if op == usize::MAX {
        nodes[n.father].met.clone()
    } else {
        met_child(&nodes[n.father].met, demand, task, op)
    };
    // Temporal LAMA (0.11 Phase 1): landmarks accepted along the path.
    if !lms.is_empty() {
        n.lm_accepted = nodes[n.father].lm_accepted.clone();
        lm_accept_into(&mut n.lm_accepted, lms, &n.state);
    }
    // Phase 1 (prune): weighted g+h plus the unmet-landmark term AND the
    // total converging-resource demand deficit (the multi-round gradient the
    // relaxation is blind to), to break the flat-h plateau on long chains AND
    // converging DAGs. Phase 2 (full): the ORIGINAL pure-h key — byte-for-byte
    // the old complete search, so nothing it solved before can regress.
    // The TLAMA rung's key is LANDMARK-DOMINANT (the lama.rs shape:
    // unaccepted count outweighs h), not a term mixed into the pruned
    // key — see the measured lesson at the `lms` computation.
    const W_TLM: i64 = 4;
    let key = if !lms.is_empty() {
        W_G * n.g as i64
            + W_TLM * lm_unaccepted(&n.lm_accepted, lms.len()) * (W_H + 1)
            + W_H * h as i64
    } else if prune {
        W_G * n.g as i64
            + W_H * h as i64
            + W_L * landmark_deficit(landmarks, &n.state.fv, &n.state.fdef)
            + demand.weight * demand_deficit(&n.met, demand)
            + agenda_w * n.agenda.len() as i64
    } else {
        // Complete-pass agenda ordering (0.12 Phase 4 experiment,
        // FF_TAGENDA_W=<w>, default off): parc-printer-t's complete pass
        // drowns in start-spam (avg ~2,076 pending intervals per node) —
        // an ordering term de-prioritizes interval hoarding WITHOUT
        // losing completeness (ordering, never pruning). The recorded
        // AGENDA_W=0 verdict was for the PRUNED pass's key.
        //
        // MONITOR-COMPILED tasks (`gkey`, 0.23 Phase 2) add the pruned
        // pass's g-term: the relaxation is monitor-blind, so the doomed
        // class the VIOL/pending prune keeps beheading regrows as an
        // INFINITE flat-h start-copy plateau (tord: every RUNNING-DEPLOY
        // spam node read h=2 while the only compliant branch read h=3 —
        // pure-h FIFO never reached it). Ordering only, never pruning:
        // completeness is untouched, and unconstrained tasks keep the
        // historical pure-h key byte-for-byte.
        let wa = std::env::var("FF_TAGENDA_W")
            .ok()
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(0);
        let wg = if gkey { W_G } else { 0 };
        let wh = if gkey { W_H } else { 1 };
        wg * n.g as i64 + wh * h as i64 + wa * n.agenda.len() as i64
    };
    let idx = nodes.len();
    nodes.push(n);
    // Tie-break probe (0.15 Phase 1, FF_TLIFO=1): at EQUAL key the min-heap
    // pops the smallest index — FIFO, i.e. breadth-first across a plateau.
    // TMS's best_h sits flat at 110 while the frontier balloons; LIFO
    // commits depth-first through the plateau instead. Deterministic
    // either way (pure function of insertion order).
    let tie = if std::env::var("FF_TLIFO").is_ok() {
        usize::MAX - idx
    } else {
        idx
    };
    heap.push(Reverse((key, tie)));
}

/// May a happening move the state `old`→`new` while `pending` intervals
/// run? False iff the transition deletes a positive (or adds a negative)
/// `over all` invariant fact of some pending interval other than `skip`
/// (the agenda index being fired — its own interval closes AT this
/// happening, and end effects may touch their own invariant). Diff-based,
/// so conditional effects are exact. Invariant facts of pending intervals
/// are true by induction (their starts required them, every later
/// happening was vetted here), so `old`-true + `new`-false is precisely
/// "this happening broke it".
/// Per-op static write-set pre-filter for the transition guard (0.15
/// Phase 6): an op whose effects — unconditional, conditional, and the
/// shared monitor block alike — cannot touch any fact some invariant
/// watches (`prop`) or any fluent some numeric conjunct reads (`num`)
/// can never break a running interval, so [`inv_ok`] skips its pending
/// scan entirely. Built once per pass; both vectors are empty when the
/// task has no invariants (callers gate on `inv.is_empty()` first).
/// Keeps the guard pay-per-threat instead of pay-per-happening when
/// most ops are bystanders to every invariant — by design rather than
/// by luck of the domain's shape.
struct InvTouch {
    prop: Vec<bool>,
    num: Vec<bool>,
}

fn build_inv_touch(task: &PackedTask, inv: &InvMap) -> InvTouch {
    if inv.is_empty() {
        return InvTouch {
            prop: Vec::new(),
            num: Vec::new(),
        };
    }
    let mut watched: crate::hash::FxHashSet<u32> = Default::default();
    let mut reads: crate::hash::FxHashSet<u32> = Default::default();
    for (pos, neg, num) in inv.values() {
        watched.extend(pos.iter().copied());
        watched.extend(neg.iter().copied());
        for (_, r) in num {
            reads.extend(r.iter().copied());
        }
    }
    let mut prop = vec![false; task.n_ops];
    let mut num = vec![false; task.n_ops];
    for oi in 0..task.n_ops {
        let mut p = task
            .add
            .slice(oi)
            .iter()
            .chain(task.del.slice(oi))
            .any(|f| watched.contains(f));
        let mut n = task
            .num_eff
            .slice(oi)
            .iter()
            .any(|ne| reads.contains(&ne.target));
        for ce in task.cond_effs(oi) {
            p = p || ce.add.iter().chain(&ce.del).any(|f| watched.contains(f));
            n = n || ce.num.iter().any(|ne| reads.contains(&ne.target));
        }
        prop[oi] = p;
        num[oi] = n;
    }
    InvTouch { prop, num }
}

fn inv_ok(
    inv: &InvMap,
    touch: &InvTouch,
    applied: usize,
    pending: &[(f64, usize)],
    skip: Option<usize>,
    old: &State,
    new: &State,
) -> bool {
    if inv.is_empty() {
        return true;
    }
    let (chk_prop, chk_num) = (touch.prop[applied], touch.num[applied]);
    if !chk_prop && !chk_num {
        return true;
    }
    for (i, &(_, eop)) in pending.iter().enumerate() {
        if Some(i) == skip {
            continue;
        }
        if let Some((pos, neg, num)) = inv.get(&eop) {
            if chk_prop
                && (pos.iter().any(|&f| {
                    crate::bitset::test(&old.bits, f as usize)
                        && !crate::bitset::test(&new.bits, f as usize)
                }) || neg.iter().any(|&f| {
                    !crate::bitset::test(&old.bits, f as usize)
                        && crate::bitset::test(&new.bits, f as usize)
                }))
            {
                return false;
            }
            // Numeric conjuncts (fuel-gap): only an actual true→false FLIP
            // blocks, and only when a read fluent moved — a drain that
            // stays above its floor is untouched.
            if chk_num {
                for (np, reads) in num {
                    let moved = reads.iter().any(|&f| {
                        let f = f as usize;
                        old.fdef[f] != new.fdef[f] || old.fv[f] != new.fv[f]
                    });
                    if moved
                        && eval_numpre(np, &old.fv, &old.fdef) == Some(true)
                        && eval_numpre(np, &new.fv, &new.fdef) != Some(true)
                    {
                        return false;
                    }
                }
            }
        }
    }
    true
}

/// Per-pass probe counters (FF_RES_DEBUG only output; the increments are
/// unconditional u64 adds, cheap enough to keep unguarded). The 0.15
/// Phase 1 measurement eyes: where do the generated candidates actually
/// go — doomed at birth, orbit-deduped before eval, evaluated, relaxed
/// dead ends — and does the pruned pass's best h make progress at all?
#[derive(Default)]
struct TStats {
    doomed: u64,
    deduped: u64,
    evaluated: u64,
    dead_end: u64,
    b_blocked: u64,
    tie_rescue: u64,
    /// Goal pops whose EMITTED schedule failed the monitor audit (0.23
    /// Phase 2) — the search kept going instead of shipping them.
    audit_red: u64,
    /// Successors carrying a hard-monitor VIOL fact, pruned at birth (0.23
    /// Phase 2) — dead by construction, invisible to the delete relaxation.
    viol_dead: u64,
    best_h: i32,
}

/// A node whose agenda head can NEVER legally fire is dead: the head must
/// fire for time to advance, but its unconditional deletes (adds) break
/// the over-all invariant of a pending interval that outlives the head's
/// epoch — and no rescue exists: any earlier event that would clear the
/// invariant fact is vetted by the same guard, and the blocker's own end
/// fires only after the head. Pruning the subtree at birth (before paying
/// for its heuristic) is what makes the invariant semantics affordable on
/// machine-shop: every bake overrunning its kiln window dies here instead
/// of spawning a doomed (a)-subtree. Goal states are never pruned — a
/// doomed node has a blocked non-TIL end pending, which the goal test
/// already rejects.
fn doomed(task: &PackedTask, inv: &InvMap, touch: &InvTouch, n: &TNode) -> bool {
    if inv.is_empty() {
        return false;
    }
    let Some(&(te, hop)) = n.agenda.first() else {
        return false;
    };
    // Write-set pre-filter: a head that can't touch any watched fact can't
    // doom anything (touch.prop covers the unconditional dels/adds used
    // below and more — conservative).
    if !touch.prop[hop] {
        return false;
    }
    let hdel = task.del.slice(hop);
    let hadd = task.add.slice(hop);
    if hdel.is_empty() && hadd.is_empty() {
        return false;
    }
    n.agenda.iter().skip(1).any(|&(tb, bop)| {
        tb > te + 1e-9
            && inv.get(&bop).is_some_and(|(pos, neg, _)| {
                hdel.iter()
                    .any(|f| pos.contains(f) && crate::bitset::test(&n.state.bits, *f as usize))
                    || hadd.iter().any(|f| {
                        neg.contains(f) && !crate::bitset::test(&n.state.bits, *f as usize)
                    })
            })
    })
}

/// A node's heuristic state under TIL seeding (0.14 Phase 3): the node's
/// state plus the ADD effects of its still-pending TIL events — an outage
/// the agenda will repair must not read as a relaxed dead end. `None` when
/// seeding is off or nothing on the agenda is a TIL (the common case:
/// byte-identical evaluation).
fn til_seeded_state(
    task: &PackedTask,
    kind: &[Kind],
    agenda: &[(f64, usize)],
    s: &State,
    seed: bool,
) -> Option<State> {
    if !seed {
        return None;
    }
    let mut out: Option<State> = None;
    for &(_, op) in agenda {
        if matches!(kind[op], Kind::Til) && !task.add.slice(op).is_empty() {
            let st = out.get_or_insert_with(|| s.clone());
            for &f in task.add.slice(op) {
                crate::bitset::set(&mut st.bits, f as usize);
            }
        }
    }
    out
}

/// Evaluate, dedup, and enqueue a candidate node with the weighted heap key.
#[allow(clippy::too_many_arguments)]
fn push_node(
    orbit: Option<&crate::orbits::OrbitMap>,
    task: &PackedTask,
    kind: &[Kind],
    inv: &InvMap,
    touch: &InvTouch,
    mctx: Option<&MonitorCtx>,
    stats: &mut TStats,
    sc: &mut Scratch,
    nodes: &mut Vec<TNode>,
    heap: &mut BinaryHeap<Reverse<(i64, usize)>>,
    visited: &mut HashSet<(StateKey, Vec<(i64, usize)>)>,
    landmarks: &[NumPre],
    lms: &[u32],
    demand: &Demand,
    goal_pos: &[u32],
    goal_num: &[NumPre],
    prune: bool,
    relative: bool,
    seed_til_h: bool,
    n: TNode,
) {
    // Hard-monitor VIOL states die at birth (0.23 Phase 2): permanently
    // violated, hence unsolvable — and the relaxation cannot see it (the
    // acceptance's ¬VIOL is a cond_neg it is optimistic about), so without
    // this the violated class reads h=1 forever and floods the pass.
    if mctx.is_some_and(|m| m.doomed_state(task, &n.state)) {
        stats.viol_dead += 1;
        return;
    }
    if doomed(task, inv, touch, &n) {
        stats.doomed += 1;
        return;
    }
    // Orbit path: dedup on the canonical key BEFORE paying for the
    // heuristic — most successors of a symmetric task are permutations of
    // already-seen states, and a key is ~4x cheaper than an eval. Budget
    // is charged per candidate by the caller either way, so exploration
    // order and t1 ≡ t8 are unchanged; only wall clock improves. (Dead-end
    // evals also become visited here, unlike the no-orbit flow — that path
    // stays byte-identical to the pre-orbit engine.)
    if orbit.is_some() {
        let k = tkey(task, &n, relative, orbit);
        if !visited.insert(k) {
            stats.deduped += 1;
            return;
        }
    }
    let hs = til_seeded_state(task, kind, &n.agenda, &n.state, seed_til_h);
    stats.evaluated += 1;
    let ev = eval_node(
        task,
        kind,
        sc,
        hs.as_ref().unwrap_or(&n.state),
        goal_pos,
        goal_num,
        prune,
    );
    if ev.is_none() {
        stats.dead_end += 1;
    }
    if let Some((h, helpful)) = ev {
        stats.best_h = stats.best_h.min(h);
        let gkey = mctx.is_some();
        if orbit.is_some() {
            enqueue_committed(
                task, nodes, heap, landmarks, lms, demand, prune, gkey, n, h, helpful,
            );
        } else {
            enqueue_evaluated(
                orbit, task, nodes, heap, visited, landmarks, lms, demand, prune, gkey, relative,
                n, h, helpful,
            );
        }
    }
}

/// Historical per-pass stored-node ceiling — now the COUNT arm of the cap; the
/// byte arm below binds first whenever states are big.
const MAX_NODES: usize = 400_000;

/// Deterministic per-pass node cap: the classical `node_cap_for` byte model
/// extended with the temporal extras — one stored `TNode` (State + agenda) in
/// `nodes` plus one visited key (StateKey bits + relevant fluent vals + agenda
/// copy), and fixed container overhead. Sized from STATIC task dims only, so
/// it is identical across thread counts and runs (an eval-count-style budget,
/// never wall clock). The agenda estimate is TIL count + a small open-interval
/// allowance; `FF_TEMPORAL_NODE_CAP` overrides the count directly (`0`
/// disables). Bounded above by the historical 400k count cap AT SCALE ONE:
/// the refill's scale multiplies past it, under the measured memory wall.
fn temporal_node_cap(task: &PackedTask, til_len: usize, bytes: usize) -> usize {
    let scale = NODE_CAP_SCALE.with(|c| c.get());
    if let Ok(v) = std::env::var("FF_TEMPORAL_NODE_CAP") {
        if let Ok(n) = v.trim().parse::<usize>() {
            return if n == 0 {
                usize::MAX
            } else {
                n.saturating_mul(scale)
            };
        }
    }
    scaled_node_cap(bytes / temporal_per_node_bytes(task, til_len), scale)
}

/// The model cap, clamped to the historical count ceiling, THEN scaled. The
/// first build of the refill (0.29 Lane 3) scaled first and clamped after, so
/// on every task whose model already sat on the ceiling -- the whole
/// constraints board -- x2 through x64 were all 400,000 nodes: six identical
/// 3 s passes and "exhausted its budgets with 38 s of wall left" (tpp-
/// metric-time-constraints i11, solo). The env-cap fixture never saw it; the
/// unit pin below does.
fn scaled_node_cap(model_cap: usize, scale: usize) -> usize {
    model_cap.min(MAX_NODES).saturating_mul(scale)
}

thread_local! {
    /// THE REFILL (0.29 Lane 3). The per-pass node cap is a MODEL of what the
    /// memory budget affords, and on the constraints board the model tripped
    /// in seconds and the ladder exited with most of a minute unspent -- 37
    /// cells read "temporal ladder exhausted its budgets with N s of wall
    /// left" on cut28, and the compression rung's second attempt does not
    /// cover them because it declines trajectory constraints. When the ladder
    /// comes back empty with wall to spend, `solve_prefless` doubles this and
    /// runs it again under the MEASURED memory wall, until a plan, the wall,
    /// or the 64x round. `FF_NO_TNODE_REFILL=1` restores the single pass.
    static NODE_CAP_SCALE: std::cell::Cell<usize> = const { std::cell::Cell::new(1) };
    /// Set by a pass that ended on its NODE cap (not its wall, not its
    /// evaluation budget); cleared when a ladder starts. The refill's licence:
    /// an empty ladder that never tripped a cap exhausted its space, and
    /// running it again larger proves nothing -- `tests/ladder_dedup.rs`
    /// counts exactly those passes on an unsolvable ring.
    static NODE_CAP_TRIPPED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The largest scale the last [`refill_ladder`] reached (1 = it never
    /// refilled), so an unsolved verdict can say what the wall was spent
    /// on (Lane 3's kill clause: `ipc5-constraints` 28 → 28 with the wall
    /// spent; the note names the rounds).
    static REFILL_SCALE_REACHED: std::cell::Cell<usize> = const { std::cell::Cell::new(1) };
}

/// The node-cap scale the last temporal refill reached on this thread: 1
/// when nothing was refilled, else the x2..x64 the ladder was last run at.
pub(crate) fn refill_scale_reached() -> usize {
    REFILL_SCALE_REACHED.with(|c| c.get())
}

/// Run the decision-epoch ladder again with the node cap doubled each round
/// while the last round tripped a node cap and the wall has more than a
/// second left, under the memory wall (the
/// refill is optional work in the one sense that matters: a larger arena is
/// the runner's kill a moment away, and a task with no plan yet is exactly
/// the one the 0.28 memory wall does not arm on by itself). The scale is
/// restored on the way out whatever happened.
fn refill_ladder(domain: &Domain, problem: &Problem, threads: usize) -> Option<TimedPlan> {
    if std::env::var("FF_NO_TNODE_REFILL").is_ok() {
        return None;
    }
    let dbg = std::env::var("FF_WALL_DEBUG").is_ok();
    let base = NODE_CAP_SCALE.with(|c| c.get());
    let mut scale = base;
    let mut plan = None;
    REFILL_SCALE_REACHED.with(|c| c.set(1));
    // Under a DECLARED wall only: unwalled, a task that ended on its caps
    // has no clock to spend and an API caller gets the single deterministic
    // pass it always got (tests/ladder_dedup.rs pins that count).
    while plan.is_none()
        && NODE_CAP_TRIPPED.with(|c| c.get())
        && scale < base * 64
        && crate::search::wall_remaining_secs().is_some_and(|s| s > 1.0)
    {
        scale *= 2;
        NODE_CAP_SCALE.with(|c| c.set(scale));
        REFILL_SCALE_REACHED.with(|c| c.set(scale / base));
        if dbg {
            eprintln!(
                "wall: temporal node cap refilled x{scale} ({:?} s of wall left)",
                crate::search::wall_remaining_secs()
            );
        }
        // Arms the memory wall for this round (a zero reserve keeps the deadline).
        let _bounded = crate::search::tighten_deadline(0.0);
        plan = solve_decision_epoch(domain, problem, threads);
    }
    NODE_CAP_SCALE.with(|c| c.set(base));
    plan
}

/// The temporal node arena's per-node byte model — the cap's denominator
/// above, and the retained-bytes estimate the search-side wall checkpoint
/// (0.24 Phase 6) feeds the teardown/report reserve: a multi-GB TNode
/// arena is paid for at drop, and a verdict that misses the runner's wire
/// because teardown ate the last seconds is the zombie shape the 0.22
/// reserve exists to prevent.
fn temporal_per_node_bytes(task: &PackedTask, til_len: usize) -> usize {
    let agenda_est = til_len + 8;
    (2 * task.words * 8
        + task.fv0.len() * 8
        + task.fdef0.len()
        + task.rel_fluents.len() * 8
        + 2 * agenda_est * 16
        + 160)
        .max(1)
}

/// One decision-epoch search pass. `prune` restricts block-(a) expansion to the
/// node's helpful ops (with a per-node full-scan fallback so no node with a legal
/// successor is stranded); `false` is the full, complete search.
#[allow(clippy::too_many_arguments)]
fn temporal_search(
    task: &PackedTask,
    kind: &[Kind],
    dur_exprs: &[NExpr],
    inv: &InvMap,
    landmarks: &[NumPre],
    demand: &Demand,
    start: &State,
    goal_pos: &[u32],
    goal_num: &[NumPre],
    forbidden: &[bool],
    relevant: &[bool],
    til_events: &[(f64, usize)],
    prune: bool,
    tlama: bool,
    threads: usize,
    budget: &mut usize,
    node_bytes: usize,
    seed_til_h: bool,
    orbit: Option<&crate::orbits::OrbitMap>,
    mctx: Option<&MonitorCtx>,
) -> Option<TimedPlan> {
    // The TLAMA rung is a BOUNDED bet, like the classical ladder's 400k-eval
    // LAMA cap: a failed rung must cost seconds, not the wall — unbounded it
    // burned a full node-cap slice and pushed sokoban-t's complete-pass
    // solves past the 30 s budget (10→8/30, 2→1/20).
    const TLAMA_NODE_CAP: usize = 50_000;
    let max_nodes = if tlama {
        temporal_node_cap(task, til_events.len(), node_bytes).min(TLAMA_NODE_CAP)
    } else {
        temporal_node_cap(task, til_events.len(), node_bytes)
    };
    // Measurement only (FF_RES_DEBUG): dims at pass start, container sizes every
    // 25k stored nodes — the memory-attribution eyes for the temporal path.
    let dbg = std::env::var("FF_RES_DEBUG").is_ok();
    let orbit_gen = std::env::var("FF_ORBIT_GEN").is_ok();
    // THE CANDIDATE SOURCE for block (a) (0.28 Lane A). Read ONCE per pass,
    // never in the pop loop -- the file's own idiom for env and deadline.
    //
    // The full scan survives in two passes. Under FF_ORBIT_GEN the
    // generation-skip below claims a symmetry class from the FIRST candidate
    // carrying it, applicable or not, so a narrowed list would hand the class
    // to a different op and change which successors are generated -- that arm
    // is opt-in, default-off, and already a recorded negative (match-cellar
    // lost 9 instances to it). FF_NO_TSUCC=1 is the named restore.
    let scan_all = (orbit.is_some() && orbit_gen) || std::env::var("FF_NO_TSUCC").is_ok();
    let lifo = std::env::var("FF_TLIFO").is_ok();
    let tb_free_g = std::env::var("FF_TB_FREE_G").is_ok();
    // The SEARCH-side wall checkpoint (0.24 Phase 6): the caps above are
    // eval/node-denominated on purpose (deterministic, thread-count
    // independent), and until 0.24 they were the ONLY exits — the 0.23
    // re-referee's receipt is sokoban-t grounding in seconds (post-MCV)
    // and then searching past a 60 s wall with zero clock reads. The 0.22
    // Phase 2 idiom lands here: the armed deadline is cached ONCE per
    // pass (the grounding-enumeration idiom — no OnceLock/env traffic in
    // the loop), read once per pop (each pop pays h evaluations orders of
    // magnitude heavier than a clock read — astar's every-pop precedent),
    // against the teardown/report reserve for the live arena estimate.
    // A trip breaks to the same honest cap exit below; plans already
    // found are returned by the goal check before any pop is spent.
    // Unarmed `FF_TIME_LIMIT` or `FF_NO_RUNG_WALLCAP=1` ⇒ `None` ⇒
    // byte-identical search.
    // The env wall (hatch-gated) joined with the caller's per-call budget
    // (0.28, never hatch-gated) — see `search::effective_deadline`.
    let wall = crate::search::effective_deadline();
    let cancel = crate::search::call_budget().cancel;
    let per_node = temporal_per_node_bytes(task, til_events.len());
    // A pass entered after the wall has already expired exits before its
    // root evaluation — the ladder above runs up to four passes, and an
    // expired ladder must not pay four root h builds to learn the time.
    if wall.is_some_and(|d| crate::search::deadline_expired_reserving(d, 0))
        || crate::search::cancelled(&cancel)
    {
        if std::env::var("FF_WALL_DEBUG").is_ok() {
            eprintln!("wall: temporal search checkpoint expired (pass entry refused)");
        }
        return None;
    }
    let t0 = crate::clock::Clock::now();
    let mem_wall = crate::mem::MemWall::arm();
    // Starts due: the FIRST pop looks, so a search opened inside a scope that
    // has already tripped (`mem::latched`) stops before it has built anything.
    let mut pops_since_mem_check = 256u32;
    if dbg {
        eprintln!(
            "[tsearch] pass start: prune={prune} masked={} words={} fv={} rel_fluents={} tils={} ops={}",
            !relevant.is_empty(),
            task.words,
            task.fv0.len(),
            task.rel_fluents.len(),
            til_events.len(),
            task.n_ops
        );
    }
    let mut next_dump = 25_000usize;
    let mut stats = TStats {
        best_h: i32::MAX,
        ..TStats::default()
    };
    // Per-op write-set pre-filter for the transition guard — one linear
    // scan of the effect tables per pass buys a constant-time bystander
    // exit in every `inv_ok`/`doomed` call below.
    let touch = build_inv_touch(task, inv);
    // Worker count for batched successor evaluation (0 = auto, like the classical
    // search). Parallelism only changes evaluation COST — see the funnel comment in
    // the expansion block; plans are identical for any value.
    let workers = if threads == 0 {
        crate::par::num_threads()
    } else {
        threads
    };
    // Root from the (possibly mid-composition) START state, but always at clock 0
    // with an agenda holding only the timed initial literals (sorted ascending): a
    // contract is solved as a fresh interval and drains its agenda before returning,
    // so it never inherits a parent's running durations.
    let init = start.clone();
    let mut sc = Scratch::new(task);

    // A statically violated S_0 (a hard monitor's VIOL fact true in init —
    // e.g. sometime-before's φ(S_0)) can never reach acceptance: honest
    // unsolvable, before any expansion.
    if mctx.is_some_and(|m| m.doomed_state(task, &init)) {
        return None;
    }
    let root_seed = til_seeded_state(task, kind, til_events, &init, seed_til_h);
    let (_h0, hf0) = eval_node(
        task,
        kind,
        &mut sc,
        root_seed.as_ref().unwrap_or(&init),
        goal_pos,
        goal_num,
        prune,
    )?; // dead-end gate
        // TMS symmetry reduction (0.13 Phase 5): keep the agenda sorted by
        // (time, op id) — CANONICAL, not arrival-ordered. N same-epoch starts of
        // interchangeable intervals (machine-shop's kilns, printer sheets) used
        // to reach the same pending MULTISET through N! arrival orders, and the
        // visited key (which contains the agenda) stored every one of them as a
        // distinct state: copies, not classes. With a canonical order, one node
        // represents the class; simultaneous ends fire in op-id order (one valid
        // serialization — symmetric ends touch different tokens and commute).
        // `FF_NO_TSYMM=1` restores arrival order.
        //
        // MONITOR-COMPILED tasks force arrival order (0.23 Phase 2): the
        // canonical (time, op-id) agenda makes the search fire equal-epoch
        // ends in op-id order, while ε-emission's rigidity pins ends to
        // their STARTS' chain order — so the search can certify monitors on
        // an end order the emission cannot reproduce (tord: the search saw
        // TEST-END before DEPLOY-END, the emitted schedule ran them
        // inverted, the audit went red — and under canonical agendas the
        // green ordering is a dedup DUPLICATE of the red one, so the audit
        // had nowhere to retry: honest None, lost coverage). Arrival order
        // makes the fired order the started order — search observations and
        // emitted observations agree — and distinct orders get distinct
        // visited keys, so the audit's continue has real alternatives. The
        // symmetry-class cost returns only on constrained tasks, where
        // correctness buys it.
    let symm = std::env::var("FF_NO_TSYMM").is_err() && mctx.is_none();
    let mut root_agenda: Vec<(f64, usize)> = til_events.to_vec();
    root_agenda.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    // Shift-invariant dedup (see tkey): sound only when no TIL pins the clock.
    let relative = til_events.is_empty() && std::env::var("FF_TEMPORAL_ABS_KEY").is_err();
    // Temporal LAMA (0.11 Phase 1): fact landmarks over the snap task drive
    // a DEDICATED rung's key (landmark-dominant, LAMA-style) — measured
    // lesson: mixed into the pruned pass's key the gradient FIGHTS h where
    // they disagree (crew-planning 50/50 → 36/50, sokoban-t/floor-tile-t
    // −6), exactly why classical LAMA is a separate rung and not a term.
    // Only the `tlama` pass computes or sees them; every other pass keys as
    // 0.10 did, bit-for-bit.
    let lms: Vec<u32> = if tlama {
        crate::landmarks::landmarks_for(task, start, goal_pos)
    } else {
        Vec::new()
    };
    let lm_words = lms.len().div_ceil(64);
    if dbg && tlama {
        eprintln!("[tsearch] tlama: {} fact landmarks", lms.len());
    }
    let mut root_lm = vec![0u64; lm_words];
    if !lms.is_empty() {
        lm_accept_into(&mut root_lm, &lms, start);
    }
    let mut nodes = vec![TNode {
        state: init,
        time: 0.0,
        agenda: root_agenda,
        father: usize::MAX,
        ev: None,
        g: 0,
        helpful: hf0,
        met: met_root(demand, task),
        lm_accepted: root_lm,
    }];
    let mut heap: BinaryHeap<Reverse<(i64, usize)>> = BinaryHeap::new();
    heap.push(Reverse((0, if lifo { usize::MAX } else { 0 })));
    let mut visited: HashSet<(StateKey, Vec<(i64, usize)>)> = HashSet::new();
    visited.insert(tkey(task, &nodes[0], relative, orbit));
    // Successor-generator scratch, reused across expansions: one allocation
    // per pass (`applicable_ops` clears it).
    let mut succ_buf: Vec<u32> = Vec::new();

    while let Some(Reverse((_k, tie))) = heap.pop() {
        // Decode the FF_TLIFO tie encoding (see enqueue_committed).
        let ni = if lifo { usize::MAX - tie } else { tie };
        // The goal is reached once no *action* end is still pending. Unfired future
        // TILs may remain on the agenda — they're exogenous and don't gate completion.
        let ends_pending = nodes[ni]
            .agenda
            .iter()
            .any(|&(_, op)| !matches!(kind[op], Kind::Til));
        // The goal-isomorphism arm (0.23 Phase 4 probe 1): with an iso
        // map armed, a state serving SOME σ-image of the goal completes
        // too — the witness σ then remaps the reconstructed plan so the
        // emitted plan serves the ORIGINAL goal (round-trip fixture).
        // Concrete first: a concretely-met goal emits exactly as 0.22.
        // Monitor-compiled tasks are orbit-free at every consumer (the
        // Phase 2 rule), so the witness arm and the monitor audit below
        // never co-fire — asserted, not assumed.
        let concrete = task.goal_met_with(&nodes[ni].state, goal_pos, goal_num);
        let witness = if concrete || ends_pending {
            None
        } else {
            orbit.and_then(|om| om.iso_goal_witness(task, &nodes[ni].state, goal_pos, goal_num))
        };
        if (concrete || witness.is_some()) && !ends_pending {
            if std::env::var("FF_ORBIT_DEBUG").is_ok() {
                eprintln!(
                    "orbit: goal at evaluated {} visited {} witness {}",
                    stats.evaluated,
                    visited.len(),
                    if concrete { "identity" } else { "remap" }
                );
            }
            debug_assert!(
                witness.is_none() || mctx.is_none(),
                "monitor-compiled tasks are orbit-free by the Phase 2 rule"
            );
            let remap = witness
                .as_ref()
                .and_then(|w| orbit.map(|om| (om, w.as_slice())));
            let raw = reconstruct(
                task,
                &nodes,
                ni,
                kind,
                dur_exprs,
                mctx.map(|m| m.end_op),
                remap,
            );
            match mctx {
                None => {
                    return Some(epsilon_separate(
                        task,
                        inv,
                        raw,
                        !til_events.is_empty(),
                        None,
                    ))
                }
                // The monitor audit (0.23 Phase 2): the ε-repair may permute
                // same-slot happenings AFTER the search certified the
                // monitors on ITS order, and a monitor's violation flip is
                // condition-read interference no footprint guard in the
                // repair models. Replay the EMITTED schedule over the
                // monitor-compiled task (TRAJ-END re-applied last, observing
                // the true final state). Red ⇒ RE-emit once with the
                // monitor-read edges armed and re-audit — the alternative
                // interleavings all converge to this node's visited state,
                // so "keep searching" alone cannot recover (epsmon). Still
                // red ⇒ keep searching; shipping a VAL-red constrained plan
                // is the one forbidden move.
                Some(m) => {
                    // With a clock armed, floor emission to search times
                    // (the TIL rule's argument, 0.24 Phase 4): the search
                    // placed every happening at a deadline-feasible
                    // instant, and a from-zero re-timing could stretch a
                    // trigger→response gap past its window for makespan the
                    // audit would only have to refuse.
                    let floor = !til_events.is_empty() || m.clock.is_some();
                    let plan = epsilon_separate(task, inv, raw.clone(), floor, None);
                    if monitor_audit(
                        task, kind, til_events, m.end_op, m.clock, goal_pos, goal_num, &plan,
                    ) {
                        return Some(plan);
                    }
                    // Canonical emission red: count it, then try the repair.
                    stats.audit_red += 1;
                    let plan = epsilon_separate(task, inv, raw, floor, Some(&m.watch));
                    if monitor_audit(
                        task, kind, til_events, m.end_op, m.clock, goal_pos, goal_num, &plan,
                    ) {
                        if dbg {
                            eprintln!(
                                "[tsearch] monitor audit RED on the canonical emission — \
                                 monitor-edged re-emission audited green"
                            );
                        }
                        return Some(plan);
                    }
                    if dbg {
                        eprintln!(
                            "[tsearch] monitor audit RED at goal pop (both emissions) — continuing"
                        );
                    }
                }
            }
        }
        if dbg && nodes.len() >= next_dump {
            next_dump += 25_000;
            let ag: usize = nodes.iter().map(|n| n.agenda.len()).sum();
            let hf: usize = nodes.iter().map(|n| n.helpful.len()).sum();
            eprintln!(
                "[tsearch] nodes {} heap {} visited {} avg_agenda {:.1} avg_helpful {:.1} {}ms",
                nodes.len(),
                heap.len(),
                visited.len(),
                ag as f64 / nodes.len() as f64,
                hf as f64 / nodes.len() as f64,
                t0.elapsed_ms()
            );
            // What is the frontier hoarding? The POPPED node's pending ends,
            // op-grouped (measurement eyes for the start-spam diagnosis).
            let mut by_op: HashMap<usize, usize> = HashMap::new();
            for &(_, o) in &nodes[ni].agenda {
                *by_op.entry(o).or_default() += 1;
            }
            let mut counts: Vec<(usize, usize)> = by_op.into_iter().collect();
            counts.sort_by_key(|&(o, c)| (std::cmp::Reverse(c), o));
            let head: Vec<String> = counts
                .iter()
                .take(4)
                .map(|&(o, c)| format!("{}x {}", c, task.op_display[o]))
                .collect();
            eprintln!(
                "[tsearch]   popped: time {:.1} g {} agenda {} [{}]",
                nodes[ni].time,
                nodes[ni].g,
                nodes[ni].agenda.len(),
                head.join(", ")
            );
        }
        // The wall checkpoint (0.24 Phase 6, see the pass-start docs): one
        // clock read per pop against the cached deadline, reserving the
        // arena's teardown. Same honest break as the caps — the pass ends,
        // the ladder's next pass refuses at entry, the caller reports.
        let wall_hit = wall.is_some_and(|d| {
            crate::search::deadline_expired_reserving(d, nodes.len().saturating_mul(per_node))
        }) || crate::search::cancelled(&cancel);
        // The MEASURED memory wall (0.28 Lane M): a kernel read every 256
        // pops. This arena is the one the `mem-cap` rows die in -- the
        // modelled cap above does not hold it -- and since the compression
        // rung this search is often OPTIONAL work over a banked plan, which a
        // watchdog kill takes with it.
        let mem_hit = pops_since_mem_check >= 256 && {
            pops_since_mem_check = 0;
            mem_wall.hit()
        };
        pops_since_mem_check += 1;
        if mem_hit && std::env::var("FF_WALL_DEBUG").is_ok() {
            eprintln!(
                "wall: temporal search MEMORY checkpoint (nodes {}, evaluated {}) at {}ms",
                nodes.len(),
                stats.evaluated,
                t0.elapsed_ms()
            );
        }
        let wall_hit = wall_hit || mem_hit;
        if wall_hit && !mem_hit && std::env::var("FF_WALL_DEBUG").is_ok() {
            eprintln!(
                "wall: temporal search checkpoint expired (nodes {}, evaluated {}) at {}ms",
                nodes.len(),
                stats.evaluated,
                t0.elapsed_ms()
            );
        }
        if nodes.len() > max_nodes || *budget == 0 || wall_hit {
            if nodes.len() > max_nodes {
                NODE_CAP_TRIPPED.with(|c| c.set(true));
            }
            if dbg {
                eprintln!(
                    "[tsearch] cap hit (nodes {} / max {max_nodes}, budget left {budget}) at {}ms",
                    nodes.len(),
                    t0.elapsed_ms()
                );
                eprintln!(
                    "[tsearch] stats: doomed {} deduped {} evaluated {} dead_end {} b_blocked {} tie_rescue {} audit_red {} viol_dead {} best_h {}",
                    stats.doomed, stats.deduped, stats.evaluated, stats.dead_end,
                    stats.b_blocked, stats.tie_rescue, stats.audit_red, stats.viol_dead,
                    stats.best_h
                );
            }
            break;
        }
        let time = nodes[ni].time;
        let pg = nodes[ni].g;

        // (a) start a durative action / apply a classical action — the node's
        // helpful set under pruning, else the ops APPLICABLE here (the 0.27
        // successor generator; `scan_all` passes keep the full scan), minus any
        // forbidden ops (sibling protection; forbidding a START suffices).
        // forbidden (sibling protection) + goal-relevance pruning, both phases.
        // Empty relevance mask = keep all (default path). Sound: a non-relevant op
        // can't be on any path to this goal, so phase 2 stays complete on the
        // relevant subspace.
        let allow = |oi: usize| {
            !forbidden.get(oi).copied().unwrap_or(false)
                && (relevant.is_empty() || relevant.get(oi).copied().unwrap_or(true))
        };
        let candidates: Vec<usize> = if prune && !nodes[ni].helpful.is_empty() {
            nodes[ni]
                .helpful
                .iter()
                .map(|&o| o as usize)
                .filter(|&oi| allow(oi))
                .collect()
        } else if scan_all {
            (0..task.n_ops).filter(|&oi| allow(oi)).collect()
        } else {
            // THE SUCCESSOR GENERATOR (0.27 `PackedTask::applicable_ops`): the
            // applicable ops ascending, through the anchor index instead of a
            // scan over every grounded op. This rung was the one 0.27 did not
            // wire, and the boards said so -- the same commit moved
            // ipc2014-sat +12 and ipc2014-agile +14 through the wired rungs
            // and ipc2014-tempo by exactly 0.
            //
            // Byte-identical here: both live arms below re-test
            // `op_applicable` (Start, Classical) and emit nothing without it,
            // `End | Til | Skip` is the empty arm, and pending ends and TILs
            // fire from the AGENDA in block (b), never from this list.
            // `allow` is orthogonal to applicability, so it still runs, and
            // the order is unchanged -- `applicable_ops` returns ascending op
            // ids, which is what the scan produced.
            task.applicable_ops(&nodes[ni].state, &mut succ_buf);
            succ_buf
                .iter()
                .map(|&o| o as usize)
                .filter(|&oi| allow(oi))
                .collect()
        };
        // Successor prototypes first (cheap state application), heuristics second —
        // batched across worker threads when the frontier is big enough, then
        // funneled through `enqueue_evaluated` serially IN INPUT ORDER. The funnel
        // order matches the old per-candidate loop exactly, so heap and visited-set
        // evolve identically and the plan is byte-identical for any thread count.
        let mut protos: Vec<TNode> = Vec::new();
        // Generation-side symmetry skipping (0.15 Phase 1): the 0.14 probe
        // showed 81% of TMS candidates were orbit-permutation duplicates,
        // generated and then killed one-by-one on the canonical key. Two
        // same-template ops on members of one STABILIZER class (their
        // transposition provably fixes this node's whole state — cross-
        // member facts and pending agenda included) produce π-equivalent
        // successors, so only the first is generated; the duplicate never
        // exists. Pure function of the node → deterministic, t1 ≡ t8.
        // OPT-IN (`FF_ORBIT_GEN=1`): the 0.15 Phase 6 sweep found the
        // per-expansion stabilizer scan costs more than dedup saves on
        // orbit-rich domains that aren't start-credit-walled (match-cellar
        // lost 9 instances to it; TMS's 2.4× eval throughput bought zero
        // extra solves because its wall is h-shaped, not throughput-shaped).
        // The canonical-key pre-dedup below stays default-on — it's pay-per-
        // duplicate, not pay-per-expansion.
        let gen_classes = orbit
            .filter(|_| orbit_gen)
            .map(|om| om.stabilizer_classes(&nodes[ni].state, &nodes[ni].agenda));
        let mut seen_class: HashSet<(u32, Vec<u16>)> = HashSet::new();
        for oi in candidates {
            if let (Some(om), Some(cls)) = (orbit, gen_classes.as_ref()) {
                if let Some(k) = om.gen_key(oi, cls) {
                    if !seen_class.insert(k) {
                        continue;
                    }
                }
            }
            match kind[oi] {
                Kind::Start { dur, end_op, dexp } => {
                    if task.op_applicable(oi, &nodes[ni].state) {
                        // State-dependent duration: resolve against THIS node's
                        // state; skip the start if unresolved or negative
                        // (zero is legal — the pathways rule, see
                        // `eval_duration`).
                        let dur = if dexp == u32::MAX {
                            dur
                        } else {
                            match dur_exprs[dexp as usize]
                                .eval(&nodes[ni].state.fv, &nodes[ni].state.fdef)
                            {
                                Some(v) if v.is_finite() && v >= 0.0 => v,
                                _ => continue,
                            }
                        };
                        let ns = task.apply(oi, &nodes[ni].state);
                        let te = time + dur;
                        // Identical-interval reduction (0.13 Phase 5, second
                        // arm): a start that changes NOTHING in the state
                        // while the same end op is already pending at or
                        // before `te` adds a redundant COPY of a running
                        // interval — machine-shop re-fires a lit kiln and
                        // re-bakes a baking piece forever this way, each
                        // copy minting a "new" visited key. Dropping the
                        // copy is sound for a plain-STRIPS end (numeric /
                        // conditional end effects are not idempotent): the
                        // start contributed nothing, and the copy's end can
                        // only repeat adds/deletes the earlier pending end
                        // already performs by then — in any VALID plan the
                        // extra end is a no-op, so the plan minus the copy
                        // stays valid.
                        if symm
                            && nodes[ni]
                                .agenda
                                .iter()
                                .any(|&(t, o)| o == end_op && t <= te)
                            && task.num_eff.slice(end_op).is_empty()
                            && task.cond_effs(end_op).next().is_none()
                            && ns.bits == nodes[ni].state.bits
                            && ns.fv == nodes[ni].state.fv
                            && ns.fdef == nodes[ni].state.fdef
                        {
                            continue;
                        }
                        // Over-all invariant enforcement (kiln-gap fixture):
                        // the start's at-start effects must not break a
                        // RUNNING interval's invariant, and the new
                        // interval's own invariant must hold in the state
                        // its start produces (start_pre checked the state
                        // BEFORE effects).
                        if !inv_ok(
                            inv,
                            &touch,
                            oi,
                            &nodes[ni].agenda,
                            None,
                            &nodes[ni].state,
                            &ns,
                        ) {
                            continue;
                        }
                        if let Some((ipos, ineg, inum)) = inv.get(&end_op) {
                            if ipos
                                .iter()
                                .any(|&f| !crate::bitset::test(&ns.bits, f as usize))
                                || ineg
                                    .iter()
                                    .any(|&f| crate::bitset::test(&ns.bits, f as usize))
                                || inum
                                    .iter()
                                    .any(|(np, _)| eval_numpre(np, &ns.fv, &ns.fdef) != Some(true))
                            {
                                continue;
                            }
                        }
                        let mut ag = nodes[ni].agenda.clone();
                        // Canonical (time, op) position under symmetry
                        // reduction; arrival order (after all equal times)
                        // under FF_NO_TSYMM.
                        let pos = if symm {
                            ag.partition_point(|x| x.0 < te || (x.0 == te && x.1 <= end_op))
                        } else {
                            ag.partition_point(|x| x.0 <= te)
                        };
                        ag.insert(pos, (te, end_op));
                        protos.push(TNode {
                            state: ns,
                            time,
                            agenda: ag,
                            father: ni,
                            ev: Some((oi, time)),
                            g: pg + 1,
                            helpful: Vec::new(),
                            met: Vec::new(),
                            lm_accepted: Vec::new(),
                        });
                    }
                }
                Kind::Classical => {
                    if task.op_applicable(oi, &nodes[ni].state) {
                        let ns = task.apply(oi, &nodes[ni].state);
                        // Instantaneous effects are happenings too — same
                        // running-invariant vet as starts.
                        if !inv_ok(
                            inv,
                            &touch,
                            oi,
                            &nodes[ni].agenda,
                            None,
                            &nodes[ni].state,
                            &ns,
                        ) {
                            continue;
                        }
                        let ag = nodes[ni].agenda.clone();
                        protos.push(TNode {
                            state: ns,
                            time,
                            agenda: ag,
                            father: ni,
                            ev: Some((oi, time)),
                            g: pg + 1,
                            helpful: Vec::new(),
                            met: Vec::new(),
                            lm_accepted: Vec::new(),
                        });
                    }
                }
                Kind::End | Kind::Til | Kind::Skip => {}
            }
        }
        // Small frontiers evaluate serially on the persistent Scratch (no per-round
        // allocation); big ones fan out with one fresh Scratch per worker. The
        // threshold is deliberately higher than the classical `par::MIN_PAR` (32):
        // this fans out PER EXPANSION POP, so the scoped-spawn cost recurs every
        // round — at 32-item frontiers it measurably loses (trade-bazaar +39% at
        // t8); it has to amortize against a full unpruned op scan to win.
        // Think-budget accounting (0.12 Phase 1): every proto costs one h
        // evaluation; charge the batch SERIALLY (deterministic at any thread
        // count) before evaluating. Block (b)'s time-advance eval charges 1.
        *budget = budget.saturating_sub(protos.len());
        const PAR_FRONTIER: usize = 128;
        if workers <= 1 || protos.len() < PAR_FRONTIER {
            for n in protos {
                push_node(
                    orbit,
                    task,
                    kind,
                    inv,
                    &touch,
                    mctx,
                    &mut stats,
                    &mut sc,
                    &mut nodes,
                    &mut heap,
                    &mut visited,
                    landmarks,
                    &lms,
                    demand,
                    goal_pos,
                    goal_num,
                    prune,
                    relative,
                    seed_til_h,
                    n,
                );
            }
        } else {
            // Same order as the serial path: VIOL-dead and doomed nodes die
            // first (no eval, no visited entry), then the orbit pre-dedup.
            let mut protos = protos;
            if let Some(m) = mctx {
                let before = protos.len();
                protos.retain(|n| !m.doomed_state(task, &n.state));
                stats.viol_dead += (before - protos.len()) as u64;
            }
            let before = protos.len();
            protos.retain(|n| !doomed(task, inv, &touch, n));
            stats.doomed += (before - protos.len()) as u64;
            // Orbit pre-dedup, serially IN INPUT ORDER before the fan-out —
            // the same keys the funnel would compute, so any thread count
            // sees the identical visited evolution (t1 ≡ t8), and duplicate
            // permutation-states never reach the parallel evaluators.
            let protos: Vec<TNode> = if orbit.is_some() {
                let before = protos.len();
                let kept: Vec<TNode> = protos
                    .into_iter()
                    .filter(|n| visited.insert(tkey(task, n, relative, orbit)))
                    .collect();
                stats.deduped += (before - kept.len()) as u64;
                kept
            } else {
                protos
            };
            let evals: Vec<Option<(i32, Vec<u32>)>> = crate::par::par_map_with(
                &protos,
                workers,
                || Scratch::new(task),
                |wsc, n| {
                    let hs = til_seeded_state(task, kind, &n.agenda, &n.state, seed_til_h);
                    eval_node(
                        task,
                        kind,
                        wsc,
                        hs.as_ref().unwrap_or(&n.state),
                        goal_pos,
                        goal_num,
                        prune,
                    )
                },
            );
            for (n, ev) in protos.into_iter().zip(evals) {
                stats.evaluated += 1;
                if ev.is_none() {
                    stats.dead_end += 1;
                }
                if let Some((h, helpful)) = ev {
                    stats.best_h = stats.best_h.min(h);
                    let gkey = mctx.is_some();
                    if orbit.is_some() {
                        enqueue_committed(
                            task, &mut nodes, &mut heap, landmarks, &lms, demand, prune, gkey, n,
                            h, helpful,
                        );
                    } else {
                        enqueue_evaluated(
                            orbit,
                            task,
                            &mut nodes,
                            &mut heap,
                            &mut visited,
                            landmarks,
                            &lms,
                            demand,
                            prune,
                            gkey,
                            relative,
                            n,
                            h,
                            helpful,
                        );
                    }
                }
            }
        }

        // (b) advance time: fire the earliest pending agenda event — an action END or
        // a timed initial literal. Both apply their grounded op's effect at its time.
        // TILs fire UNCONDITIONALLY: exogenous events don't ask permission (their
        // compiled ops historically carried `True` preconditions, so this is
        // behavior-preserving there — and it lets the session's scheduled-event
        // setters live behind a never-true fence that hides them from the
        // relaxation and block (a) without blocking their firing).
        *budget = budget.saturating_sub(1);
        if let Some(&(te, head_op)) = nodes[ni].agenda.first() {
            // Head inapplicable ⇒ no time-advance successor, exactly as
            // before. Head applicable but its firing would break a
            // still-running interval's over-all invariant ⇒ try the other
            // SAME-EPOCH events in agenda order (kiln-gap tie: the outage
            // TIL and the bake's end share t=8 — closing the bake first is
            // the legal order; dead-ending would lose it). Events later in
            // time are never candidates: they can't fire early.
            let head_applicable =
                matches!(kind[head_op], Kind::Til) || task.op_applicable(head_op, &nodes[ni].state);
            if head_applicable {
                for j in 0..nodes[ni].agenda.len() {
                    let (tj, eop) = nodes[ni].agenda[j];
                    if tj > te {
                        break;
                    }
                    if j > 0
                        && !(matches!(kind[eop], Kind::Til)
                            || task.op_applicable(eop, &nodes[ni].state))
                    {
                        continue;
                    }
                    let mut ns = task.apply(eop, &nodes[ni].state);
                    // The clock stamp (0.24 Phase 4): time advanced to tj,
                    // so the successor state BEGINS at tj — a timed
                    // monitor's numeric conditions read this via the SOURCE
                    // state at the next happening. Block (a) successors
                    // stay at the parent's epoch and inherit its stamp with
                    // the state; the root carries init's 0.
                    if let Some(clk) = mctx.and_then(|m| m.clock) {
                        ns.fv[clk] = tj;
                        ns.fdef[clk] = true;
                    }
                    if !inv_ok(
                        inv,
                        &touch,
                        eop,
                        &nodes[ni].agenda,
                        Some(j),
                        &nodes[ni].state,
                        &ns,
                    ) {
                        if j == 0 {
                            stats.b_blocked += 1;
                        }
                        continue;
                    }
                    if j > 0 {
                        stats.tie_rescue += 1;
                    }
                    let mut ag = nodes[ni].agenda.clone();
                    ag.remove(j);
                    push_node(
                        orbit,
                        task,
                        kind,
                        inv,
                        &touch,
                        mctx,
                        &mut stats,
                        &mut sc,
                        &mut nodes,
                        &mut heap,
                        &mut visited,
                        landmarks,
                        &lms,
                        demand,
                        goal_pos,
                        goal_num,
                        prune,
                        relative,
                        seed_til_h,
                        TNode {
                            state: ns,
                            time: tj,
                            agenda: ag,
                            father: ni,
                            ev: Some((eop, tj)),
                            // FF_TB_FREE_G probe (0.15 Phase 1): firing a due
                            // end is the WORLD moving, not a decision — not
                            // charging g lets time-advance compete with the
                            // start-spam layer on the 1g+3h key (TMS: starts
                            // each drop h by ~1, so breadth over start
                            // subsets starves block (b) and no structure
                            // ever completes).
                            g: if tb_free_g { pg } else { pg + 1 },
                            helpful: Vec::new(),
                            met: Vec::new(),
                            lm_accepted: Vec::new(),
                        },
                    );
                    break;
                }
            }
        }
    }
    // The probe eyes for the 0.23 Phase 4 pre-registered reads
    // (eval-denominated, FF_TEVAL_BUDGET-capped): distinct visited
    // CLASSES and the best_h floor at pass end, orbit on or off, so the
    // collapse factor and the re-level read off two lines.
    if std::env::var("FF_ORBIT_DEBUG").is_ok() {
        eprintln!(
            "orbit: pass end evaluated {} visited {} best_h {}",
            stats.evaluated,
            visited.len(),
            stats.best_h
        );
    }
    None
}

/// Walk the father chain into a timed plan: each START becomes a durative step
/// with its duration (the END is implied); END events are dropped; classical
/// actions appear instantaneously. `strip` is the synthetic `TRAJ-END` op on a
/// monitor-compiled task (0.23 Phase 2): pure bookkeeping (it latches monitor
/// acceptance and touches no real fact), dropped HERE so ε-separation,
/// duration reconciliation, every internal replay, and every reporting
/// surface only ever see real steps — the monitor audit re-applies it.
///
/// `remap` (0.23 Phase 4 probe 1): the goal-isomorphism witness — each
/// step RENDERS as its σ-image op so the emitted plan serves the
/// ORIGINAL goal. Times and durations stay on the concrete trajectory:
/// σ is a task automorphism, so the σ-image op's duration at the
/// mirrored state equals the concrete op's here (state-dependent
/// durations must evaluate against the SOURCE state exactly as the
/// expansion did — remapping the eval would read the wrong member's
/// fluents). Never co-fires with `strip` (monitor-compiled tasks are
/// orbit-free).
fn reconstruct(
    task: &PackedTask,
    nodes: &[TNode],
    goal: usize,
    kind: &[Kind],
    dur_exprs: &[NExpr],
    strip: Option<usize>,
    remap: Option<(&crate::orbits::OrbitMap, &[Vec<u16>])>,
) -> TimedPlan {
    // (op, time, source-node) — the source state resolves state-dependent
    // durations exactly as the expansion did.
    let mut events: Vec<(usize, f64, usize)> = Vec::new();
    let mut cur = goal;
    while let Some((op, t)) = nodes[cur].ev {
        events.push((op, t, nodes[cur].father));
        cur = nodes[cur].father;
    }
    events.reverse();

    let mut steps = Vec::new();
    let mut makespan = 0.0f64;
    for (op, t, src) in events {
        if Some(op) == strip {
            // TRAJ-END fires at the final decision epoch, which the real
            // happenings there already stamp into the makespan.
            makespan = makespan.max(t);
            continue;
        }
        let disp = &task.op_display[match remap {
            Some((om, sigma)) => om.iso_remap_op(sigma, op),
            None => op,
        }];
        let head = disp.split_whitespace().next().unwrap_or("");
        let args = disp
            .split_whitespace()
            .skip(1)
            .collect::<Vec<_>>()
            .join(" ");
        // Use the durations resolved in `solve` so constant and parameter-dependent
        // durative actions render identically. END events are implied by their start.
        let (name, duration) = match kind[op] {
            Kind::End => {
                makespan = makespan.max(t);
                continue;
            }
            // exogenous TIL firings are not plan steps and don't define the makespan.
            Kind::Til => continue,
            Kind::Start { dur, dexp, .. } => {
                let dur = if dexp == u32::MAX {
                    dur
                } else {
                    dur_exprs[dexp as usize]
                        .eval(&nodes[src].state.fv, &nodes[src].state.fdef)
                        .unwrap_or(dur)
                };
                makespan = makespan.max(t + dur);
                (head.trim_end_matches("-START"), Some(dur))
            }
            _ => {
                makespan = makespan.max(t);
                (head, None)
            }
        };
        let action = if args.is_empty() {
            name.to_string()
        } else {
            format!("{} {}", name, args)
        };
        steps.push(TimedStep {
            time: t,
            action,
            duration,
        });
    }
    TimedPlan { steps, makespan }
}

/// The emitted-order monitor audit (0.23 Phase 2). The search certifies the
/// compiled monitors on ITS happening order (the father chain); ε-separation
/// then re-times — and its same-slot topological repair may re-ORDER —
/// happenings on footprint guards that model precondition and invariant
/// interference, not conditional-effect condition reads. A monitor's
/// violation flip is exactly such a read: a permuted slot exposes an
/// intermediate state the search never observed, and VAL replays the emitted
/// order. So replay the EMITTED schedule over the monitor-compiled task
/// (validate's happening semantics: ε-grid slots, ends before starts, TILs
/// up to the horizon, TILs exempt from the applicability check exactly as
/// the search fires them), re-apply the stripped `TRAJ-END` last so its
/// acceptance latches read the true final state, and check the compiled
/// goal. With a `clock` armed (0.24 Phase 4 — timed operators), the replay
/// re-stamps `TRAJ-CLOCK` from the EMITTED happening times — the times VAL
/// reads — so an ε-shift that pushes a deadline-boundary observation past
/// its window goes honestly red here instead of shipping. `false` ⇒ the
/// caller keeps searching; a constrained plan that would fail its own
/// constraints is never returned.
#[allow(clippy::too_many_arguments)]
fn monitor_audit(
    task: &PackedTask,
    kind: &[Kind],
    til_events: &[(f64, usize)],
    end_op: usize,
    clock: Option<usize>,
    goal_pos: &[u32],
    goal_num: &[NumPre],
    plan: &TimedPlan,
) -> bool {
    let find = |disp: &str| task.op_display.iter().position(|d| d == disp);
    struct H {
        time: f64,
        op: usize,
        is_start: bool,
        zero_end: bool,
    }
    let mut hs: Vec<H> = Vec::new();
    for step in &plan.steps {
        let mut it = step.action.splitn(2, ' ');
        let head = it.next().unwrap_or("");
        let rest = it.next();
        let with = |suffix: &str| match rest {
            Some(r) => format!("{head}{suffix} {r}"),
            None => format!("{head}{suffix}"),
        };
        match step.duration {
            Some(dur) => {
                let (Some(so), Some(eo)) = (find(&with("-START")), find(&with("-END"))) else {
                    return false; // unmappable step: nothing to certify
                };
                hs.push(H {
                    time: step.time,
                    op: so,
                    is_start: true,
                    zero_end: false,
                });
                hs.push(H {
                    time: step.time + dur,
                    op: eo,
                    is_start: false,
                    zero_end: dur.abs() < EPS / 2.0,
                });
            }
            None => {
                let Some(op) = find(&step.action) else {
                    return false;
                };
                hs.push(H {
                    time: step.time,
                    op,
                    is_start: true,
                    zero_end: false,
                });
            }
        }
    }
    let horizon = hs.iter().map(|h| h.time).fold(0.0f64, f64::max);
    for &(t, op) in til_events {
        if t <= horizon + EPS {
            hs.push(H {
                time: t,
                op,
                is_start: false,
                zero_end: false,
            });
        }
    }
    hs.sort_by_key(|h| {
        (
            (h.time / EPS).round() as i64,
            epoch_rank(h.is_start, h.zero_end),
        )
    });
    let dbg = std::env::var("FF_RES_DEBUG").is_ok();
    let mut s = task.initial();
    for h in &hs {
        if !matches!(kind[h.op], Kind::Til) && !task.op_applicable(h.op, &s) {
            if dbg {
                eprintln!(
                    "[audit] inapplicable `{}` at t={:.3}",
                    task.op_display[h.op], h.time
                );
            }
            return false;
        }
        s = task.apply(h.op, &s);
        // Emitted-time clock stamp (0.24 Phase 4): the post-happening state
        // BEGINS at this happening's emitted time, exactly as the search
        // stamped its own epochs — but on the times VAL will read.
        if let Some(clk) = clock {
            s.fv[clk] = h.time;
            s.fdef[clk] = true;
        }
    }
    if !task.op_applicable(end_op, &s) {
        if dbg {
            eprintln!("[audit] TRAJ-END inapplicable at the horizon");
        }
        return false;
    }
    s = task.apply(end_op, &s);
    let ok = task.goal_met_with(&s, goal_pos, goal_num);
    if dbg && !ok {
        eprintln!(
            "[audit] goal unmet after emitted replay of {:?}",
            plan.steps
                .iter()
                .map(|st| format!("{:.3}:{}[{:?}]", st.time, st.action, st.duration))
                .collect::<Vec<_>>()
        );
    }
    ok
}

// ---------------------------------------------------------------------------
// Temporal plan validation (independent of the search).
// ---------------------------------------------------------------------------

/// Validate a [`TimedPlan`] against the temporal semantics, independently of how
/// it was produced: expand each durative step into a START happening at `t` and
/// an END happening at `t + duration`, order all happenings by time (ends before
/// starts at equal time), and simulate over the same snap-action compilation —
/// checking each happening's precondition + `over all` invariant holds, applying
/// its effects, cross-checking each duration against the domain expression, and
/// finally that the goal holds. Returns `Ok(())` if executable and goal-reaching,
/// else a human-readable reason. A cross-check on the search (and on any
/// externally-supplied plan).
///
/// Since 0.23 Phase 2 the pair's `(:constraints ...)` block is refereed too:
/// the ORIGINAL constraints fold over the replayed state trajectory (S_0
/// included) exactly as `verify.rs` does classically — the oracle stays
/// independent of the compiled monitors, and the snap task grounded here
/// carries none. Since 0.24 Phase 4 the fold is TIMED: each replayed state
/// carries the happening time that created it (S_0 at 0), and `within` /
/// `always-within` fold over those times — the plan's own timestamps, the
/// same trajectory VAL judges. `hold-during` / `hold-after` still make
/// expansion (and so validation) fail by name: a plan for a problem this
/// validator cannot check is never `Ok`. Soft `(preference ...)`
/// constraints are scoring, not validity, and do not participate. On
/// ε-separated plans (every happening its own instant) the fold's
/// per-happening states match VAL's trajectory exactly.
pub fn validate(domain: &Domain, problem: &Problem, plan: &TimedPlan) -> Result<(), String> {
    let expanded =
        crate::constraints::expand(domain, problem).map_err(|e| format!("constraints: {e}"))?;
    let c = compile(domain, problem);
    let task = match ground_stratified(&c.domain, &c.problem, 1) {
        Outcome::Task(t) => t,
        Outcome::GoalTrue if plan.steps.is_empty() || expanded.hard.is_empty() => {
            return if plan.steps.is_empty() {
                // Trajectory = [S_0] at time 0: fold each hard instance
                // over init alone.
                for t in &expanded.hard {
                    let mut f = crate::constraints::Fold::new(t);
                    f.step_at(0.0, &mut |phi| {
                        crate::constraints::eval_static(phi, problem)
                    });
                    if !f.accepted() {
                        return Err(format!(
                            "trajectory constraint ({}) violated by the empty plan",
                            f.op_name()
                        ));
                    }
                }
                Ok(())
            } else {
                Err("goal is already true but the plan is non-empty".into())
            };
        }
        Outcome::GoalTrue => {
            // A trivial goal with HARD constraints and a non-empty plan:
            // the objective lives in the (:constraints ...) block —
            // storage-time-constraints ships `(:goal (and))` — so force the
            // task (the validator grounding entry skips goal verdicts) and
            // replay for the fold below.
            match crate::ground::ground_task(&c.domain, &c.problem, 1) {
                Some(t) => t,
                None => return Err("grounding failed (empty type)".into()),
            }
        }
        _ => return Err("problem grounds to unsolvable".into()),
    };
    let init = task.initial();
    let modified = modified_fluents(&task);
    let snap_by_start: HashMap<&str, &SnapInfo> = c
        .snaps
        .iter()
        .map(|s| (s.start_action.as_str(), s))
        .collect();
    let find = |disp: &str| {
        task.op_display
            .iter()
            .position(|d| d == disp)
            .ok_or_else(|| format!("plan references unknown action `{disp}`"))
    };

    struct Happening<'a> {
        time: f64,
        op: usize,
        is_start: bool,
        zero_end: bool,
        /// Deferred duration cross-check for STATE-DEPENDENT durations
        /// (bounds reading fluents some op assigns): evaluated against the
        /// simulation state when this start fires, exactly as the search
        /// resolved it. `(stated duration, snap, args, step display)`.
        dur_check: Option<(f64, &'a SnapInfo, Vec<&'a str>, &'a str)>,
    }
    let mut happenings: Vec<Happening> = Vec::new();
    for step in &plan.steps {
        let mut it = step.action.splitn(2, ' ');
        let head = it.next().unwrap_or("");
        let rest = it.next();
        let with = |suffix: &str| match rest {
            Some(r) => format!("{head}{suffix} {r}"),
            None => format!("{head}{suffix}"),
        };
        match step.duration {
            Some(dur) => {
                let start_name = format!("{head}-START");
                let snap = snap_by_start
                    .get(start_name.as_str())
                    .ok_or_else(|| format!("`{head}` is not a durative action"))?;
                // cross-check the stated duration against the domain's constraint:
                // it must fall within the `[min, max]` range (a fixed `=` collapses the
                // range to a point, recovering exact-equality). Bounds reading a
                // fluent some op assigns are checked at the start happening
                // against the simulation state (init would be wrong).
                let args: Vec<&str> = rest
                    .map(|r| r.split_whitespace().collect())
                    .unwrap_or_default();
                let bind = duration_bind(snap, &args);
                let state_dep = [&snap.duration.min, &snap.duration.max]
                    .into_iter()
                    .flatten()
                    .any(|e| {
                        ground_duration_nexpr(e, &bind, &task).is_some_and(|ne| {
                            let mut v = Vec::new();
                            ne.collect_fluents(&mut v);
                            v.iter().any(|&f| modified[f as usize])
                        })
                    });
                let mut dur_check = None;
                if state_dep {
                    dur_check = Some((dur, *snap, args.clone(), step.action.as_str()));
                } else {
                    let (lo, hi) = eval_duration_bounds(snap, &args, &task, &init);
                    if let Some(min) = lo {
                        if dur < min - 1e-6 {
                            return Err(format!(
                                "`{}` has duration {dur} below the domain minimum {min}",
                                step.action
                            ));
                        }
                    }
                    if let Some(max) = hi {
                        if dur > max + 1e-6 {
                            return Err(format!(
                                "`{}` has duration {dur} above the domain maximum {max}",
                                step.action
                            ));
                        }
                    }
                }
                happenings.push(Happening {
                    time: step.time,
                    op: find(&with("-START"))?,
                    is_start: true,
                    zero_end: false,
                    dur_check,
                });
                happenings.push(Happening {
                    time: step.time + dur,
                    op: find(&with("-END"))?,
                    is_start: false,
                    zero_end: dur.abs() < EPS / 2.0,
                    dur_check: None,
                });
            }
            None => happenings.push(Happening {
                time: step.time,
                op: find(&step.action)?,
                is_start: true,
                zero_end: false,
                dur_check: None,
            }),
        }
    }

    // Replay timed initial literals as exogenous happenings, up to the plan horizon
    // (the last action happening). A TIL strictly after the plan's end is beyond the
    // plan's interval and must not retroactively undo the end-state goal check.
    let horizon = happenings.iter().map(|h| h.time).fold(0.0f64, f64::max);
    for (t, name) in &c.til_ops {
        if *t <= horizon + EPS {
            happenings.push(Happening {
                time: *t,
                op: find(name)?,
                // fire with ends (before starts) at the same epoch, so a gate the TIL
                // opens is available to an action starting at that instant.
                is_start: false,
                zero_end: false,
                dur_check: None,
            });
        }
    }

    // Execute in time order; at the SAME decision epoch, ends (which free
    // tokens/resources) fire before starts (which consume them) — ferroplan's
    // decision-epoch semantics. Key on the ε-grid-rounded time, not the raw float,
    // so a producer-END and consumer-START at the same epoch order deterministically
    // even when composition offsets introduce sub-ε float noise.
    happenings.sort_by_key(|h| {
        (
            (h.time / EPS).round() as i64,
            epoch_rank(h.is_start, h.zero_end),
        )
    });
    let mut state = init.clone();
    // Constraint folds observe S_0 (time 0), then every post-happening
    // state AT ITS HAPPENING TIME — the timed operators (0.24 Phase 4)
    // fold over the plan's own timestamps, the trajectory VAL judges.
    let mut folds: Vec<crate::constraints::Fold> = expanded
        .hard
        .iter()
        .map(crate::constraints::Fold::new)
        .collect();
    for f in &mut folds {
        f.step_at(0.0, &mut |phi| {
            crate::verify::eval_formula(&task, &state, phi)
        });
    }
    for h in &happenings {
        if let Some((dur, snap, args, disp)) = &h.dur_check {
            let (lo, hi) = eval_duration_bounds(snap, args, &task, &state);
            if let Some(min) = lo {
                if *dur < min - 1e-6 {
                    return Err(format!(
                        "`{disp}` has duration {dur} below the domain minimum {min}",
                    ));
                }
            }
            if let Some(max) = hi {
                if *dur > max + 1e-6 {
                    return Err(format!(
                        "`{disp}` has duration {dur} above the domain maximum {max}",
                    ));
                }
            }
        }
        if !task.op_applicable(h.op, &state) {
            return Err(format!(
                "at t={:.3}, `{}` is not applicable (precondition or invariant violated)",
                h.time, task.op_display[h.op]
            ));
        }
        state = task.apply(h.op, &state);
        for f in &mut folds {
            f.step_at(h.time, &mut |phi| {
                crate::verify::eval_formula(&task, &state, phi)
            });
        }
    }
    if !task.goal_met(&state) {
        return Err("the plan does not achieve the goal".into());
    }
    if let Some(f) = folds.iter().find(|f| !f.accepted()) {
        return Err(format!(
            "trajectory constraint ({}) violated over the plan's state trajectory",
            f.op_name()
        ));
    }
    Ok(())
}

/// The post-hoc preference score (0.25 Phase 2 — the complex-preferences
/// entry): the plan's PDDL3 soft story, computed INDEPENDENTLY of the
/// search. Soft trajectory constraints fold over the replayed, timestamped
/// state trajectory exactly as `validate`'s hard fold does (same `Fold`
/// machinery, same happening order, S_0 included); goal preferences
/// evaluate in the final state; `(is-violated name)` is the PDDL3 count —
/// one instance per (preference × outer forall binding), so a name
/// appears in `violated` once per violated instance.
#[derive(Debug)]
pub struct SoftScore {
    /// The problem's `:metric` evaluated with the plan's is-violated
    /// counts, `total-time` = makespan, and any remaining fluents read
    /// from the final replayed state. `None` when the metric reads
    /// something this scorer cannot evaluate.
    pub metric: Option<f64>,
    /// Violated preference instances (PDDL3 counting — see above).
    pub violated: Vec<String>,
    /// Satisfied preference instances.
    pub satisfied: usize,
}

/// Score a temporal plan's preferences against the ORIGINAL pair.
/// `None` when the pair carries no preferences, when expansion fails, or
/// when the plan does not replay (a plan this cannot score is a plan
/// `validate` would reject — callers score validated plans).
pub fn score_soft(domain: &Domain, problem: &Problem, plan: &TimedPlan) -> Option<SoftScore> {
    SoftScorer::prepare(domain, problem)?.score(plan)
}

/// [`score_soft`] split at its cost line (0.28 Lane S): `prepare` pays the
/// expansion and the GROUNDING of the original pair once, `score` is a
/// replay. The preference tiers build the scorer right after banking --
/// while there is wall to pay for it -- and score the banked plan and the
/// chase's plan through the same instance, instead of grounding the task
/// again after the deadline for a plan that was already in hand.
pub struct SoftScorer<'a> {
    domain: &'a Domain,
    problem: &'a Problem,
    objs: HashMap<Sym, Vec<Sym>>,
    goal_prefs: Vec<(String, Formula)>,
    exp: crate::constraints::Expanded,
    /// The FULL snap compile and its grounding -- only under `FF_SCORE_FULL`
    /// (0.29 Lane 1, the scorer at plan size): grounding the whole task to
    /// score one plan cost 4.4 GB on pipesworld-complex and 12.7 s on
    /// pathways-complex i20, and four complex cells banked "NOT scored"
    /// because the memory budget left no room for it. By default `score`
    /// specialises the domain to the plan's own steps and grounds THAT
    /// (`tcompress::specialise`), so the scorer costs what the plan is.
    full: Option<(TemporalCompiled, PackedTask)>,
    /// The original init's atoms by display: a fact the plan-sized grounding
    /// never reaches reads from here when a preference asks (static-true
    /// facts are compiled away; nothing else the plan did not touch is
    /// true).
    init: std::collections::HashSet<String>,
    /// The last plan-sized grounding, keyed by the plan's distinct ground
    /// steps: the tiers score the banked plan and then the chase's, and a
    /// chase that returned the same plan (or none) scores on the grounding
    /// already built -- a replay, as the full scorer's second score was.
    #[allow(clippy::type_complexity)]
    cache: std::cell::RefCell<Option<(Vec<String>, TemporalCompiled, PackedTask)>>,
}

impl<'a> SoftScorer<'a> {
    /// `None` when the pair carries no preferences of any kind (goal, soft
    /// trajectory, or durative-action condition), or when expansion or
    /// grounding fails -- the cases where [`score_soft`] has nothing to say
    /// about ANY plan.
    pub fn prepare(domain: &'a Domain, problem: &'a Problem) -> Option<Self> {
        let objs = crate::ground::objects_by_type(domain, problem);
        let goal_prefs = crate::pddl3::preferences(&problem.goal, &objs);
        let exp = crate::constraints::expand(domain, problem).ok()?;
        let cond_prefs_declared = domain.durative_actions.iter().any(|da| {
            da.conditions
                .iter()
                .any(|(_, f)| matches!(f, Formula::Pref(..)))
        });
        if goal_prefs.is_empty() && exp.soft.is_empty() && !cond_prefs_declared {
            return None;
        }
        let full = if std::env::var("FF_SCORE_FULL").is_ok() {
            let c = compile(domain, problem);
            let task = crate::ground::ground_task(&c.domain, &c.problem, 1)?;
            Some((c, task))
        } else {
            None
        };
        let init = problem
            .init_atoms
            .iter()
            .map(|(p, a)| {
                if a.is_empty() {
                    format!("({p})")
                } else {
                    format!("({p} {})", a.join(" "))
                }
            })
            .collect();
        Some(SoftScorer {
            domain,
            problem,
            objs,
            goal_prefs,
            exp,
            full,
            init,
            cache: std::cell::RefCell::new(None),
        })
    }

    /// [`Self::prepare`] with the FULL grounding, whatever the hatch says --
    /// the fixture that pins the plan-sized scorer to it.
    pub fn prepare_full(domain: &'a Domain, problem: &'a Problem) -> Option<Self> {
        let mut s = Self::prepare(domain, problem)?;
        if s.full.is_none() {
            let c = compile(domain, problem);
            let task = crate::ground::ground_task(&c.domain, &c.problem, 1)?;
            s.full = Some((c, task));
        }
        Some(s)
    }

    /// Score one plan. `None` when the plan does not replay, or when it
    /// touches no preference at all (a pair whose only preferences are
    /// action conditions, and a plan that applies none of those actions).
    pub fn score(&self, plan: &TimedPlan) -> Option<SoftScore> {
        if let Some((c, task)) = &self.full {
            return self.replay(c, task, plan, plan);
        }
        // The scorer at plan size: the domain specialised to this plan's
        // steps, compiled and grounded -- `steps` ops, not the task's.
        let (special, renamed) = crate::tcompress::specialise(self.domain, plan).ok()?;
        let mut sig: Vec<String> = plan.steps.iter().map(|s| s.action.clone()).collect();
        sig.sort();
        sig.dedup();
        let hit = self
            .cache
            .borrow()
            .as_ref()
            .is_some_and(|(k, _, _)| *k == sig);
        if !hit {
            let c = compile(&special, self.problem);
            let task = crate::ground::ground_task(&c.domain, &c.problem, 1)?;
            *self.cache.borrow_mut() = Some((sig, c, task));
        }
        let cache = self.cache.borrow();
        let (_, c, task) = cache.as_ref()?;
        self.replay(c, task, &renamed, plan)
    }

    /// Replay `ops_plan` (the plan as the grounded `task` names its actions)
    /// and score it; `plan` is the original, whose step heads name the
    /// durative actions the condition preferences live on. The two are the
    /// same object on the full grounding and the renamed/original pair on
    /// the plan-sized one.
    fn replay(
        &self,
        c: &TemporalCompiled,
        task: &PackedTask,
        ops_plan: &TimedPlan,
        plan: &TimedPlan,
    ) -> Option<SoftScore> {
        let SoftScorer {
            domain,
            problem,
            objs,
            goal_prefs,
            exp,
            ..
        } = self;
        let init = Some(&self.init);
        let ev = |task: &PackedTask, state: &State, phi: &Formula| {
            crate::verify::eval_formula_init(task, state, phi, init)
        };
        // Condition preferences (0.28 Lane B): `(preference p (at start phi))`
        // on a durative action, bound per plan step. The search drops them
        // (grounding reads a positive Pref as true); the count lives here, one
        // instance per APPLICATION -- PDDL3's action-preference semantics.
        let cond_prefs: Vec<Vec<(TimeSpec, String, Formula)>> = plan
            .steps
            .iter()
            .map(|step| {
                let mut it = step.action.split_whitespace();
                let head = it.next().unwrap_or("");
                let args: Vec<&str> = it.collect();
                let Some(da) = domain
                    .durative_actions
                    .iter()
                    .find(|a| a.name.eq_ignore_ascii_case(head))
                else {
                    return Vec::new();
                };
                if step.duration.is_none() || da.params.len() != args.len() {
                    return Vec::new();
                }
                let b: HashMap<Sym, Sym> = da
                    .params
                    .iter()
                    .zip(&args)
                    .map(|((v, _), a)| (v.clone(), a.to_string()))
                    .collect();
                da.conditions
                    .iter()
                    .filter_map(|(ts, f)| match f {
                        Formula::Pref(name, phi) => Some((
                            *ts,
                            name.clone()
                                .unwrap_or_else(|| format!("{}-condition", da.name)),
                            crate::constraints::expand_quantifiers(
                                &crate::pddl3::subst_formula(phi, &b),
                                objs,
                            ),
                        )),
                        _ => None,
                    })
                    .collect()
            })
            .collect();
        if goal_prefs.is_empty() && exp.soft.is_empty() && cond_prefs.iter().all(Vec::is_empty) {
            return None;
        }
        let find = |disp: &str| task.op_display.iter().position(|d| d == disp);

        struct H {
            time: f64,
            op: usize,
            is_start: bool,
            zero_end: bool,
            step: Option<usize>,
        }
        let mut hs: Vec<H> = Vec::new();
        for (si, step) in ops_plan.steps.iter().enumerate() {
            let mut it = step.action.splitn(2, ' ');
            let head = it.next().unwrap_or("");
            let rest = it.next();
            let with = |suffix: &str| match rest {
                Some(r) => format!("{head}{suffix} {r}"),
                None => format!("{head}{suffix}"),
            };
            match step.duration {
                Some(dur) => {
                    hs.push(H {
                        time: step.time,
                        op: find(&with("-START"))?,
                        is_start: true,
                        zero_end: false,
                        step: Some(si),
                    });
                    hs.push(H {
                        time: step.time + dur,
                        op: find(&with("-END"))?,
                        is_start: false,
                        zero_end: dur.abs() < EPS / 2.0,
                        step: Some(si),
                    });
                }
                None => hs.push(H {
                    time: step.time,
                    op: find(&step.action)?,
                    is_start: true,
                    zero_end: false,
                    step: None,
                }),
            }
        }
        // TILs replay as exogenous happenings up to the plan horizon, with
        // ends at the same epoch — validate's rule, verbatim.
        let horizon = hs.iter().map(|h| h.time).fold(0.0f64, f64::max);
        for (t, name) in &c.til_ops {
            if *t <= horizon + EPS {
                hs.push(H {
                    time: *t,
                    op: find(name)?,
                    is_start: false,
                    zero_end: false,
                    step: None,
                });
            }
        }
        hs.sort_by_key(|h| {
            (
                (h.time / EPS).round() as i64,
                epoch_rank(h.is_start, h.zero_end),
            )
        });

        let mut state = task.initial();
        // One fold per soft-instance MEMBER, tagged with its instance index —
        // an instance is violated iff ANY member's fold rejects.
        let mut folds: Vec<(usize, crate::constraints::Fold)> = Vec::new();
        for (i, (_, members)) in exp.soft.iter().enumerate() {
            for t in members {
                folds.push((i, crate::constraints::Fold::new(t)));
            }
        }
        for (_, f) in &mut folds {
            f.step_at(0.0, &mut |phi| ev(task, &state, phi));
        }
        // (step, condition index, violated so far) for each open `over all`
        // preference: it reads every state strictly inside its action's
        // interval, i.e. the state before each happening up to its own end.
        let mut open: Vec<(usize, usize, bool)> = Vec::new();
        let mut cond_seen: Vec<(String, bool)> = Vec::new();
        for h in &hs {
            for (s, k, v) in &mut open {
                if !*v && !ev(task, &state, &cond_prefs[*s][*k].2) {
                    *v = true;
                }
            }
            if let Some(s) = h.step {
                for (ts, name, phi) in &cond_prefs[s] {
                    if matches!(
                        (ts, h.is_start),
                        (TimeSpec::Start, true) | (TimeSpec::End, false)
                    ) {
                        let held = ev(task, &state, phi);
                        cond_seen.push((name.clone(), !held));
                    }
                }
                if !h.is_start {
                    open.retain(|&(os, k, v)| {
                        if os == s {
                            cond_seen.push((cond_prefs[s][k].1.clone(), v));
                            false
                        } else {
                            true
                        }
                    });
                }
            }
            if !task.op_applicable(h.op, &state) {
                return None;
            }
            state = task.apply(h.op, &state);
            if let (Some(s), true) = (h.step, h.is_start) {
                for (k, (ts, _, _)) in cond_prefs[s].iter().enumerate() {
                    if *ts == TimeSpec::All {
                        open.push((s, k, false));
                    }
                }
            }
            for (_, f) in &mut folds {
                f.step_at(h.time, &mut |phi| ev(task, &state, phi));
            }
        }

        let mut inst_viol = vec![false; exp.soft.len()];
        for (i, f) in &folds {
            if !f.accepted() {
                inst_viol[*i] = true;
            }
        }
        let mut violated: Vec<String> = Vec::new();
        let mut satisfied = 0usize;
        let mut counts: HashMap<String, f64> = HashMap::new();
        for (i, (name, _)) in exp.soft.iter().enumerate() {
            if inst_viol[i] {
                violated.push(name.clone());
                *counts.entry(name.to_ascii_uppercase()).or_insert(0.0) += 1.0;
            } else {
                satisfied += 1;
            }
        }
        for (name, v) in cond_seen {
            if v {
                *counts.entry(name.to_ascii_uppercase()).or_insert(0.0) += 1.0;
                violated.push(name);
            } else {
                satisfied += 1;
            }
        }
        for (name, phi) in goal_prefs.iter() {
            if ev(task, &state, phi) {
                satisfied += 1;
            } else {
                violated.push(name.clone());
                *counts.entry(name.to_ascii_uppercase()).or_insert(0.0) += 1.0;
            }
        }

        let metric = problem
            .metric
            .as_ref()
            .and_then(|(_, e)| eval_pref_metric(e, &counts, plan.makespan, task, &state));
        Some(SoftScore {
            metric,
            violated,
            satisfied,
        })
    }
}

/// Evaluate a PDDL3 `:metric` expression under the scored plan:
/// `(is-violated p)` reads the instance-violation count, `(total-time)`
/// the makespan, and any other fluent the final replayed state (the
/// two-source lookup `eval_expr` uses). `None` on anything unreadable —
/// an honest no-score, never a guessed number.
fn eval_pref_metric(
    e: &Expr,
    viol: &HashMap<String, f64>,
    makespan: f64,
    task: &PackedTask,
    fin: &State,
) -> Option<f64> {
    match e {
        Expr::Num(n) => Some(*n),
        Expr::Fluent(name, terms) => {
            if name.eq_ignore_ascii_case("is-violated") {
                let arg = match terms.first() {
                    Some(Term::Const(c)) => c.to_ascii_uppercase(),
                    _ => return None,
                };
                return Some(*viol.get(&arg).unwrap_or(&0.0));
            }
            if name.eq_ignore_ascii_case("total-time") && terms.is_empty() {
                return Some(makespan);
            }
            let mut disp = String::from("(");
            disp.push_str(name);
            for t in terms {
                disp.push(' ');
                match t {
                    Term::Const(c) => disp.push_str(c),
                    Term::Var(_) => return None,
                }
            }
            disp.push(')');
            match task.fluent_id(&disp) {
                Some(id) => fin.fdef[id].then(|| fin.fv[id]),
                None => task.static_fluent(&disp),
            }
        }
        Expr::Add(a, b) => Some(
            eval_pref_metric(a, viol, makespan, task, fin)?
                + eval_pref_metric(b, viol, makespan, task, fin)?,
        ),
        Expr::Sub(a, b) => Some(
            eval_pref_metric(a, viol, makespan, task, fin)?
                - eval_pref_metric(b, viol, makespan, task, fin)?,
        ),
        Expr::Mul(a, b) => Some(
            eval_pref_metric(a, viol, makespan, task, fin)?
                * eval_pref_metric(b, viol, makespan, task, fin)?,
        ),
        Expr::Div(a, b) => {
            let d = eval_pref_metric(b, viol, makespan, task, fin)?;
            if d == 0.0 {
                return None;
            }
            Some(eval_pref_metric(a, viol, makespan, task, fin)? / d)
        }
        Expr::Neg(a) => Some(-eval_pref_metric(a, viol, makespan, task, fin)?),
    }
}

/// Replay a composed `TimedPlan` over `state` in global-time happening order (ends
/// before starts at equal time) and return the post-state, or `None` if any
/// happening is inapplicable on the running state (a shared-resource shortfall or
/// stale precondition — the decomposer's conflict signal). Mirrors `validate`'s
/// simulation loop, minus the duration cross-check and goal check, over the SAME
/// grounded `task` whose `op_display` the plan's steps name.
pub(crate) fn treplay(task: &PackedTask, state: &State, plan: &TimedPlan) -> Option<State> {
    treplay_with_exempt(task, state, plan, &[])
}

/// [`treplay`] where ops in `exempt` (sorted) skip the applicability check —
/// the session's scheduled-event setters (0.14 Phase 3) sit behind a
/// never-true fence exactly so nothing BUT an agenda/replay fires them, and
/// exogenous events don't ask permission (the same exemption the search's
/// time-advance block applies to `Kind::Til`).
pub(crate) fn treplay_with_exempt(
    task: &PackedTask,
    state: &State,
    plan: &TimedPlan,
    exempt: &[usize],
) -> Option<State> {
    let find = |disp: &str| task.op_display.iter().position(|d| d == disp);
    struct H {
        time: f64,
        op: usize,
        is_start: bool,
        zero_end: bool,
    }
    let mut hs: Vec<H> = Vec::new();
    for step in &plan.steps {
        let mut it = step.action.splitn(2, ' ');
        let head = it.next().unwrap_or("");
        let rest = it.next();
        let with = |suffix: &str| match rest {
            Some(r) => format!("{head}{suffix} {r}"),
            None => format!("{head}{suffix}"),
        };
        match step.duration {
            Some(dur) => {
                hs.push(H {
                    time: step.time,
                    op: find(&with("-START"))?,
                    is_start: true,
                    zero_end: false,
                });
                hs.push(H {
                    time: step.time + dur,
                    op: find(&with("-END"))?,
                    is_start: false,
                    zero_end: dur.abs() < EPS / 2.0,
                });
            }
            None => {
                let op = find(&step.action)?;
                hs.push(H {
                    time: step.time,
                    // Exempt ops (injected exogenous events) and injected
                    // `-END` happenings (a session's running intervals) fire
                    // from the agenda BEFORE same-instant starts in the
                    // search; the replay sorts them with the ends to match.
                    is_start: exempt.binary_search(&op).is_err() && !head.ends_with("-END"),
                    zero_end: false,
                    op,
                });
            }
        }
    }
    // Same ε-grid-rounded ordering as `validate` (ends before starts at one epoch),
    // so the decomposer's per-contract replay agrees with the global validator.
    hs.sort_by_key(|h| {
        (
            (h.time / EPS).round() as i64,
            epoch_rank(h.is_start, h.zero_end),
        )
    });
    let mut s = state.clone();
    for h in &hs {
        if exempt.binary_search(&h.op).is_err() && !task.op_applicable(h.op, &s) {
            return None;
        }
        s = task.apply(h.op, &s);
    }
    Some(s)
}

// ---------------------------------------------------------------------------
// ε-separation: make plans valid under PDDL2.1 continuous-time semantics.
// ---------------------------------------------------------------------------

/// PDDL2.1 separation between mutex happenings (the IPC convention).
pub(crate) const EPS: f64 = 0.001;

/// A happening's rank inside one ε-epoch. Ends fire before starts -- an end
/// frees the token a same-instant start takes (the decision-epoch order) --
/// with ONE exception (0.28): the END of a ZERO-DURATION step shares its own
/// START's epoch, and "ends first" fired it before the start that makes it
/// applicable. Every replay in this module sorted that way, so every plan
/// through pathways' dur-0 `choose`/`initialize` was refused by the
/// validator, though the search that builds such plans and VAL both order
/// the pair start-then-end. Those ends fire last.
#[inline]
pub(crate) fn epoch_rank(is_start: bool, zero_end: bool) -> u8 {
    if zero_end {
        2
    } else {
        is_start as u8
    }
}

/// Re-time a plan so mutex happenings are ε-separated (PDDL2.1 / VAL validity):
/// the decision-epoch search coincides dependent happenings (e.g. one action
/// starting the instant another's at-end effect lands), which VAL rejects. We
/// model the plan's happenings as a simple temporal network — preserve the
/// execution order, pin each end at start+duration, force ε between mutex pairs —
/// and solve the earliest-time schedule by longest paths (Bellman–Ford). On any
/// inconsistency or for very large plans the original plan is returned unchanged.
/// `monitor_watch` (0.23 Phase 2, audit-red RE-emission only — `None` on
/// every first emission, constrained or not): per monitor transition, the
/// fact atoms its condition reads. Same-slot pairs where a START's and an
/// END's unconditional effects both touch one transition's read set gain a
/// start-before-end edge — the repair direction the ends-first tie-break
/// cannot produce. Wrong extra edges degrade safely: a cycle keeps today's
/// order and the STN veto keeps the raw schedule, both of which the caller
/// re-audits.
fn epsilon_separate(
    task: &PackedTask,
    inv: &InvMap,
    plan: TimedPlan,
    floor_to_search: bool,
    monitor_watch: Option<&[Vec<u32>]>,
) -> TimedPlan {
    // happening: (owning step index, is_start, end-op id for ends). The end
    // op id came back in 0.18: same-slot END groups must be ordered by the
    // INVARIANT relation (below), and the display lookups gate on
    // mappability (an unmappable step means we cannot trust the schedule).
    struct H {
        step: usize,
        is_start: bool,
        time: f64,
        end_op: Option<usize>,
        start_op: Option<usize>,
    }
    let find = |disp: &str| task.op_display.iter().position(|d| d == disp);
    let mut hs: Vec<H> = Vec::new();
    for (si, step) in plan.steps.iter().enumerate() {
        let mut it = step.action.splitn(2, ' ');
        let head = it.next().unwrap_or("");
        let rest = it.next();
        match step.duration {
            Some(dur) => {
                let sd = match rest {
                    Some(r) => format!("{head}-START {r}"),
                    None => format!("{head}-START"),
                };
                let ed = match rest {
                    Some(r) => format!("{head}-END {r}"),
                    None => format!("{head}-END"),
                };
                match (find(&sd), find(&ed)) {
                    (Some(so), Some(eo)) => {
                        hs.push(H {
                            step: si,
                            is_start: true,
                            time: step.time,
                            end_op: None,
                            start_op: Some(so),
                        });
                        hs.push(H {
                            step: si,
                            is_start: false,
                            time: step.time + dur,
                            end_op: Some(eo),
                            start_op: None,
                        });
                    }
                    _ => {
                        if std::env::var("FF_RES_DEBUG").is_ok() {
                            eprintln!("[eps] cannot map `{sd}`/`{ed}` -> plan left unseparated");
                        }
                        return plan; // can't map -> leave as-is
                    }
                }
            }
            None => match find(&step.action) {
                Some(o) => hs.push(H {
                    step: si,
                    is_start: true,
                    time: step.time,
                    end_op: None,
                    start_op: Some(o),
                }),
                None => return plan,
            },
        }
    }
    let n = hs.len();
    if n == 0 {
        return plan; // nothing to do
    }
    if n > 2000 {
        // (2000 happenings ≈ 1000 steps; the elevator tails exceeded the old
        // 600 cap and shipped UNseparated plans VAL would reject.) Too large
        // to schedule cheaply — but NEVER silently (0.23 Phase 3): the raw
        // plan coincides mutex happenings, VAL rejects those, and a silent
        // exit here books that board row as an unexplained VAL-RED. The 60 s
        // temporal tier is exactly where >1000-step plans start arriving,
        // so the escape names itself, unconditionally — not behind
        // FF_RES_DEBUG like the mappability/consistency escapes, which fire
        // on plan SHAPES; this one fires on plan SIZE, a budget-tier smell
        // the sweep log must surface.
        eprintln!(
            "[eps] {n} happenings exceed the 2000-happening separation cap -> \
             plan shipped UNSEPARATED (VAL will reject coincident mutex happenings)"
        );
        return plan;
    }
    // execution order: by time, ends before starts at equal time
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by(|&a, &b| {
        hs[a]
            .time
            .partial_cmp(&hs[b].time)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(hs[a].is_start.cmp(&hs[b].is_start))
    });
    // Same-slot groups: the sort above breaks equal-time ties ends-first
    // then by construction order, which is NOT the engine's tie-scan order
    // — and the difference is load-bearing in three witnessed shapes. Ends
    // among ends (0.18, the 2014 match-cellar family; the eps-cross
    // fixture): an end whose unconditional deletes (adds) hit another
    // still-pending interval's invariant positives (negatives) must fire
    // AFTER that interval's end, or the STN pushes the victim ε past its
    // window. Starts among starts (0.20, the map-analyzer surgery; the
    // eps-provider fixture): a start whose at-start add provides another
    // start's precondition must fire FIRST. And ACROSS kinds (0.21, the
    // map-analyzer i17/i18/i20 residue; the eps-threat fixture): a start
    // whose precondition an end's effects delete was certified BEFORE that
    // end by the search, but ends-first emission inverts it — the
    // reader-start must precede the deleter-end, an order no within-kind
    // bubble can reach. One per-slot topological order (Kahn) carries all
    // three, plus three conservative cross-kind guards: an end whose adds
    // provide a start's precondition keeps today's ε-chaining; an end
    // whose still-open `over all` invariant a start's effects would break
    // keeps that start behind the end; and an end whose effects would
    // break a crossing start's OWN invariant keeps it ahead of that start
    // (the witness fix must not trade one VAL-red for another). Relation-
    // free END pairs are chained in today's order — ends are rigid, pinned
    // at start+duration by starts already ε-chained in earlier slots, so
    // any other end order hands the STN an infeasible chain and the veto
    // ships the raw zero-spread plan. Same-step start/end pairs
    // (zero-duration actions) carry no edge — the STN duration equality
    // orders them. The ready-queue tie-break replays today's order (ends
    // first, then construction order), so a group with no edges emits
    // byte-identically to the plain sort; a cycle (mutual relations no
    // guard-accepted plan produces) or an oversized group keeps today's
    // order for the STN consistency check to veto.
    {
        // step index -> its END op id (None for classical steps): the
        // cross-kind guards below need the START side's own interval
        // invariant, which the InvMap keys by end op.
        let step_end: Vec<Option<usize>> = {
            let mut v = vec![None; plan.steps.len()];
            for h in &hs {
                if !h.is_start {
                    v[h.step] = h.end_op;
                }
            }
            v
        };
        // Does `eff_op`'s unconditional effect set break the open invariant
        // keyed by `inv_end`? (dels hit its positives, adds its negatives)
        let breaks_inv = |inv_end: usize, eff_op: usize| -> bool {
            inv.get(&inv_end).is_some_and(|(pos, neg, _)| {
                task.del.slice(eff_op).iter().any(|f| pos.contains(f))
                    || task.add.slice(eff_op).iter().any(|f| neg.contains(f))
            })
        };
        let must_precede = |a: usize, b: usize| -> bool {
            if hs[a].step == hs[b].step {
                return false;
            }
            let (ha, hb) = (&hs[a], &hs[b]);
            match (ha.end_op, ha.start_op, hb.end_op, hb.start_op) {
                // end -> start: ε-chaining (the end's adds provide the
                // start's precondition), the `over all` guard (the start's
                // effects would break the end's open invariant), or the
                // reader-side guard (the end's effects would break the
                // START's own invariant — a start pulled across such an end
                // would trap it inside its interval).
                (Some(ae), _, None, Some(bs)) => {
                    task.add
                        .slice(ae)
                        .iter()
                        .any(|f| task.pre_pos.slice(bs).contains(f))
                        || breaks_inv(ae, bs)
                        || step_end[hb.step].is_some_and(|bse| breaks_inv(bse, ae))
                }
                // start -> end: the end's dels hit the start's precondition
                // — the reader-start precedes the deleter-end. VETOED when
                // the end's effects also break the reader's own invariant:
                // that pair is unfixable by ordering (before: the end lands
                // inside the reader's interval; after: the precondition is
                // already deleted), so it keeps today's order for the
                // validator to referee instead of dragging the whole group
                // into a cycle fallback. On an audit-red re-emission
                // (`monitor_watch`), a start and an end that both touch one
                // monitor transition's condition reads ALSO order
                // start-first — the provider-before-breaker direction for
                // monitor observations (0.23 Phase 2).
                (None, Some(sa), Some(be), _) => {
                    (task
                        .del
                        .slice(be)
                        .iter()
                        .any(|f| task.pre_pos.slice(sa).contains(f))
                        || monitor_watch.is_some_and(|ws| {
                            let touches = |op: usize, w: &[u32]| {
                                task.add
                                    .slice(op)
                                    .iter()
                                    .chain(task.del.slice(op))
                                    .any(|f| w.contains(f))
                            };
                            ws.iter().any(|w| touches(sa, w) && touches(be, w))
                        }))
                        && !step_end[ha.step].is_some_and(|ase| breaks_inv(ase, be))
                }
                // end -> end: b's effects break a's invariant -> a first (0.18).
                (Some(ae), _, Some(be), _) => breaks_inv(ae, be),
                // start -> start: a's adds provide b's precondition -> a first (0.20).
                (None, Some(sa), None, Some(sb)) => task
                    .add
                    .slice(sa)
                    .iter()
                    .any(|f| task.pre_pos.slice(sb).contains(f)),
                _ => false,
            }
        };
        let slot = |x: f64| (x / EPS).round() as i64;
        let mut i = 0;
        while i < order.len() {
            let mut j = i + 1;
            while j < order.len() && slot(hs[order[j]].time) == slot(hs[order[i]].time) {
                j += 1;
            }
            // Cap 64: the group spans BOTH kinds, so it must cover any pair
            // of ≤16-happening runs the bubbles this pass replaced handled.
            if j - i > 1 && j - i <= 64 {
                let g: Vec<usize> = order[i..j].to_vec();
                let m = g.len();
                let mut edge = [0u64; 64];
                let mut indeg = [0u8; 64];
                for x in 0..m {
                    for y in 0..m {
                        if x != y && must_precede(g[x], g[y]) {
                            edge[x] |= 1u64 << y;
                            indeg[y] += 1;
                        }
                    }
                }
                // Rigidity defaults (the i17 STN veto, decoded): a slot's
                // ENDS are pinned at start+duration with their starts
                // already ε-chained in earlier slots, so today's end order
                // is the only one the STN can schedule when durations
                // match — yet the ready queue, left alone, emits an
                // unrelated end ahead of a reader-blocked EARLIER end, and
                // the consistency check then vetoes the WHOLE plan back to
                // raw zero-spread times (map-analyzer i17/i18/i20). Chain
                // every relation-free end pair in today's order: a blocked
                // end now holds its followers, and the reader crosses the
                // entire end run instead of splitting it.
                for x in 0..m {
                    for y in (x + 1)..m {
                        if hs[g[x]].end_op.is_some()
                            && hs[g[y]].end_op.is_some()
                            && edge[x] & (1u64 << y) == 0
                            && edge[y] & (1u64 << x) == 0
                        {
                            edge[x] |= 1u64 << y;
                            indeg[y] += 1;
                        }
                    }
                }
                let mut out: Vec<usize> = Vec::with_capacity(m);
                let mut used = [false; 64];
                while out.len() < m {
                    let Some(x) = (0..m).find(|&x| !used[x] && indeg[x] == 0) else {
                        break; // cycle: leave the whole group in today's order
                    };
                    used[x] = true;
                    out.push(g[x]);
                    for (y, d) in indeg.iter_mut().enumerate().take(m) {
                        if edge[x] & (1u64 << y) != 0 {
                            *d -= 1;
                        }
                    }
                }
                if out.len() == m {
                    order[i..j].copy_from_slice(&out);
                }
            }
            i = j;
        }
    }

    // STN edges: t[v] >= t[u] + w. TOTAL ε-ordering: every consecutive pair
    // in execution order is ε apart. Concurrency lives in INTERVAL OVERLAP,
    // not shared instants, so this keeps every genuinely concurrent plan
    // concurrent while making simultaneity — the only thing any mutex
    // definition can object to — impossible by construction. It subsumes the
    // pairwise interference test this pass used to run: first fact-only
    // (missed same-instant numeric write-write — elevator-numeric), then
    // fact+numeric footprints (still missed VAL's SYNTACTIC footprint: a
    // `forall (imply (includes o4 p) (started o4))` condition reads
    // `(started o4)` in VAL's mutex test even when the imply is statically
    // vacuous — the compiled precondition is semantically minimal and
    // under-approximates it; openstacks-temporal-ADL failed 50/60 plans on
    // exactly that). Makespan cost: ≤ n·ε ≈ milliseconds.
    let mut edges: Vec<(usize, usize, f64)> = Vec::new();
    for w in order.windows(2) {
        edges.push((w[0], w[1], EPS));
    }
    // duration equality: end = start + dur  (two inequalities)
    for (si, step) in plan.steps.iter().enumerate() {
        if let Some(dur) = step.duration {
            let (mut s, mut e) = (None, None);
            for (hi, h) in hs.iter().enumerate() {
                if h.step == si {
                    if h.is_start {
                        s = Some(hi)
                    } else {
                        e = Some(hi)
                    }
                }
            }
            if let (Some(s), Some(e)) = (s, e) {
                edges.push((s, e, dur));
                edges.push((e, s, -dur));
            }
        }
    }

    // longest-path (earliest feasible times) via Bellman–Ford. With timed initial
    // literals present, seed each happening at its SEARCH-assigned time as a lower
    // bound (the search already placed every happening at a TIL-feasible instant);
    // relaxation only pushes later, so a TIL-gated action can't be slid before its
    // gate. Without TILs, seed at 0 — byte-identical to the prior re-timing.
    let mut t: Vec<f64> = if floor_to_search {
        hs.iter().map(|h| h.time).collect()
    } else {
        vec![0.0f64; n]
    };
    for _ in 0..n {
        let mut changed = false;
        for &(u, v, w) in &edges {
            if t[v] < t[u] + w - 1e-12 {
                t[v] = t[u] + w;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    // positive-cycle check: another pass must not improve
    for &(u, v, w) in &edges {
        if t[v] < t[u] + w - 1e-12 {
            if std::env::var("FF_RES_DEBUG").is_ok() {
                eprintln!("[eps] STN inconsistency -> plan left unseparated");
            }
            return plan; // inconsistent ordering -> keep original
        }
    }

    // re-time the steps from the scheduled start happenings, SNAPPED to the
    // ε grid: accumulated float drift (0.003 + 1.0 + 0.001 =
    // 1.0039999999999999) leaves an intended ε gap a hair UNDER ε, and VAL
    // at tolerance ε then groups the two happenings as simultaneous — the
    // openstacks-temporal-ADL sweeps failed 20/30 + 30/30 plans on exactly
    // this before snapping. Rounding to whole ε slots puts every gap on the
    // safe side.
    let mut steps = plan.steps;
    for (hi, h) in hs.iter().enumerate() {
        if h.is_start {
            steps[h.step].time = (t[hi] / EPS).round() * EPS;
        }
    }
    let makespan = steps
        .iter()
        .map(|s| s.time + s.duration.unwrap_or(0.0))
        .fold(0.0f64, f64::max);
    TimedPlan { steps, makespan }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_refill_scale_survives_the_count_ceiling() {
        // A model that sits on the ceiling (the constraints board's shape).
        assert_eq!(scaled_node_cap(10 * MAX_NODES, 1), MAX_NODES);
        assert_eq!(scaled_node_cap(10 * MAX_NODES, 2), 2 * MAX_NODES);
        assert_eq!(scaled_node_cap(10 * MAX_NODES, 64), 64 * MAX_NODES);
        // A model under the ceiling scales from where it is.
        assert_eq!(scaled_node_cap(1_000, 4), 4_000);
        // Saturation, never a wrap.
        assert_eq!(scaled_node_cap(usize::MAX, usize::MAX), usize::MAX);
    }

    /// The 0.23 Phase 2 pin, unit half (integration half:
    /// tests/temporal_constraints.rs): a monitor's violation flip is
    /// conditional-effect condition-read interference the ε-repair's
    /// footprint guards do not model. C-END deletes (p) on the same ε-slot
    /// where B-START adds (q); the search order (B before C's end) holds
    /// `always (or p q)`, the plain ends-first emission inverts it and
    /// exposes an intermediate state with neither. The audit must reject
    /// the inverted schedule and accept the compliant one — that refusal is
    /// what keeps a constrained plan from shipping VAL-red.
    #[test]
    fn monitor_audit_refuses_the_emitted_order_flip() {
        let dom = "(define (domain epsmon)
          (:requirements :strips :durative-actions :constraints)
          (:predicates (p) (q) (g1) (g2) (g3))
          (:durative-action acta
            :parameters ()
            :duration (= ?duration 2)
            :condition (at start (p))
            :effect (at end (g1)))
          (:durative-action actb
            :parameters ()
            :duration (= ?duration 1)
            :condition (at start (g1))
            :effect (and (at start (q)) (at end (g2))))
          (:durative-action actc
            :parameters ()
            :duration (= ?duration 2)
            :condition (at start (p))
            :effect (and (at end (not (p))) (at end (g3)))))";
        let prb = "(define (problem pe) (:domain epsmon)
          (:init (p)) (:goal (and (g1) (g2) (g3)))
          (:constraints (always (or (p) (q)))))";
        let d = crate::parser::parse_domain(dom).unwrap();
        let p = crate::parser::parse_problem(prb).unwrap();
        let c = compile(&d, &p);
        let (cd, cp) = crate::constraints::compile(&c.domain, &c.problem).expect("monitor compile");
        let task = match crate::ground::ground_stratified(&cd, &cp, 1) {
            crate::ground::Outcome::Task(t) => t,
            _ => panic!("ground"),
        };
        let (kinds, _dur, _inv) = build_kind(&task, &c);
        let end_op = task
            .op_display
            .iter()
            .position(|x| x == crate::constraints::END_ACTION)
            .expect("TRAJ-END grounded");
        let step = |t: f64, a: &str, dur: f64| TimedStep {
            time: t,
            action: a.into(),
            duration: Some(dur),
        };
        // The search-certified schedule whose EMISSION breaks the monitor:
        // slot 2 replays A-END, C-END (¬p, q not yet), then B-START.
        let red = TimedPlan {
            steps: vec![
                step(0.0, "ACTA", 2.0),
                step(0.0, "ACTC", 2.0),
                step(2.0, "ACTB", 1.0),
            ],
            makespan: 3.0,
        };
        assert!(
            !monitor_audit(
                &task,
                &kinds,
                &[],
                end_op,
                None,
                &task.goal_pos,
                &task.goal_num,
                &red
            ),
            "audit must refuse the ends-first inversion that exposes (not (or p q))"
        );
        // The compliant schedule: C starts after B's q exists, so C-END's
        // delete of p lands in a q-true state.
        let green = TimedPlan {
            steps: vec![
                step(0.0, "ACTA", 2.0),
                step(2.0, "ACTB", 1.0),
                step(2.0, "ACTC", 2.0),
            ],
            makespan: 4.0,
        };
        assert!(
            monitor_audit(
                &task,
                &kinds,
                &[],
                end_op,
                None,
                &task.goal_pos,
                &task.goal_num,
                &green
            ),
            "audit must accept the schedule whose emitted order holds the constraint"
        );
    }

    /// The 0.18 Phase 1 pin: same-slot END pairs must emit in the
    /// invariant-respecting order. A mend that internally ends on the same
    /// epoch as its light's end (the 2014 match-cellar shape) must NOT be
    /// pushed past the window by the ε-stagger — the repair orders the end
    /// group by the InvMap relation and the STN compresses the mend's wait
    /// instead. (Zero-slack geometries where durations exactly fill the
    /// window have NO strict ε-separation; there the pass falls back to
    /// the raw schedule — the recorded escape, exercised by the eps-cross
    /// bench fixture, not this test.)
    /// The 0.20 Phase 5 pin (the map-analyzer surgery): a same-slot START
    /// pair where one start's at-start add provides the other's at-start
    /// precondition must emit provider-first, whatever the construction
    /// order. Before the repair the dependent kept its earlier ε-slot and
    /// executed before its provider ever fired — the exact mechanism VAL
    /// rejected on map-analyzer-2014 i17/i18/i20.
    #[test]
    fn same_slot_start_pair_emits_provider_first() {
        let dom = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../benchmarks/bench/eps-provider-domain.pddl"
        ))
        .unwrap();
        let prb = "(define (problem p) (:domain epsprov)
          (:init) (:goal (moved)))";
        let d = crate::parser::parse_domain(&dom).unwrap();
        let p = crate::parser::parse_problem(prb).unwrap();
        let c = compile(&d, &p);
        let task = match crate::ground::ground_stratified(&c.domain, &c.problem, 1) {
            crate::ground::Outcome::Task(t) => t,
            _ => panic!("ground"),
        };
        let (_kinds, _dur, inv) = build_kind(&task, &c);
        // DEPENDENT constructed first: both starts share slot 0.
        let plan = TimedPlan {
            steps: vec![
                TimedStep {
                    time: 0.0,
                    action: "TRAVERSE".into(),
                    duration: Some(2.0),
                },
                TimedStep {
                    time: 0.0,
                    action: "CLEARJUNCTION".into(),
                    duration: Some(3.0),
                },
            ],
            makespan: 3.0,
        };
        let out = epsilon_separate(&task, &inv, plan, false, None);
        let traverse = &out.steps[0];
        let clearjunction = &out.steps[1];
        assert!(
            clearjunction.time < traverse.time,
            "provider start must emit strictly first: clearjunction {} vs traverse {}",
            clearjunction.time,
            traverse.time
        );
    }

    /// The 0.21 Phase 7 pin (the 0.20 negative, closed): a same-slot
    /// reader-START vs deleter-END pair — the map-analyzer i17/i18/i20
    /// residue neither standing repair can reach (0.18 reorders ends among
    /// ends, 0.20 starts among starts). The search certified the reader's
    /// precondition true at decision time by firing its start BEFORE the
    /// deleting end; the ends-before-starts tie-break inverts that, and the
    /// emitted plan executes the reader against a fact already deleted. The
    /// pass must emit the reader's start strictly before the deleting end,
    /// and the result must replay clean under the internal validator.
    #[test]
    fn same_slot_reader_start_emits_before_deleting_end() {
        let dom = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../benchmarks/bench/eps-threat-domain.pddl"
        ))
        .unwrap();
        let prb = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../benchmarks/bench/eps-threat-p01.pddl"
        ))
        .unwrap();
        let d = crate::parser::parse_domain(&dom).unwrap();
        let p = crate::parser::parse_problem(&prb).unwrap();
        let c = compile(&d, &p);
        let task = match crate::ground::ground_stratified(&c.domain, &c.problem, 1) {
            crate::ground::Outcome::Task(t) => t,
            _ => panic!("ground"),
        };
        let (_kinds, _dur, inv) = build_kind(&task, &c);
        // The search-shaped schedule: BUILD's start shares raw slot 1.0
        // with OCCUPY's deleting end.
        let plan = TimedPlan {
            steps: vec![
                TimedStep {
                    time: 0.0,
                    action: "OCCUPY J1".into(),
                    duration: Some(1.0),
                },
                TimedStep {
                    time: 1.0,
                    action: "BUILD J1".into(),
                    duration: Some(2.0),
                },
            ],
            makespan: 3.0,
        };
        let out = epsilon_separate(&task, &inv, plan, false, None);
        let occupy = &out.steps[0];
        let build = &out.steps[1];
        assert!(
            build.time < occupy.time + 1.0,
            "reader start must emit strictly before the deleting end: build {} vs occupy end {}",
            build.time,
            occupy.time + 1.0
        );
        if let Err(e) = validate(&d, &p, &out) {
            panic!("emitted plan must replay clean: {e}");
        }
    }

    /// The i17 geometry proper: the reader must cross a RUN of rigid ends,
    /// not one. A second occupier's unrelated end shares the slot, and every
    /// end is pinned at start+duration with the starts already ε-chained one
    /// slot earlier — so the only schedulable end order is today's. A repair
    /// that lets an unrelated end jump ahead of the reader-blocked EARLIER
    /// end hands the STN an infeasible chain, and the consistency veto ships
    /// the raw zero-spread plan (the exact `[eps] STN inconsistency` line
    /// map-analyzer i17/i18/i20 printed). The pass must pull the reader
    /// ahead of the WHOLE end run and keep the run in its rigid order.
    #[test]
    fn same_slot_reader_start_crosses_rigid_end_run() {
        let dom = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../benchmarks/bench/eps-threat-domain.pddl"
        ))
        .unwrap();
        let prb = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../benchmarks/bench/eps-threat-p02.pddl"
        ))
        .unwrap();
        let d = crate::parser::parse_domain(&dom).unwrap();
        let p = crate::parser::parse_problem(&prb).unwrap();
        let c = compile(&d, &p);
        let task = match crate::ground::ground_stratified(&c.domain, &c.problem, 1) {
            crate::ground::Outcome::Task(t) => t,
            _ => panic!("ground"),
        };
        let (_kinds, _dur, inv) = build_kind(&task, &c);
        // The search-shaped schedule: both occupiers' deleting ends and
        // BUILD's reading start all share raw slot 1.0; the reader's fact
        // is deleted by the FIRST-constructed (rigid-earliest) end.
        let plan = TimedPlan {
            steps: vec![
                TimedStep {
                    time: 0.0,
                    action: "OCCUPY J1".into(),
                    duration: Some(1.0),
                },
                TimedStep {
                    time: 0.0,
                    action: "OCCUPY J2".into(),
                    duration: Some(1.0),
                },
                TimedStep {
                    time: 1.0,
                    action: "BUILD J1".into(),
                    duration: Some(2.0),
                },
            ],
            makespan: 3.0,
        };
        let out = epsilon_separate(&task, &inv, plan, false, None);
        let occupy1 = &out.steps[0];
        let build = &out.steps[2];
        assert!(
            build.time < occupy1.time + 1.0,
            "reader start must emit strictly before the deleting end: build {} vs occupy-j1 end {}",
            build.time,
            occupy1.time + 1.0
        );
        if let Err(e) = validate(&d, &p, &out) {
            panic!("emitted plan must replay clean: {e}");
        }
    }

    #[test]
    fn same_epoch_end_pair_emits_inside_the_window() {
        let dom = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../benchmarks/bench/eps-cross-domain.pddl"
        ))
        .unwrap();
        let prb = "(define (problem p) (:domain epscross)
          (:objects m1 - match f1 - fuse)
          (:init (handfree) (unused m1))
          (:goal (mended f1)))";
        let d = crate::parser::parse_domain(&dom).unwrap();
        let p = crate::parser::parse_problem(prb).unwrap();
        // The temporal pipeline grounds the COMPILED snap domain.
        let c = compile(&d, &p);
        let task = match crate::ground::ground_stratified(&c.domain, &c.problem, 1) {
            crate::ground::Outcome::Task(t) => t,
            _ => panic!("ground"),
        };
        let (_kinds, _dur, inv) = build_kind(&task, &c);
        assert!(!inv.is_empty(), "the mend must carry its invariant");
        // A search-shaped schedule with the mend riding the window end:
        // light [2,7], mend [4.5,7] — same internal end epoch, compressible
        // wait between light-start and mend-start.
        let plan = TimedPlan {
            steps: vec![
                TimedStep {
                    time: 2.0,
                    action: "LIGHT_MATCH M1".into(),
                    duration: Some(5.0),
                },
                TimedStep {
                    time: 4.5,
                    action: "MEND_FUSE F1 M1".into(),
                    duration: Some(2.5),
                },
            ],
            makespan: 7.0,
        };
        let out = epsilon_separate(&task, &inv, plan, false, None);
        let light = &out.steps[0];
        let mend = &out.steps[1];
        assert!(
            mend.time + 2.5 < light.time + 5.0,
            "mend must end strictly inside the light window: mend {}..{} vs light {}..{}",
            mend.time,
            mend.time + 2.5,
            light.time,
            light.time + 5.0
        );
    }

    /// THE ε-CAP FIXTURE (0.23 Phase 3, the sitting's opener): a GENERATED
    /// battery of `steps` independent zero-ary durative actions, all
    /// search-scheduled at t=0 — the cheapest plan whose happening count
    /// (2 per step) walks the pass right up to its size cap. Zero-ary
    /// actions ground 1:1 (the laddertax lesson), so a 1001-action task
    /// parses, grounds and schedules in milliseconds either build profile.
    fn epscap(steps: usize) -> (String, String) {
        let mut preds = String::new();
        let mut acts = String::new();
        let mut goal = String::new();
        for i in 0..steps {
            preds.push_str(&format!(" (g{i})"));
            goal.push_str(&format!(" (g{i})"));
            acts.push_str(&format!(
                "(:durative-action do{i} :parameters () :duration (= ?duration 2) \
                 :condition (and) :effect (and (at end (g{i}))))\n"
            ));
        }
        (
            format!(
                "(define (domain epscap) (:requirements :durative-actions) \
                 (:predicates{preds}) {acts})"
            ),
            format!("(define (problem ec) (:domain epscap) (:init) (:goal (and{goal})))"),
        )
    }

    fn epscap_separated(steps: usize) -> TimedPlan {
        let (dom, prb) = epscap(steps);
        let d = crate::parser::parse_domain(&dom).unwrap();
        let p = crate::parser::parse_problem(&prb).unwrap();
        let c = compile(&d, &p);
        let task = match crate::ground::ground_stratified(&c.domain, &c.problem, 1) {
            crate::ground::Outcome::Task(t) => t,
            _ => panic!("ground"),
        };
        let (_kinds, _dur, inv) = build_kind(&task, &c);
        let plan = TimedPlan {
            steps: (0..steps)
                .map(|i| TimedStep {
                    time: 0.0,
                    action: format!("DO{i}"),
                    duration: Some(2.0),
                })
                .collect(),
            makespan: 2.0,
        };
        epsilon_separate(&task, &inv, plan, false, None)
    }

    /// THE ε-CAP PIN, at-the-cap side (0.23 Phase 3): 1000 steps = 2000
    /// happenings sits exactly AT the cap (`n > 2000` is the overflow
    /// test), and the pass must still separate — every start lands on its
    /// own ε slot. Longer plans arrive with the 60 s temporal tier, and
    /// this boundary is where they either keep VAL-validity or start
    /// shipping raw; both sides are pinned, this one and the two below.
    #[test]
    fn eps_separates_to_the_2000_happening_cap() {
        let out = epscap_separated(1000);
        let mut times: Vec<f64> = out.steps.iter().map(|s| s.time).collect();
        times.sort_by(|a, b| a.partial_cmp(b).unwrap());
        for w in times.windows(2) {
            assert!(
                w[1] - w[0] >= EPS - 1e-9,
                "at the cap every start must hold its own ε slot: gap {} between {} and {}",
                w[1] - w[0],
                w[0],
                w[1]
            );
        }
    }

    /// The overflow side: 1001 steps = 2002 happenings crosses the cap and
    /// the pass ships the plan RAW — byte-identical zero-spread times, the
    /// recorded escape (the old 600 cap shipped elevator tails exactly so,
    /// and VAL rejected them). The loudness of this shipping is pinned by
    /// the child leg below; this test is also that leg's child body.
    #[test]
    fn eps_cap_overflow_ships_the_raw_plan() {
        let out = epscap_separated(1001);
        assert!(
            out.steps.iter().all(|s| s.time == 0.0),
            "above the cap the plan must ship with its raw times untouched"
        );
        assert_eq!(out.makespan, 2.0, "raw makespan must survive the cap exit");
    }

    /// The LOUD pin (the ladder_wall.rs child convention, adapted to a
    /// unit-test binary): a capped exit ships a plan VAL will reject, and
    /// a sweep runner reading a silent stderr books that as an unexplained
    /// VAL-RED — the failure must name itself. The overflow child's stderr
    /// carries the cap line; the at-cap child's must NOT (a warning that
    /// fires on healthy plans is noise, not narration).
    #[test]
    fn eps_cap_overflow_is_loud_and_the_cap_is_quiet() {
        let exe = std::env::current_exe().unwrap();
        let run = |name: &str| {
            let out = std::process::Command::new(&exe)
                .args([
                    "--exact",
                    &format!("temporal::tests::{name}"),
                    "--nocapture",
                ])
                .output()
                .unwrap();
            assert!(out.status.success(), "child {name} failed");
            String::from_utf8_lossy(&out.stderr).into_owned()
        };
        let loud = run("eps_cap_overflow_ships_the_raw_plan");
        assert!(
            loud.contains("exceed the 2000-happening separation cap"),
            "the cap exit must name itself on stderr:\n{loud}"
        );
        let quiet = run("eps_separates_to_the_2000_happening_cap");
        assert!(
            !quiet.contains("separation cap"),
            "an at-cap (separated) plan must not warn:\n{quiet}"
        );
    }

    // ---- TRPG-lite (0.23 Phase 4 probe 2): tables + gate pins ----

    /// Ground a durative pair straight through the snap compiler and hand
    /// back everything the TRPG pins read.
    fn trpg_setup(dom: &str, prb: &str) -> (PackedTask, Vec<Kind>, InvMap, Vec<(f64, usize)>) {
        let d = crate::parser::parse_domain(dom).unwrap();
        let p = crate::parser::parse_problem(prb).unwrap();
        let c = compile(&d, &p);
        let task = match crate::ground::ground_stratified(&c.domain, &c.problem, 1) {
            crate::ground::Outcome::Task(t) => t,
            _ => panic!("trpg fixture must ground"),
        };
        let (kind, _dur, inv) = build_kind(&task, &c);
        let by_display: HashMap<&str, usize> = task
            .op_display
            .iter()
            .enumerate()
            .map(|(i, d)| (d.as_str(), i))
            .collect();
        let til_events: Vec<(f64, usize)> = c
            .til_ops
            .iter()
            .filter_map(|(t, name)| by_display.get(name.as_str()).map(|&oi| (*t, oi)))
            .collect();
        (task, kind, inv, til_events)
    }

    fn op_id(task: &PackedTask, needle: &str) -> usize {
        (0..task.n_ops)
            .find(|&oi| task.op_display[oi] == needle)
            .unwrap_or_else(|| panic!("op {needle} must ground"))
    }

    /// h toward one named goal fact, timed (through `relaxed_helpful`, the
    /// pruned pass's door — the only entry that arms the tables).
    fn h_timed(task: &PackedTask, goal: &[u32]) -> Option<i32> {
        let init = task.initial();
        let mut sc = crate::heuristic::Scratch::new(task);
        crate::heuristic::relaxed_helpful(
            task,
            &mut sc,
            &init.bits,
            &init.fv,
            &init.fdef,
            goal,
            &[],
        )
        .map(|(h, _)| h)
    }

    /// h toward one named goal fact, TIME-BLIND (through `relaxed_to`, the
    /// complete passes' door — never timed, table armed or not).
    fn h_blind(task: &PackedTask, goal: &[u32]) -> Option<i32> {
        let init = task.initial();
        let mut sc = crate::heuristic::Scratch::new(task);
        crate::heuristic::relaxed_to(task, &mut sc, &init.bits, &init.fv, &init.fdef, goal, &[])
    }

    /// The WINDOW fixture (envelope shape, the TMS `(ready ?k)` relation):
    /// FIRE (8) provides (hot) at start and withdraws it at its own end;
    /// BAKE-OK (5) fits the window, BAKE-OVER (15) cannot — in any real
    /// plan, at any firing time. The tables must pin the envelope
    /// providers, and the gate must refuse exactly the overrun: time-blind
    /// h credits both (the RED half, the 110-floor mechanism), the timed
    /// build pays the fit and refuses the overrun (GREEN).
    #[test]
    fn trpg_envelope_window_refuses_the_overrun_and_pays_the_fit() {
        let dom = "(define (domain trpgkiln)
          (:requirements :strips :durative-actions)
          (:predicates (energy) (hot) (done-ok) (done-over))
          (:durative-action fire
            :parameters ()
            :duration (= ?duration 8)
            :condition (over all (energy))
            :effect (and (at start (hot)) (at end (not (hot)))))
          (:durative-action bake-ok
            :parameters ()
            :duration (= ?duration 5)
            :condition (over all (hot))
            :effect (at end (done-ok)))
          (:durative-action bake-over
            :parameters ()
            :duration (= ?duration 15)
            :condition (over all (hot))
            :effect (at end (done-over))))";
        let prb = "(define (problem pk) (:domain trpgkiln)
          (:init (energy)) (:goal (and (done-ok) (done-over))))";
        let (mut task, kind, inv, tils) = trpg_setup(dom, prb);
        let info = trpg_info(&task, &kind, &inv, &tils);

        let fire_start = op_id(&task, "FIRE-START");
        let ok_end = op_id(&task, "BAKE-OK-END");
        let over_end = op_id(&task, "BAKE-OVER-END");
        assert_eq!(info.start_of[ok_end], op_id(&task, "BAKE-OK-START") as u32);
        assert_eq!(info.lag[ok_end], 5.0);
        assert_eq!(info.lag[over_end], 15.0);
        for &e in &[ok_end, over_end] {
            let w = &info.windows[e];
            assert_eq!(w.len(), 1, "one (hot) window on each bake END");
            assert_eq!(w[0].providers, vec![(fire_start as u32, 8.0)]);
            assert!(
                w[0].close.is_infinite(),
                "envelope carries width, not clock"
            );
        }
        // FIRE-END's own (energy) invariant: init-true, no adders, no TIL
        // deleter — no window, the optimistic side.
        assert!(info.windows[op_id(&task, "FIRE-END")].is_empty());

        let done_ok = task.fact_id("(DONE-OK)").expect("fact") as u32;
        let done_over = task.fact_id("(DONE-OVER)").expect("fact") as u32;
        // RED half (time-blind, the shipped heuristic): both bakes credit.
        assert_eq!(
            h_blind(&task, &[done_over]),
            Some(3),
            "blind: fire+start+end"
        );
        // GREEN half: armed, the fit pays and the overrun refuses.
        task.trpg = Some(std::sync::Arc::new(info));
        assert_eq!(h_timed(&task, &[done_ok]), Some(3), "5 fits the 8 window");
        assert_eq!(
            h_timed(&task, &[done_over]),
            None,
            "15 can never fit an 8-wide window — the payout must refuse"
        );
        // The time-blind door stays blind even with the table armed (the
        // complete passes' completeness rests on this).
        assert_eq!(h_blind(&task, &[done_over]), Some(3));
    }

    /// The CHAIN fixture (static shape): A's end (4) enables B (5) whose
    /// over-all (window) is closed by a TIL delete at t=6 — earliest B-END
    /// is 4+5=9, the window is gone at 6, and no plan can delay the TIL.
    /// The time-blind RPG credits B (RED half); the time-stamped one
    /// refuses (GREEN). The solvable twin (close 12) must keep its credit
    /// — the do-no-harm side of the same arithmetic.
    #[test]
    fn trpg_chain_refuses_past_the_static_til_close() {
        let dom = "(define (domain trpgchain)
          (:requirements :strips :durative-actions :timed-initial-literals)
          (:predicates (window) (enabled) (done))
          (:durative-action acta
            :parameters ()
            :duration (= ?duration 4)
            :effect (at end (enabled)))
          (:durative-action actb
            :parameters ()
            :duration (= ?duration 5)
            :condition (and (at start (enabled)) (over all (window)))
            :effect (at end (done))))";
        let prb_at = |t: u32| {
            format!(
                "(define (problem pc) (:domain trpgchain)
                  (:init (window) (at {t} (not (window))))
                  (:goal (done)))"
            )
        };
        let (mut task, kind, inv, tils) = trpg_setup(dom, &prb_at(6));
        let info = trpg_info(&task, &kind, &inv, &tils);
        let b_end = op_id(&task, "ACTB-END");
        let w = &info.windows[b_end];
        assert_eq!(w.len(), 1, "one (window) window on B's END");
        assert!(w[0].providers.is_empty(), "TIL-closed: static");
        assert_eq!(w[0].close, 6.0, "first delete is final — no adders");
        let done = task.fact_id("(DONE)").expect("fact") as u32;
        assert_eq!(
            h_blind(&task, &[done]),
            Some(4),
            "RED: the blind RPG credits B"
        );
        task.trpg = Some(std::sync::Arc::new(info));
        assert_eq!(
            h_timed(&task, &[done]),
            None,
            "GREEN: earliest B-END is 9, the window died at 6"
        );

        // The solvable twin: close 12 clears 9 — armed h must equal blind h.
        let (mut twin, kind, inv, tils) = trpg_setup(dom, &prb_at(12));
        twin.trpg = Some(std::sync::Arc::new(trpg_info(&twin, &kind, &inv, &tils)));
        let done = twin.fact_id("(DONE)").expect("fact") as u32;
        assert_eq!(h_timed(&twin, &[done]), Some(4), "9 fits a 12 close");
    }
}
