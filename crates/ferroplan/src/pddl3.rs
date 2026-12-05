//! PDDL3.0 soft-goal preferences + metric optimization (phase 1).
//!
//! Compilation (Keyder & Geffner, "Soft goals can be compiled away", JAIR 2009):
//! each `(preference p phi)` in the goal becomes a 0-ary fact `collected_p`, a
//! `collect_p` action (precond `phi`, effect `collected_p`, cost 0), and a
//! `forgo_p` action (effect `collected_p` + `(increase (total-cost) w_p)`).
//! `collected_p` is added to the HARD goal, so minimizing `total-cost` minimizes
//! the weighted preference violation (plus any existing action costs).
//!
//! `w_p` is the coefficient of `(is-violated p)` in the `:metric`; preferences not
//! referenced by the metric get weight 0 (free to forgo); with no metric at all,
//! weight 1 (minimize count of violated preferences).
//!
//! Optimization is ANYTIME branch-and-bound over `total-cost` via
//! `crate::solve_subgoal_bounded` (sound because action costs are monotone).
//! Scope: metrics linear in `(is-violated …)`, `(total-cost)`, and any other
//! MONOTONE numeric fluent term (e.g. rovers' `(sum-traverse-cost)`), which
//! `compile()` folds into `total-cost` so the single-cost B&B optimizes the FULL
//! metric. Non-monotone / under-forall / divided terms are flagged, not optimized.

use std::collections::{HashMap, HashSet};

use crate::packed::PackedTask;
use crate::search::{plan, solve_subgoal_bounded, ClosureCost, PrefPhi, SatGuidance, SearchCfg};
use crate::types::{
    Action, AssignOp, Domain, Effect, Expr, Formula, MetricDir, NExpr, NumPre, Problem, Sym, Term,
};

pub const COST: &str = "TOTAL-COST";
pub const COST_DISP: &str = "(TOTAL-COST)";

/// Does this problem use PDDL3 soft goals or a metric?
pub fn is_pddl3(problem: &Problem) -> bool {
    problem.metric.is_some() || goal_has_pref(&problem.goal)
}

pub(crate) fn goal_has_pref(f: &Formula) -> bool {
    match f {
        Formula::Pref(_, _) => true,
        Formula::And(v) | Formula::Or(v) => v.iter().any(goal_has_pref),
        Formula::Not(a) => goal_has_pref(a),
        Formula::Forall(_, a) | Formula::Exists(_, a) => goal_has_pref(a),
        _ => false,
    }
}

/// The preference-tier goal transform (0.25 Phase 2, the temporal
/// tiers' goal half — shares the constraint mapper's counter): a KEPT
/// `(preference name φ)` becomes φ itself, a HARD conjunct the quality
/// chase must achieve; a dropped one becomes `true` — exactly what
/// grounding already does with a positive `Formula::Pref`, made
/// explicit so probe pairs are self-describing.
pub(crate) fn map_goal_prefs(
    f: &Formula,
    ctr: &mut usize,
    keep: &mut dyn FnMut(usize) -> bool,
) -> Formula {
    match f {
        Formula::Pref(_, body) => {
            let i = *ctr;
            *ctr += 1;
            if keep(i) {
                (**body).clone()
            } else {
                Formula::True
            }
        }
        Formula::And(v) => Formula::And(v.iter().map(|x| map_goal_prefs(x, ctr, keep)).collect()),
        Formula::Or(v) => Formula::Or(v.iter().map(|x| map_goal_prefs(x, ctr, keep)).collect()),
        Formula::Not(a) => Formula::Not(Box::new(map_goal_prefs(a, ctr, keep))),
        Formula::Forall(vars, a) => {
            Formula::Forall(vars.clone(), Box::new(map_goal_prefs(a, ctr, keep)))
        }
        Formula::Exists(vars, a) => {
            Formula::Exists(vars.clone(), Box::new(map_goal_prefs(a, ctr, keep)))
        }
        other => other.clone(),
    }
}

fn expr_has_is_violated(e: &crate::types::Expr) -> bool {
    use crate::types::Expr::*;
    match e {
        Fluent(name, _) => name.eq_ignore_ascii_case("is-violated"),
        Add(a, b) | Sub(a, b) | Mul(a, b) | Div(a, b) => {
            expr_has_is_violated(a) || expr_has_is_violated(b)
        }
        Neg(a) => expr_has_is_violated(a),
        Num(_) => false,
    }
}

/// True iff the problem has genuine PDDL3 *preferences* (goal preferences or an
/// `is-violated` metric) — as opposed to a plain numeric `:metric`. Used to route
/// `Mode::Auto`: preferences -> PDDL3 mode, otherwise classic FF.
pub fn has_preferences(problem: &Problem) -> bool {
    goal_has_pref(&problem.goal)
        || problem
            .metric
            .as_ref()
            .is_some_and(|(_, e)| expr_has_is_violated(e))
}

/// The 0.4.1 blanket rejection message for PDDL3 `(:constraints ...)`.
///
/// Since 0.7 the hard untimed operators are ENFORCED (compiled by
/// [`crate::constraints::gate`] into monitor automata), so this blanket is no
/// longer the default: it survives only behind the `FF_CONSTRAINTS_REJECT=1`
/// hatch, which restores the 0.4.1 reject-everything behavior at every gate.
/// Returns the rejection message when trajectory constraints are present, or
/// `None` when there are none to reject.
///
/// This is distinct from goal `(preference ...)` SOFT goals (handled by the PDDL3
/// metric path): those live in the goal formula, not in `.constraints`, and are
/// unaffected.
pub(crate) fn unsupported_constraints(domain: &Domain, problem: &Problem) -> Option<String> {
    if domain.constraints.is_empty() && problem.constraints.is_empty() {
        return None;
    }
    Some(
        "PDDL3 trajectory constraints (:constraints — always / sometime / \
         at-most-once / sometime-after / sometime-before / within / hold-during / \
         hold-after) are parsed but not yet enforced; ferroplan cannot honor them \
         and will not silently ignore them. Remove the (:constraints ...) block, or \
         model the requirement as hard goals or PDDL3 goal preferences."
            .to_string(),
    )
}

// ---- formula substitution + quantifier combos (for forall-preferences) ----

pub(crate) fn subst_term(t: &Term, b: &HashMap<Sym, Sym>) -> Term {
    match t {
        Term::Var(v) => b
            .get(v)
            .map(|o| Term::Const(o.clone()))
            .unwrap_or_else(|| t.clone()),
        Term::Const(_) => t.clone(),
    }
}
pub(crate) fn subst_expr(e: &Expr, b: &HashMap<Sym, Sym>) -> Expr {
    match e {
        Expr::Num(n) => Expr::Num(*n),
        Expr::Fluent(f, a) => Expr::Fluent(f.clone(), a.iter().map(|t| subst_term(t, b)).collect()),
        Expr::Add(x, y) => Expr::Add(Box::new(subst_expr(x, b)), Box::new(subst_expr(y, b))),
        Expr::Sub(x, y) => Expr::Sub(Box::new(subst_expr(x, b)), Box::new(subst_expr(y, b))),
        Expr::Mul(x, y) => Expr::Mul(Box::new(subst_expr(x, b)), Box::new(subst_expr(y, b))),
        Expr::Div(x, y) => Expr::Div(Box::new(subst_expr(x, b)), Box::new(subst_expr(y, b))),
        Expr::Neg(x) => Expr::Neg(Box::new(subst_expr(x, b))),
    }
}
pub(crate) fn subst_formula(f: &Formula, b: &HashMap<Sym, Sym>) -> Formula {
    match f {
        Formula::And(v) => Formula::And(v.iter().map(|x| subst_formula(x, b)).collect()),
        Formula::Or(v) => Formula::Or(v.iter().map(|x| subst_formula(x, b)).collect()),
        Formula::Not(a) => Formula::Not(Box::new(subst_formula(a, b))),
        Formula::Atom(p, a) => {
            Formula::Atom(p.clone(), a.iter().map(|t| subst_term(t, b)).collect())
        }
        Formula::Comp(op, l, r) => Formula::Comp(*op, subst_expr(l, b), subst_expr(r, b)),
        Formula::Eq(x, y) => Formula::Eq(subst_term(x, b), subst_term(y, b)),
        Formula::Pref(n, inner) => Formula::Pref(n.clone(), Box::new(subst_formula(inner, b))),
        // inner quantifier may shadow an outer var: don't substitute its own vars
        Formula::Forall(vars, inner) | Formula::Exists(vars, inner) => {
            let mut b2 = b.clone();
            for (v, _) in vars {
                b2.remove(v);
            }
            let inner = Box::new(subst_formula(inner, &b2));
            if matches!(f, Formula::Forall(..)) {
                Formula::Forall(vars.clone(), inner)
            } else {
                Formula::Exists(vars.clone(), inner)
            }
        }
        Formula::True => Formula::True,
        Formula::False => Formula::False,
    }
}
pub(crate) fn combos(vars: &[(Sym, Sym)], objs: &HashMap<Sym, Vec<Sym>>) -> Vec<HashMap<Sym, Sym>> {
    let mut acc = vec![HashMap::new()];
    for (v, ty) in vars {
        let dom: &[Sym] = objs.get(ty).map(|x| x.as_slice()).unwrap_or(&[]);
        let mut next = Vec::new();
        for a in &acc {
            for o in dom {
                let mut m = a.clone();
                m.insert(v.clone(), o.clone());
                next.push(m);
            }
        }
        acc = next;
    }
    acc
}
fn contains_pref(f: &Formula) -> bool {
    match f {
        Formula::Pref(_, _) => true,
        Formula::And(v) | Formula::Or(v) => v.iter().any(contains_pref),
        Formula::Not(a) | Formula::Forall(_, a) | Formula::Exists(_, a) => contains_pref(a),
        _ => false,
    }
}

/// Pull soft `(preference name phi)` conjuncts out of an action precondition,
/// returning the hard precondition and the list of (name, phi) precond prefs.
fn extract_precond_prefs(f: &Formula, ctr: &mut usize) -> (Formula, Vec<(String, Formula)>) {
    match f {
        Formula::And(v) => {
            let mut hard = Vec::new();
            let mut prefs = Vec::new();
            for x in v {
                let (h, mut ps) = extract_precond_prefs(x, ctr);
                prefs.append(&mut ps);
                if !matches!(h, Formula::True) {
                    hard.push(h);
                }
            }
            (Formula::And(hard), prefs)
        }
        Formula::Pref(name, inner) => {
            let n = name.clone().unwrap_or_else(|| {
                let s = format!("PCPREF{}", *ctr);
                *ctr += 1;
                s
            });
            (Formula::True, vec![(n, (**inner).clone())])
        }
        other => (other.clone(), Vec::new()),
    }
}

/// Split a goal into hard conjuncts and (name, formula) preferences. A
/// `(forall (vars) ... preference ...)` is expanded into one preference INSTANCE
/// per object binding, all sharing the preference name (so `(is-violated name)`
/// counts violated instances — the PDDL3 semantics).
fn split_goal(
    g: &Formula,
    hard: &mut Vec<Formula>,
    prefs: &mut Vec<(String, Formula)>,
    ctr: &mut usize,
    objs: &HashMap<Sym, Vec<Sym>>,
) {
    match g {
        Formula::And(v) => v.iter().for_each(|f| split_goal(f, hard, prefs, ctr, objs)),
        Formula::Forall(vars, inner) if contains_pref(inner) => {
            for b in combos(vars, objs) {
                split_goal(&subst_formula(inner, &b), hard, prefs, ctr, objs);
            }
        }
        Formula::Pref(name, inner) => {
            let n = name.clone().unwrap_or_else(|| {
                let s = format!("PREF{}", *ctr);
                *ctr += 1;
                s
            });
            prefs.push((n, (**inner).clone()));
        }
        Formula::True => {}
        other => hard.push(other.clone()),
    }
}

/// Accumulate metric weights: `is-violated p` -> w[p], `total-cost` coeff,
/// `others[f]` += coeff for any other 0-ary numeric fluent `(f)` (e.g.
/// `(sum-traverse-cost)`), `konst` += the affine constant term (scaled), and
/// `other` for genuinely unsupported shapes (n-ary metric fluents, division,
/// non-constant products).
#[allow(clippy::too_many_arguments)]
fn extract(
    e: &Expr,
    scale: f64,
    w: &mut HashMap<String, f64>,
    tc: &mut f64,
    others: &mut HashMap<String, f64>,
    konst: &mut f64,
    other: &mut bool,
) {
    match e {
        Expr::Num(n) => *konst += scale * n,
        Expr::Fluent(name, args) => {
            if name == "IS-VIOLATED" {
                if let Some(Term::Const(p)) = args.first() {
                    *w.entry(p.clone()).or_insert(0.0) += scale;
                }
            } else if name == COST {
                *tc += scale;
            } else if args.is_empty() {
                *others.entry(name.clone()).or_insert(0.0) += scale;
            } else {
                *other = true;
            }
        }
        Expr::Add(a, b) => {
            extract(a, scale, w, tc, others, konst, other);
            extract(b, scale, w, tc, others, konst, other);
        }
        Expr::Sub(a, b) => {
            extract(a, scale, w, tc, others, konst, other);
            extract(b, -scale, w, tc, others, konst, other);
        }
        Expr::Neg(a) => extract(a, -scale, w, tc, others, konst, other),
        Expr::Mul(a, b) => match (&**a, &**b) {
            (Expr::Num(c), _) => extract(b, scale * c, w, tc, others, konst, other),
            (_, Expr::Num(c)) => extract(a, scale * c, w, tc, others, konst, other),
            _ => *other = true,
        },
        Expr::Div(_, _) => *other = true,
    }
}

/// `Some(constant)` iff the metric is a MINIMISED weighted sum of
/// `(is-violated p)` terms plus a constant -- the one shape whose value the
/// replay verifier ([`crate::verify`]) computes whole. It does not see
/// `total-cost`, `(sum-traverse-cost)` or any other fluent term, and a wrong
/// metric is worse than none.
pub fn pure_violation_metric(problem: &Problem) -> Option<f64> {
    let (dir, e) = problem.metric.as_ref()?;
    if matches!(dir, MetricDir::Maximize) {
        return None;
    }
    let (mut w, mut tc, mut others, mut konst, mut other) =
        (HashMap::new(), 0.0, HashMap::new(), 0.0, false);
    extract(e, 1.0, &mut w, &mut tc, &mut others, &mut konst, &mut other);
    (!other && tc == 0.0 && others.is_empty()).then_some(konst)
}

/// Would [`polish`] have anything to do on this pair? Cheap, and asked BEFORE
/// the optimizer runs so the optimizer can be handed a wall that leaves the
/// polish its share (`FF_PREF_POLISH_FRAC`): on pathways-preferences-simple
/// the optimizer ran to the report reserve every time and the polish, called
/// after it, found half a second and did nothing.
pub fn polish_applies(domain: &Domain, problem: &Problem) -> bool {
    std::env::var("FF_NO_PREF_POLISH").is_err()
        && pure_violation_metric(problem).is_some()
        && !domain.actions.iter().any(|a| goal_has_pref(&a.precond))
        && (goal_has_pref(&problem.goal)
            || crate::constraints::has_soft_constraints(domain, problem))
}

/// Can the polish's FAST path express at least one goal-preference body of
/// this pair -- a conjunction of atoms and comparisons, or an `or` of such?
/// The share of the optimizer's wall is taken only when it can (and the seed
/// task is plain): on storage-preferences-simple every body is an `exists`,
/// so each candidate took the per-candidate grounding, gained nothing, and
/// the optimizer had lost 40 % of the wall that found its better plans
/// (seven storage cells and trucks i13's optimum, lanes-1004/lane1s).
pub fn polish_fast_expressible(domain: &Domain, problem: &Problem) -> bool {
    fn flat(f: &Formula) -> bool {
        match f {
            Formula::Atom(..) | Formula::Comp(..) | Formula::True => true,
            Formula::And(v) => v.iter().all(flat),
            _ => false,
        }
    }
    fn expressible(f: &Formula) -> bool {
        match f {
            Formula::Or(v) => v.iter().any(flat),
            other => flat(other),
        }
    }
    // MOST of them, not one: storage-simple i17 has 161 violated candidates
    // of which a handful are flat, and the first polish spent its whole
    // slice on the slow path for the rest (half1s).
    let objs = crate::ground::objects_by_type(domain, problem);
    let prefs = preferences(&problem.goal, &objs);
    let n = prefs.len();
    n > 0 && prefs.iter().filter(|(_, phi)| expressible(phi)).count() * 2 >= n
}

/// THE POLISH FIRST (0.29 Lane 1, the third shape). The share taken from
/// the optimizer AFTER it ran cost storage its plans and trucks i13 its
/// optimum, and holding the seed task through the compiled task's 5-6 GB
/// grounding cost storage i18 its row (`mem-cap`) and i19/i20 their pricing
/// (lanes-1004/gate1s). So the polish runs on incumbent zero BEFORE the
/// compiled task is grounded -- on the seed's own plain task, under
/// `polish_frac` of the wall, zero groundings -- and its plan is the SEED
/// the optimizer starts from with its whole wall; the seed task is dropped
/// before the grounding. `None` when nothing applies or nothing was gained;
/// `Some(names, metric)` is the polished plan in the hard task's display
/// names and its replay-priced metric.
pub fn polish_first(
    domain: &Domain,
    problem: &Problem,
    seed_names: &[String],
    seed: &SeedTask,
    threads: usize,
    cfg: SearchCfg,
) -> Option<(Vec<String>, f64)> {
    if !polish_applies(domain, problem) || !seed_is_plain(&seed.task) {
        return None;
    }
    if !polish_fast_expressible(domain, problem) {
        return None;
    }
    let incumbent: Vec<(String, Vec<String>)> = seed_names
        .iter()
        .map(|n| {
            let mut it = n.split_whitespace();
            (
                it.next().unwrap_or("").to_string(),
                it.map(str::to_string).collect(),
            )
        })
        .collect();
    // The slice is the cost: at `polish_frac` (0.4) of the wall before the
    // compiled grounding, storage's 5-6 GB grounding no longer fit (i16-i20
    // unpriced) and trucks' optimizer lost its optima (first1s). So the
    // first polish takes HALF the share (`FF_PREF_POLISH_FIRST_FRAC`, 0.2)
    // -- its attempts are cheap, zero groundings -- and is skipped outright
    // where the seed task itself was slow to ground (over a tenth of the
    // wall left), the sign that the compiled task will be dearer still.
    let rem = crate::search::wall_remaining_secs();
    if rem.is_some_and(|r| seed.ground_secs > 0.1 * r) {
        return None;
    }
    // The compiled task's cost, seen coming: where the SEED's grounding
    // already peaked past a quarter of the declared memory budget -- storage
    // i16 at 5.45 GB of 6, storage-qualitative i18 at 4.22 (the preference
    // expansion at grounding; trucks and openstacks sit under 0.1 GB) -- the
    // compiled grounding is the row's whole wall and the first polish's
    // slice is what left storage i16-i20 unpriced (latch1s). No budget
    // declared, no skip.
    if let (Some(peak), Some(budget)) = (
        crate::mem::peak_resident_bytes(),
        crate::mem::declared_budget_bytes(),
    ) {
        if peak > budget / 4 {
            return None;
        }
    }
    let first_frac = crate::search::wall_frac_env("FF_PREF_POLISH_FIRST_FRAC", 0.5 * polish_frac());
    let _slice = rem
        .map(|rem| rem * (1.0 - first_frac))
        .and_then(crate::search::tighten_deadline);
    // Anytime (0.30 Lane 1b): the pass again from its own improvement
    // while the share lasts; a further pass is worth twice the seed's
    // grounding, as one attempt is.
    let p = polish_rounds(
        domain,
        problem,
        &incumbent,
        threads,
        cfg,
        Some(seed),
        (2.0 * seed.ground_secs).max(1.0),
    );
    // A memory trip inside the polish is the polish's: it latched the scope
    // (sticky, for a chase's sake) and the compiled grounding that follows
    // then bailed at entry -- storage i17-i20 came back unpriced for exactly
    // this (half1s). The slice's scope is closed; start the grounding clean.
    crate::mem::clear_latch();
    let p = p?;
    let names = p
        .steps
        .iter()
        .map(|(h, a)| {
            if a.is_empty() {
                h.clone()
            } else {
                format!("{h} {}", a.join(" "))
            }
        })
        .collect();
    Some((names, p.metric))
}

/// The share of the wall left to the polish when it applies (default 0.4).
pub fn polish_frac() -> f64 {
    crate::search::wall_frac_env("FF_PREF_POLISH_FRAC", 0.4)
}

/// THE ANYTIME POLISH (0.30 Lane 1b): the pass over the held preferences,
/// run again from the plan it improved while the share has wall left and
/// the last pass gained something, at most `FF_PREF_POLISH_ROUNDS` (4)
/// times. One pass tries each held preference once, in order, each under a
/// slice of what is left; a candidate capped by its slice in the first
/// pass has a longer slice in the second (fewer candidates share the
/// rest), and the preferences accepted earlier ride along as held goals.
/// `floor_secs` is the least wall a further pass is worth starting with
/// (the caller's: twice the grounding, or `polish_min_share`). Gains
/// accumulate across rounds; the metric is the last round's.
pub fn polish_rounds(
    domain: &Domain,
    problem: &Problem,
    incumbent: &[(String, Vec<String>)],
    threads: usize,
    cfg: SearchCfg,
    seed: Option<&SeedTask>,
    floor_secs: f64,
) -> Option<Polished> {
    let max_rounds = std::env::var("FF_PREF_POLISH_ROUNDS")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|&n| n >= 1)
        .unwrap_or(4);
    let dbg = std::env::var("FF_WALL_DEBUG").is_ok() || std::env::var("FF_RES_DEBUG").is_ok();
    let mut best: Option<Polished> = None;
    let mut current: Vec<(String, Vec<String>)> = incumbent.to_vec();
    for round in 0..max_rounds {
        if round > 0 {
            if let Some(rem) = crate::search::wall_remaining_secs() {
                if rem < floor_secs {
                    if dbg {
                        eprintln!(
                            "[polish] round {}: not started, {rem:.2} s left under the {floor_secs:.2} s floor",
                            round + 1
                        );
                    }
                    break;
                }
            }
        }
        let Some(p) = polish(domain, problem, &current, threads, cfg, seed) else {
            // `polish` is monotone: on a plan it has polished it finds
            // nothing more and says so with `None`.
            if dbg {
                eprintln!("[polish] round {}: nothing more gained", round + 1);
            }
            break;
        };
        if p.gained.is_empty() || best.as_ref().is_some_and(|b| p.metric >= b.metric) {
            if dbg {
                eprintln!("[polish] round {}: nothing more gained", round + 1);
            }
            break;
        }
        if dbg {
            eprintln!(
                "[polish] round {}: {} gained, metric {}; {:?} s left",
                round + 1,
                p.gained.len(),
                p.metric,
                crate::search::wall_remaining_secs()
            );
        }
        current = p.steps.clone();
        best = Some(match best.take() {
            Some(mut b) => {
                b.steps = p.steps;
                b.metric = p.metric;
                b.gained.extend(p.gained);
                b
            }
            None => p,
        });
    }
    best
}

/// What the polish hands back: the plan, its TRUE metric (by replay over the
/// original pair, constant included), and the preferences it added.
#[derive(Debug, Clone, PartialEq)]
pub struct Polished {
    pub steps: Vec<(String, Vec<String>)>,
    pub metric: f64,
    pub gained: Vec<String>,
}

/// How many STEPS a unit of preference weight is worth in the candidate
/// search's key: a held preference of weight 1 costs the plan as much as
/// this many extra actions. Large, so the search breaks a held preference
/// only when the candidate cannot be had otherwise.
pub const POLISH_PENALTY_STEPS: f64 = 50.0;

/// The evaluation cap of ONE polish attempt (`FF_PREF_POLISH_EVALS`). A
/// preference the classical ladder cannot reach in this many evaluations
/// from a fresh start is not one a local step was going to find.
pub const POLISH_EVALS: usize = 20_000;

/// [`polish`] only when the wall left can hold an attempt. An attempt grounds
/// the ORIGINAL task, and `ground_secs` -- what the caller's compiled task
/// cost to ground, parse included -- is the proxy for that. Under twice it
/// the polish is not started: on pathways-simple/16 the baseline pricing
/// alone took 8.5 s of a 15 s window and the attempts had nothing left.
pub fn polish_if_affordable(
    domain: &Domain,
    problem: &Problem,
    incumbent: &[(String, Vec<String>)],
    threads: usize,
    cfg: SearchCfg,
    ground_secs: f64,
    seed: Option<&SeedTask>,
) -> Option<Polished> {
    let need = polish_min_share(ground_secs, seed);
    if let Some(rem) = crate::search::wall_remaining_secs() {
        if rem < need {
            if std::env::var("FF_WALL_DEBUG").is_ok() || std::env::var("FF_RES_DEBUG").is_ok() {
                eprintln!(
                    "[polish] not started: {rem:.2} s left, under the {need:.2} s it needs \
                     (the task grounded in {ground_secs:.2} s)"
                );
            }
            return None;
        }
    }
    // Anytime (0.30 Lane 1b): the pass again while the wall lasts; a
    // further pass is worth what the first one needed.
    polish_rounds(domain, problem, incumbent, threads, cfg, seed, need)
}

/// The hard-goal seed's grounded task, kept for the polish (0.29 Lane 1):
/// the route grounds it first for incumbent zero, and when it is a PLAIN
/// grounding of the pair -- no monitor block, no END action -- it is also
/// the task the polish searches candidates on and prices them against, so
/// the polish grounds nothing at all.
pub struct SeedTask {
    pub task: PackedTask,
    /// What grounding it cost, parse included -- the floor of an attempt
    /// when the task cannot be reused.
    pub ground_secs: f64,
}

/// Is this seed task a plain grounding the polish can reuse? A hard
/// trajectory constraint compiles its goal into a forced END action and
/// marks the monitored ops; neither survives a goal swap.
pub fn seed_is_plain(t: &PackedTask) -> bool {
    !t.monitored.iter().any(|&m| m)
        && !t
            .op_display
            .iter()
            .any(|d| d.split_whitespace().next() == Some(crate::constraints::END_ACTION))
}

/// The least wall a polish is worth starting on: one attempt's floor when
/// the seed task is in hand, twice the compiled task's grounding otherwise
/// (an attempt then grounds the original task).
pub fn polish_min_share(ground_secs: f64, seed: Option<&SeedTask>) -> f64 {
    match seed {
        Some(s) if seed_is_plain(&s.task) => 1.0,
        _ => 2.0 * ground_secs,
    }
}

/// A goal conjunct the grounder's DNF takes at width one: a literal, a
/// numeric comparison, an equality, a universal over those, or an `and` of
/// them. Anything disjunctive multiplies the goal DNF (see [`polish`]).
fn dnf_flat(f: &Formula) -> bool {
    match f {
        Formula::Atom(..) | Formula::Comp(..) | Formula::Eq(..) | Formula::True => true,
        Formula::Not(a) => matches!(**a, Formula::Atom(..) | Formula::Eq(..) | Formula::Comp(..)),
        Formula::And(v) => v.iter().all(dnf_flat),
        Formula::Forall(_, a) => dnf_flat(a),
        _ => false,
    }
}

/// THE PREFERENCE OPTIMIZER'S FIRST IMPROVING STEP (0.29 Lane 1). From an
/// incumbent that solves the hard goals, take the preferences it violates,
/// heaviest first, and for each one plan the hard goals AND everything the
/// incumbent already satisfies AND that preference as one hard goal, with
/// the classical ladder under a bounded budget; validate and price the
/// candidate by replay over the ORIGINAL pair, keep it iff the metric fell,
/// and go on until the wall's reserve. Monotone by construction: the
/// incumbent is the floor, and a candidate that breaks a satisfied
/// preference or a hard trajectory constraint prices worse and is dropped.
///
/// The shape it exists for: 0.28.0 ended every simple/qualitative solve
/// "search bound hit; best-found", and on trucks, tpp and pathways what it
/// had found was mostly the incumbent it started from -- the seed was a
/// floor and the floor was the ceiling -- while the empty plan on a problem
/// with no hard goal (76 of 569 solves) is a floor of exactly nothing.
/// SGPlan5's own architecture is this loop.
///
/// What it does NOT touch, and says so by returning `None`: a metric with a
/// term the replay cannot price (`total-cost`, rovers' numeric term); a
/// domain with precondition preferences (violated per application -- an
/// appended plan could add violations the replay does not count); an
/// incumbent that does not replay. `FF_NO_PREF_POLISH=1` is the hatch.
/// How many times the polish grounded a task, for the fixture that pins
/// "one grounding per polish" (0.29 Lane 1): the hard-goal task once, the
/// verifier's context once, and a per-candidate grounding only on the
/// fallback path (a body the fast path cannot express as goal facts).
pub static POLISH_GROUNDINGS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// A candidate body as goal facts over an already-grounded task (0.29 Lane
/// 1, the one-grounding polish): `Some(true)` with `pos`/`num` filled, `Some
/// (false)` when an atom of it is unreachable (the grounder dropped it and the
/// init does not hold it -- no plan can satisfy it), `None` when the shape is
/// not a flat conjunction the goal can carry (an `or`, an `exists`, a negated
/// literal), which is the per-candidate grounding's job.
fn goal_of(
    task: &PackedTask,
    init: &HashSet<String>,
    f: &Formula,
    pos: &mut Vec<u32>,
    num: &mut Vec<NumPre>,
) -> Option<bool> {
    fn term(t: &Term) -> Option<&str> {
        match t {
            Term::Const(c) => Some(c.as_str()),
            Term::Var(_) => None,
        }
    }
    fn disp(p: &str, args: &[Term]) -> Option<String> {
        let a: Vec<&str> = args.iter().map(term).collect::<Option<_>>()?;
        Some(if a.is_empty() {
            format!("({p})")
        } else {
            format!("({p} {})", a.join(" "))
        })
    }
    fn nexpr(task: &PackedTask, e: &Expr) -> Option<NExpr> {
        Some(match e {
            Expr::Num(n) => NExpr::Num(*n),
            Expr::Fluent(f, args) => {
                let d = disp(f, args)?;
                match task.fluent_id(&d) {
                    Some(id) => NExpr::Fluent(id as u32),
                    None => NExpr::Num(task.static_fluent(&d)?),
                }
            }
            Expr::Add(a, b) => NExpr::Add(Box::new(nexpr(task, a)?), Box::new(nexpr(task, b)?)),
            Expr::Sub(a, b) => NExpr::Sub(Box::new(nexpr(task, a)?), Box::new(nexpr(task, b)?)),
            Expr::Mul(a, b) => NExpr::Mul(Box::new(nexpr(task, a)?), Box::new(nexpr(task, b)?)),
            Expr::Div(a, b) => NExpr::Div(Box::new(nexpr(task, a)?), Box::new(nexpr(task, b)?)),
            Expr::Neg(a) => NExpr::Neg(Box::new(nexpr(task, a)?)),
        })
    }
    match f {
        Formula::True => Some(true),
        Formula::And(v) => {
            for x in v {
                if !goal_of(task, init, x, pos, num)? {
                    return Some(false);
                }
            }
            Some(true)
        }
        Formula::Atom(p, args) => {
            let d = disp(p, args)?;
            match task.fact_id(&d) {
                Some(id) => {
                    let id = id as u32;
                    if !pos.contains(&id) {
                        pos.push(id);
                    }
                    Some(true)
                }
                None => Some(init.contains(&d)),
            }
        }
        Formula::Comp(op, l, r) => {
            num.push(NumPre {
                op: *op,
                lhs: nexpr(task, l)?,
                rhs: nexpr(task, r)?,
            });
            Some(true)
        }
        _ => None,
    }
}

/// The atoms a held body of the shape `(not atom)` / `(and (not atom) ...)`
/// keeps FALSE: the candidate search forbids their achievers, so a plan for
/// one more preference cannot buy it by breaking these (pathways: 22 of 42
/// preferences are `(not (chosen ...))`, held by the empty plan, and every
/// candidate that chose a reaction broke several of them and priced worse).
/// `None` for any other shape (positives are goals, `or`s are guarded by the
/// pricing).
fn kept_false_atoms(f: &Formula, out: &mut Vec<String>) -> Option<()> {
    fn disp(p: &str, args: &[Term]) -> Option<String> {
        let a: Vec<&str> = args
            .iter()
            .map(|t| match t {
                Term::Const(c) => Some(c.as_str()),
                Term::Var(_) => None,
            })
            .collect::<Option<_>>()?;
        Some(if a.is_empty() {
            format!("({p})")
        } else {
            format!("({p} {})", a.join(" "))
        })
    }
    match f {
        Formula::Not(inner) => match &**inner {
            Formula::Atom(p, args) => {
                out.push(disp(p, args)?);
                Some(())
            }
            _ => None,
        },
        Formula::And(v) => {
            for x in v {
                match x {
                    Formula::Not(_) => kept_false_atoms(x, out)?,
                    Formula::Atom(..) | Formula::True => {}
                    _ => return None,
                }
            }
            Some(())
        }
        _ => None,
    }
}

pub fn polish(
    domain: &Domain,
    problem: &Problem,
    incumbent: &[(String, Vec<String>)],
    threads: usize,
    cfg: SearchCfg,
    seed: Option<&SeedTask>,
) -> Option<Polished> {
    let reuse: Option<&PackedTask> = seed.map(|s| &s.task).filter(|t| seed_is_plain(t));
    let dbg = std::env::var("FF_WALL_DEBUG").is_ok() || std::env::var("FF_RES_DEBUG").is_ok();
    if !polish_applies(domain, problem) {
        if dbg {
            eprintln!("[polish] not applicable (hatch, metric shape, or precondition preferences)");
        }
        return None;
    }
    let konst = pure_violation_metric(problem)?;
    if dbg {
        eprintln!(
            "[polish] start: {:?} s of wall left",
            crate::search::wall_remaining_secs()
        );
    }
    let objs = crate::ground::objects_by_type(domain, problem);
    let mut hard: Vec<Formula> = Vec::new();
    let mut goal_prefs: Vec<(String, Formula)> = Vec::new();
    let mut ctr = 0;
    split_goal(&problem.goal, &mut hard, &mut goal_prefs, &mut ctr, &objs);
    let dbg = std::env::var("FF_WALL_DEBUG").is_ok() || std::env::var("FF_RES_DEBUG").is_ok();
    let exp = match crate::constraints::expand(domain, problem) {
        Ok(e) => e,
        Err(e) => {
            if dbg {
                eprintln!("[polish] no expansion: {e}");
            }
            return None;
        }
    };
    let weights = pref_weights(domain, problem);
    // The appendable body of each soft constraint instance: a conjunction
    // of `sometime` / `at end` bodies is a state formula a longer plan can
    // end in. `always`, `at-most-once`, `sometime-before` and the timed
    // operators constrain the whole trajectory and are not targets -- a
    // candidate that breaks one prices worse and is dropped.
    let traj_body = |ms: &[crate::constraints::Traj]| -> Option<Formula> {
        let mut parts = Vec::new();
        for m in ms {
            match m {
                crate::constraints::Traj::Sometime(f) | crate::constraints::Traj::AtEnd(f) => {
                    parts.push(f.clone())
                }
                _ => return None,
            }
        }
        Some(Formula::And(parts))
    };
    // The baseline pricing grounds the original task; how long that took is
    // the floor of an attempt's slice below (an attempt grounds it again).
    // ONE grounding for every pricing (0.29 Lane 1): the verifier's context
    // holds the grounded original pair, and the baseline and every candidate
    // replay on it.
    let t_ground = crate::clock::Clock::now();
    let vctx = match reuse {
        Some(t) => crate::verify::VerifyCtx::from_task(domain, problem, t.clone()),
        None => {
            POLISH_GROUNDINGS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            crate::verify::VerifyCtx::prepare(domain, problem)
        }
    };
    let vctx = match vctx {
        Ok(c) => c,
        Err(e) => {
            if dbg {
                eprintln!("[polish] the original pair does not ground for pricing: {e}");
            }
            return None;
        }
    };
    let baseline = match vctx.replay(incumbent) {
        Ok(b) => b,
        Err(e) => {
            if dbg {
                eprintln!("[polish] the incumbent does not price: {e}");
            }
            return None;
        }
    };
    let ground_secs = t_ground.elapsed_secs();
    if !baseline.hard_goal_met || !baseline.constraints_met {
        if dbg {
            eprintln!(
                "[polish] the incumbent is not a floor (hard goal met {}, constraints met {})",
                baseline.hard_goal_met, baseline.constraints_met
            );
        }
        return None;
    }
    // Every preference instance, with its body, weight and whether the
    // incumbent holds it: goal preferences first (verify's order), then the
    // soft trajectory instances (expand's order).
    struct Inst {
        name: String,
        body: Option<Formula>,
        weight: f64,
        held: bool,
    }
    let mut insts: Vec<Inst> = goal_prefs
        .iter()
        .zip(baseline.goal_pref_sat.iter())
        .map(|((name, phi), &held)| Inst {
            name: name.clone(),
            body: Some(phi.clone()),
            weight: weights.get(name).copied().unwrap_or(0.0),
            held,
        })
        .collect();
    for ((name, members), (_, held)) in exp.soft.iter().zip(baseline.constraint_prefs.iter()) {
        insts.push(Inst {
            name: name.clone(),
            body: traj_body(members),
            weight: weights.get(name).copied().unwrap_or(0.0),
            held: *held,
        });
    }
    let mut order: Vec<usize> = (0..insts.len())
        .filter(|&i| !insts[i].held && insts[i].body.is_some() && insts[i].weight > 0.0)
        .collect();
    if order.is_empty() {
        if dbg {
            eprintln!("[polish] nothing appendable is violated");
        }
        return None;
    }
    order.sort_by(|&a, &b| {
        insts[b]
            .weight
            .partial_cmp(&insts[a].weight)
            .unwrap()
            .then_with(|| insts[a].name.cmp(&insts[b].name))
    });
    // ONE grounding for every search (0.29 Lane 1): the hard-goal task with
    // the soft constraints mapped away, grounded once; each candidate swaps
    // the goal facts in (the packed tables sit behind `Arc`, so a clone is
    // the goal and nothing else) and runs the ladder. A body the fast path
    // cannot express (an `or`, an `exists`) takes the per-candidate grounding
    // it always did. On pathways the task grounds in 8 s and every attempt
    // paid it twice -- once to search, once to price -- which is why the
    // polish never reached the domain the simple band is lost on.
    let hard_task: Option<PackedTask> = if let Some(t) = reuse {
        if dbg {
            eprintln!(
                "[polish] the seed's task is reused: {} ops, no grounding (seed grounded in {:.2} s; peak RSS {:.2} GB)",
                t.n_ops,
                seed.map_or(0.0, |s| s.ground_secs),
                crate::mem::peak_resident_bytes().unwrap_or(0) as f64 / 1e9
            );
        }
        Some(t.clone())
    } else {
        let mut d2 = domain.clone();
        let mut p2 = problem.clone();
        let mut c2 = 0usize;
        d2.constraints =
            crate::constraints::map_soft_constraints(&d2.constraints, &mut c2, &mut |_| false);
        p2.constraints =
            crate::constraints::map_soft_constraints(&p2.constraints, &mut c2, &mut |_| false);
        p2.goal = Formula::And(hard.clone());
        p2.metric = None;
        match crate::constraints::gate(&d2, &p2) {
            // A hard trajectory constraint compiles the goal into its END
            // action: the goal is not a swappable fact set there.
            Ok(Some(_)) if !d2.constraints.is_empty() || !p2.constraints.is_empty() => None,
            Ok(_) => {
                let t_h = crate::clock::Clock::now();
                let t = crate::ground::ground_task(&d2, &p2, threads);
                POLISH_GROUNDINGS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if dbg {
                    eprintln!(
                        "[polish] the hard-goal task grounded once: {} ({:.2} s)",
                        t.as_ref()
                            .map_or("no task".to_string(), |t| format!("{} ops", t.n_ops)),
                        t_h.elapsed_secs()
                    );
                }
                t
            }
            Err(_) => None,
        }
    };
    let mut best = Polished {
        steps: incumbent.to_vec(),
        metric: baseline.metric + konst,
        gained: Vec::new(),
    };
    let evals = std::env::var("FF_PREF_POLISH_EVALS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(POLISH_EVALS);
    let cfg = SearchCfg {
        max_eval: evals,
        ..cfg
    };
    let total = order.len();
    if dbg {
        eprintln!(
            "[polish] {total} violated candidate(s), heaviest {} ({:.3})",
            insts[order[0]].name, insts[order[0]].weight
        );
    }
    let mut attempted = 0usize;
    for (k, &i) in order.iter().enumerate() {
        if crate::search::wall_hard_expired() {
            if dbg {
                eprintln!("[polish] the wall is hard-expired before candidate {k}");
            }
            break;
        }
        // One attempt's share of what is left: the remaining wall split over
        // the remaining candidates, never under a second (grounding the
        // attempt's task is the floor's reason). The guard reads the wall
        // BEFORE the slice is cut from it -- read after, a slice cut to
        // exactly the floor is a few microseconds under it and every
        // candidate at the floor was skipped (pathways-simple/16, 15 s left,
        // 20 candidates: "0 of 20 attempted"). Unwalled, the evaluation cap
        // is the whole budget.
        // The floor: twice what grounding the original task cost the
        // baseline pricing, never under a second -- pathways-simple/16
        // grounds in 8 s, and six 1 s attempts there all died in the
        // grounder ("0 gained"); one attempt that can ground is worth more.
        let floor = if hard_task.is_some() {
            1.0
        } else {
            (2.0 * ground_secs).max(1.0)
        };
        let rem = crate::search::wall_remaining_secs();
        if rem.is_some_and(|r| r < floor) {
            if dbg {
                eprintln!(
                    "[polish] {:.2} s left before candidate {k}, under the {floor:.2} s an attempt needs",
                    rem.unwrap_or(0.0)
                );
            }
            break;
        }
        let _slice = rem.and_then(|rem| {
            let share = (rem / (total - k) as f64).clamp(floor, rem);
            crate::search::tighten_deadline(rem - share)
        });
        attempted += 1;
        // Skip a candidate a better plan since satisfied.
        if insts[i].held {
            continue;
        }
        // The held bodies ride along as goals only when the grounder's DNF
        // takes them at width one; a held `or` / `exists` is guarded by the
        // pricing below instead (on pathways-simple/16 the twenty held `or`
        // bodies were 2^20 goal disjuncts, and every attempt expired in the
        // grounder before it searched).
        // The fast path: goal facts over the task grounded once.
        let mut fast: Option<Option<Vec<String>>> = None;
        if let Some(ht) = &hard_task {
            let pos = ht.goal_pos.clone();
            let num = ht.goal_num.clone();
            let init = vctx.init_atoms();
            let cand = insts[i].body.as_ref().unwrap();
            // A disjunctive body (pathways: every preference is an `or` of
            // ways to make a product) is one goal per disjunct, tried in
            // order under the attempt's slice; the first that plans wins.
            // A conjunction is one goal. Anything else falls through.
            let disjuncts: Option<Vec<&Formula>> = match cand {
                Formula::Or(v) => Some(v.iter().collect()),
                _ => Some(vec![cand]),
            };
            // What the held `(not ...)` bodies keep false. The candidate's
            // search forbids their achievers -- except what the candidate's
            // own relaxed plan needs, since a product that needs a reagent
            // chosen cannot be made without choosing it; the pricing then
            // says whether the trade paid. (Forbidding all of them made
            // every pathways candidate unreachable; forbidding none made
            // every candidate choose far more than it needed.)
            // ... priced as op PENALTIES (0.29 Lane 1, the cost-aware
            // candidate search): an op that makes a kept-false atom true
            // costs that preference's weight, in best-first's key units
            // (one step = w_g), so the candidate's plan breaks the fewest
            // and cheapest held preferences it can; the pricing then says
            // whether the trade paid. Forbidding them made pathways'
            // candidates unreachable; ignoring them made every plan choose
            // far more than it needed.
            let mut penalty: Vec<i64> = vec![0; ht.n_ops];
            let mut kept_any = false;
            for inst in insts.iter().filter(|x| x.held) {
                if let Some(b) = &inst.body {
                    let mut atoms = Vec::new();
                    if kept_false_atoms(b, &mut atoms).is_some() {
                        let w =
                            (inst.weight * cfg.w_g as f64 * POLISH_PENALTY_STEPS).round() as i64;
                        for f in atoms.iter().filter_map(|a| ht.fact_id(a)) {
                            for oi in ht.achievers(f) {
                                penalty[oi as usize] = penalty[oi as usize].saturating_add(w);
                                kept_any = true;
                            }
                        }
                    }
                }
            }
            let penalty: Option<std::sync::Arc<[i64]>> = kept_any.then(|| penalty.into());
            let mut reachable = false;
            let mut expressible = false;
            for d in disjuncts.unwrap_or_default() {
                let (mut dpos, mut dnum) = (pos.clone(), num.clone());
                match goal_of(ht, init, d, &mut dpos, &mut dnum) {
                    Some(true) => {}
                    Some(false) => {
                        expressible = true;
                        continue;
                    }
                    None => continue,
                }
                expressible = true;
                reachable = true;
                for inst in insts.iter().filter(|x| x.held) {
                    if let Some(b) = &inst.body {
                        // a held body rides along when it is flat and
                        // reachable; otherwise the pricing guards it
                        let (mut p2, mut n2) = (dpos.clone(), dnum.clone());
                        if goal_of(ht, init, b, &mut p2, &mut n2) == Some(true) {
                            dpos = p2;
                            dnum = n2;
                        }
                    }
                }
                let mut t2 = ht.clone();
                t2.goal_pos = dpos;
                t2.goal_num = dnum;
                // Under a penalty table the search is best-first alone (EHC
                // reads no costs); without one the ladder runs as it would.
                let o = match &penalty {
                    Some(table) => crate::search::with_op_penalty(table.clone(), || {
                        plan(&t2, threads, cfg, false, None)
                    }),
                    None => plan(&t2, threads, cfg, true, None),
                };
                if dbg {
                    eprintln!(
                        "[polish] {}: {} ({} ops carry a penalty)",
                        insts[i].name,
                        if o.ops.is_some() { "a plan" } else { "no plan" },
                        penalty
                            .as_ref()
                            .map_or(0, |t| t.iter().filter(|&&p| p > 0).count())
                    );
                }
                if let Some(ops) = o.ops {
                    fast = Some(Some(
                        ops.iter().map(|&oi| t2.op_display[oi].clone()).collect(),
                    ));
                    break;
                }
                if crate::search::wall_hard_expired() {
                    break;
                }
            }
            if fast.is_none() {
                if expressible && !reachable {
                    if dbg {
                        eprintln!("[polish] {}: unreachable, skipped", insts[i].name);
                    }
                    continue;
                }
                if expressible {
                    // every expressible disjunct was tried and none planned
                    fast = Some(None);
                }
            }
        }
        let mut goal = hard.clone();
        for inst in insts.iter().filter(|x| x.held) {
            if let Some(b) = &inst.body {
                if dnf_flat(b) {
                    goal.push(b.clone());
                }
            }
        }
        goal.push(insts[i].body.clone().unwrap());
        let mut d2 = domain.clone();
        let mut p2 = problem.clone();
        let mut c2 = 0usize;
        d2.constraints =
            crate::constraints::map_soft_constraints(&d2.constraints, &mut c2, &mut |_| false);
        p2.constraints =
            crate::constraints::map_soft_constraints(&p2.constraints, &mut c2, &mut |_| false);
        p2.goal = Formula::And(goal);
        p2.metric = None;
        let (d2, p2) = match crate::constraints::gate(&d2, &p2) {
            Ok(Some(pair)) => pair,
            Ok(None) => (d2, p2),
            Err(e) => {
                if dbg {
                    eprintln!(
                        "[polish] {}: the monitor compile refused it: {e}",
                        insts[i].name
                    );
                }
                continue;
            }
        };
        let names = match fast {
            Some(Some(names)) => names,
            Some(None) => {
                if dbg {
                    eprintln!("[polish] {}: no plan inside the budget", insts[i].name);
                }
                continue;
            }
            None => {
                POLISH_GROUNDINGS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some(names) = hard_goal_plan(&d2, &p2, threads, cfg) else {
                    if dbg {
                        eprintln!("[polish] {}: no plan inside the budget", insts[i].name);
                    }
                    continue;
                };
                names
            }
        };
        let steps: Vec<(String, Vec<String>)> = names
            .iter()
            .filter_map(|n| {
                let mut it = n.split_whitespace();
                let head = it.next()?.to_string();
                (head != crate::constraints::END_ACTION)
                    .then(|| (head, it.map(str::to_string).collect()))
            })
            .collect();
        let v = match vctx.replay(&steps) {
            Ok(v) => v,
            Err(e) => {
                if dbg {
                    eprintln!(
                        "[polish] {}: the candidate does not price: {e}",
                        insts[i].name
                    );
                }
                continue;
            }
        };
        if !v.hard_goal_met || !v.constraints_met || v.metric + konst >= best.metric - 1e-9 {
            if dbg {
                eprintln!(
                    "[polish] {}: candidate prices {:.3} against {:.3}, dropped",
                    insts[i].name,
                    v.metric + konst,
                    best.metric
                );
            }
            continue;
        }
        if dbg {
            eprintln!(
                "[polish] {}: {:.3} -> {:.3} ({} steps)",
                insts[i].name,
                best.metric,
                v.metric + konst,
                steps.len()
            );
        }
        best = Polished {
            steps,
            metric: v.metric + konst,
            gained: {
                let mut g = best.gained;
                g.push(insts[i].name.clone());
                g
            },
        };
        // The new plan's own satisfied set is what the next attempt keeps.
        for (inst, &held) in insts.iter_mut().zip(v.goal_pref_sat.iter()) {
            inst.held = held;
        }
        let n_goal = v.goal_pref_sat.len();
        for (inst, (_, held)) in insts.iter_mut().skip(n_goal).zip(v.constraint_prefs.iter()) {
            inst.held = *held;
        }
    }
    if dbg {
        eprintln!(
            "[polish] done: {attempted} of {total} attempted, {} gained, metric {:.3}",
            best.gained.len(),
            best.metric
        );
    }
    (!best.gained.is_empty()).then_some(best)
}

/// Predicates never added nor deleted by any action effect — their truth is
/// fixed by the initial state. The static complement of [`modified_functions`].
pub(crate) fn static_predicates(domain: &Domain) -> HashSet<String> {
    fn walk(e: &Effect, out: &mut HashSet<String>) {
        match e {
            Effect::And(v) => v.iter().for_each(|x| walk(x, out)),
            Effect::Add(name, _) | Effect::Del(name, _) => {
                out.insert(name.clone());
            }
            Effect::When(_, e) | Effect::Forall(_, e) => walk(e, out),
            Effect::Num(..) => {}
        }
    }
    let mut modified = HashSet::new();
    for a in &domain.actions {
        walk(&a.effect, &mut modified);
    }
    // the shared monitor block (0.8 Phase 2) rides every monitored action —
    // facts it touches (TRAJ* monitor bits) are NOT static, exactly as when
    // the transitions were appended to each action's own effect
    for e in &domain.monitors {
        walk(e, &mut modified);
    }
    domain
        .predicates
        .iter()
        .map(|(n, _)| n.clone())
        .filter(|n| !modified.contains(n))
        .collect()
}

/// Partially evaluate a (mostly ground) preference formula against the facts
/// that can never change: fully-ground atoms of STATIC predicates are decided
/// by init membership, ground `(= a b)` is decided by symbol equality, and the
/// connectives fold. Everything else (numeric comparisons, atoms still carrying
/// quantified variables, dynamic predicates) is left untouched — conservative,
/// so the result is equivalent in every REACHABLE state. A preference whose phi
/// folds to `True` can never be violated (metric contribution identically 0),
/// which is what lets `compile()` drop it before the Keyder–Geffner expansion.
pub(crate) fn peval_static(
    f: &Formula,
    statics: &HashSet<String>,
    init: &HashSet<(Sym, Vec<Sym>)>,
) -> Formula {
    match f {
        Formula::Atom(p, args) => {
            if !statics.contains(p) {
                return f.clone();
            }
            let consts: Option<Vec<Sym>> = args
                .iter()
                .map(|t| match t {
                    Term::Const(c) => Some(c.clone()),
                    Term::Var(_) => None,
                })
                .collect();
            match consts {
                Some(cs) => {
                    if init.contains(&(p.clone(), cs)) {
                        Formula::True
                    } else {
                        Formula::False
                    }
                }
                None => f.clone(), // still quantified — leave for grounding
            }
        }
        Formula::Eq(Term::Const(a), Term::Const(b)) => {
            if a == b {
                Formula::True
            } else {
                Formula::False
            }
        }
        Formula::Not(inner) => match peval_static(inner, statics, init) {
            Formula::True => Formula::False,
            Formula::False => Formula::True,
            other => Formula::Not(Box::new(other)),
        },
        Formula::And(v) => {
            let mut rest = Vec::new();
            for x in v {
                match peval_static(x, statics, init) {
                    Formula::True => {}
                    Formula::False => return Formula::False,
                    other => rest.push(other),
                }
            }
            if rest.is_empty() {
                Formula::True
            } else {
                Formula::And(rest)
            }
        }
        Formula::Or(v) => {
            let mut rest = Vec::new();
            for x in v {
                match peval_static(x, statics, init) {
                    Formula::True => return Formula::True,
                    Formula::False => {}
                    other => rest.push(other),
                }
            }
            if rest.is_empty() {
                Formula::False
            } else {
                Formula::Or(rest)
            }
        }
        // `forall . True` and `exists . False` hold/fail vacuously even over an
        // empty binding domain; the dual cases depend on domain non-emptiness,
        // so they stay wrapped (conservative).
        Formula::Forall(vars, inner) => match peval_static(inner, statics, init) {
            Formula::True => Formula::True,
            other => Formula::Forall(vars.clone(), Box::new(other)),
        },
        Formula::Exists(vars, inner) => match peval_static(inner, statics, init) {
            Formula::False => Formula::False,
            other => Formula::Exists(vars.clone(), Box::new(other)),
        },
        _ => f.clone(),
    }
}

/// Functions modified by some action effect (so the complement is "static").
fn modified_functions(domain: &Domain) -> HashSet<String> {
    fn walk(e: &Effect, out: &mut HashSet<String>) {
        match e {
            Effect::And(v) => v.iter().for_each(|x| walk(x, out)),
            Effect::Num(_, name, _, _) => {
                out.insert(name.clone());
            }
            Effect::When(_, e) | Effect::Forall(_, e) => walk(e, out),
            _ => {}
        }
    }
    let mut out = HashSet::new();
    for a in &domain.actions {
        walk(&a.effect, &mut out);
    }
    out
}

/// Can metric fluent `fname` be folded into total-cost (monotone non-decreasing)?
/// Yes iff every effect on it is `(increase fname X)` where X is a non-negative
/// constant, or a STATIC function whose init values are all non-negative. Returns
/// `Some(reason)` if not foldable.
fn fluent_foldable(domain: &Domain, problem: &Problem, fname: &str) -> Option<String> {
    let modified = modified_functions(domain);
    let static_nonneg = |g: &str| -> bool {
        if modified.contains(g) {
            return false;
        }
        // every init value of g must be >= 0 (default 0 if unspecified)
        problem
            .init_fluents
            .iter()
            .filter(|((n, _), _)| n == g)
            .all(|(_, v)| *v >= 0.0)
    };
    let mut bad: Option<String> = None;
    fn walk(
        e: &Effect,
        fname: &str,
        in_forall: bool,
        static_nonneg: &dyn Fn(&str) -> bool,
        bad: &mut Option<String>,
    ) {
        match e {
            Effect::And(v) => v
                .iter()
                .for_each(|x| walk(x, fname, in_forall, static_nonneg, bad)),
            Effect::When(_, e) => walk(e, fname, in_forall, static_nonneg, bad),
            Effect::Forall(_, e) => walk(e, fname, true, static_nonneg, bad),
            Effect::Num(op, name, _, val) if name == fname => {
                // an increase inside a forall can't be mirrored term-for-term, so
                // treat it as not foldable.
                let ok = !in_forall
                    && matches!(op, AssignOp::Increase)
                    && match val {
                        Expr::Num(n) => *n >= 0.0,
                        Expr::Fluent(g, _) => static_nonneg(g),
                        _ => false,
                    };
                if !ok && bad.is_none() {
                    *bad = Some(format!(
                        "metric fluent ({fname}) is not foldable (not monotone, or under forall)"
                    ));
                }
            }
            _ => {}
        }
    }
    for a in &domain.actions {
        walk(&a.effect, fname, false, &static_nonneg, &mut bad);
    }
    bad
}

/// `coeff * x` as an Expr (avoids a `(* 1 x)` wrapper when coeff is 1).
fn scaled_expr(coeff: f64, x: &Expr) -> Expr {
    if coeff == 1.0 {
        x.clone()
    } else {
        Expr::Mul(Box::new(Expr::Num(coeff)), Box::new(x.clone()))
    }
}

/// Collect `(increase total-cost coeff*X)` mirrors for each `(increase fname X)`
/// found inside `eff`.
fn collect_cost_mirror(eff: &Effect, fname: &str, coeff: f64, out: &mut Vec<Effect>) {
    match eff {
        Effect::And(v) => v
            .iter()
            .for_each(|x| collect_cost_mirror(x, fname, coeff, out)),
        Effect::When(_, e) => collect_cost_mirror(e, fname, coeff, out),
        Effect::Num(AssignOp::Increase, name, _, val) if name == fname => {
            out.push(Effect::Num(
                AssignOp::Increase,
                COST.to_string(),
                vec![],
                scaled_expr(coeff, val),
            ));
        }
        _ => {}
    }
}

/// Extract the (name, formula) preference INSTANCES from a goal (forall-expanded
/// over `objs`) — for independent scoring and compilation.
pub fn preferences(goal: &Formula, objs: &HashMap<Sym, Vec<Sym>>) -> Vec<(String, Formula)> {
    let mut hard = Vec::new();
    let mut prefs = Vec::new();
    let mut ctr = 0;
    split_goal(goal, &mut hard, &mut prefs, &mut ctr, objs);
    prefs
}

/// Effective metric weight per preference INSTANCE name (default 1 with no
/// metric, else the `(is-violated name)` coefficient, 0 if unreferenced).
/// Enumerates goal preferences AND (since 0.7 Phase 2) `(:constraints ...)`
/// constraint-preferences — both share the one `(is-violated name)`
/// namespace and the same defaults.
pub fn pref_weights(domain: &Domain, problem: &Problem) -> HashMap<String, f64> {
    let mut w = HashMap::new();
    let mut tc = 0.0;
    let mut others = HashMap::new();
    let mut other = false;
    let absent = problem.metric.is_none();
    if let Some((dir, e)) = &problem.metric {
        // Same normalization as compile(): a maximize metric's weights are
        // read off the negated (minimized) objective.
        let scale = if matches!(dir, MetricDir::Maximize) {
            -1.0
        } else {
            1.0
        };
        let mut konst = 0.0;
        extract(
            e,
            scale,
            &mut w,
            &mut tc,
            &mut others,
            &mut konst,
            &mut other,
        );
    }
    let objs = crate::ground::objects_by_type(domain, problem);
    let mut out = HashMap::new();
    let mut names: Vec<String> = preferences(&problem.goal, &objs)
        .into_iter()
        .map(|(n, _)| n)
        .collect();
    if let Ok(exp) = crate::constraints::expand(domain, problem) {
        names.extend(exp.soft.into_iter().map(|(n, _)| n));
    }
    for n in names {
        let wn = w.get(&n).copied().unwrap_or(if absent { 1.0 } else { 0.0 });
        out.insert(n, wn);
    }
    out
}

pub struct Compiled {
    pub domain: Domain,
    pub problem: Problem,
    /// The metric's ORIGINAL direction was minimize (informational; maximize
    /// metrics are normalized to minimize at compile — see `maximized`).
    pub minimize: bool,
    /// The original metric was `maximize` and was normalized to minimize by
    /// negation: the optimizer's value V maps back to the original metric as
    /// `-(V + metric_konst)` — use [`Compiled::display_metric`].
    pub maximized: bool,
    /// Affine constant of the NORMALIZED (minimized) objective, dropped from
    /// optimization (constants never change the argmin) but needed to report
    /// the original metric's value (IPC6 net benefit's `(- CONST ...)`).
    pub metric_konst: f64,
    pub n_prefs: usize,
    pub warn_other: bool,
    /// Set if the metric is outside the supported class (maximize / negative
    /// weight / scaled or non-monotone total-cost). The caller falls back to a
    /// satisficing plan instead of silently optimizing the wrong objective.
    pub unsupported: Option<String>,
    /// Names of the synthetic Keyder-Geffner actions (stripped from the plan).
    pub synthetic: HashSet<String>,
    /// (forgo-action name, weight) per preference instance.
    pub forgos: Vec<(String, f64)>,
    /// True when a numeric metric term was FOLDED into total-cost (mirrored
    /// `increase` effects on real actions, e.g. rovers' traverse costs). The
    /// metric optimizer routes such tasks to the legacy compiled-goal B&B —
    /// real-action cost gives it a genuine gradient, and the closure search
    /// measures worse there (continuous tightening churn).
    pub folded_metric: bool,
}

impl Compiled {
    /// Map the optimizer's minimized value back to the ORIGINAL metric's
    /// value: identity for plain minimize metrics (their constant is 0 in
    /// every IPC form), `-(V + konst)` for normalized maximize metrics —
    /// e.g. IPC6 net benefit `maximize (- 70 X)` optimizes `minimize X`
    /// with konst = -70 and reports `70 - X`.
    pub fn display_metric(&self, optimized: f64) -> f64 {
        let m = optimized + self.metric_konst;
        if self.maximized {
            -m
        } else {
            m
        }
    }
}

/// Is `total-cost` monotone non-decreasing across the domain? Branch-and-bound
/// cost pruning is only sound if it is. Any decrease/scale/assign on total-cost
/// breaks monotonicity; an increase is monotone when its amount is a
/// non-negative constant OR a STATIC fluent whose every init value is >= 0
/// (no action modifies it, so it can never turn negative) — the IPC6 shape
/// `(increase (total-cost) (travel-fast ?f1 ?f2))` used by the elevators /
/// crew-planning / openstacks net-benefit domains.
fn cost_monotone(domain: &Domain, problem: &Problem) -> bool {
    let modified = modified_functions(domain);
    let static_nonneg = |g: &str| -> bool {
        !modified.contains(g)
            && problem
                .init_fluents
                .iter()
                .filter(|((n, _), _)| n == g)
                .all(|(_, v)| *v >= 0.0)
    };
    // Provably non-negative static expression: sums/products/quotients of
    // non-negative constants and static non-negative fluents can never turn
    // negative at apply time, so an increase by one is monotone. Sub/Neg (or
    // any dynamic fluent) could — reject those. Covers every IPC6 cost
    // shape, e.g. crew-planning's
    // `(* (/ (payloadact_length ?pa) 10) (+ (crew_efficiency ?c ?d) ...))`.
    fn nonneg_static(e: &Expr, static_nonneg: &dyn Fn(&str) -> bool) -> bool {
        match e {
            Expr::Num(n) => *n >= 0.0,
            Expr::Fluent(g, _) => static_nonneg(g),
            Expr::Add(a, b) | Expr::Mul(a, b) | Expr::Div(a, b) => {
                nonneg_static(a, static_nonneg) && nonneg_static(b, static_nonneg)
            }
            Expr::Sub(..) | Expr::Neg(_) => false,
        }
    }
    fn walk(e: &Effect, static_nonneg: &dyn Fn(&str) -> bool, ok: &mut bool) {
        match e {
            Effect::And(v) => v.iter().for_each(|x| walk(x, static_nonneg, ok)),
            Effect::Num(op, name, _, val)
                if name == COST
                    && !(matches!(op, AssignOp::Increase) && nonneg_static(val, static_nonneg)) =>
            {
                *ok = false;
            }
            _ => {}
        }
    }
    let mut ok = true;
    for a in &domain.actions {
        walk(&a.effect, &static_nonneg, &mut ok);
    }
    ok
}

/// Compile soft goals away into a classical+cost problem (Keyder–Geffner).
pub fn compile(domain: &Domain, problem: &Problem) -> Compiled {
    let objs = crate::ground::objects_by_type(domain, problem);
    let mut hard = Vec::new();
    let mut prefs = Vec::new();
    let mut ctr = 0;
    split_goal(&problem.goal, &mut hard, &mut prefs, &mut ctr, &objs);
    let n_prefs_total = prefs.len();

    // STATIC SIMPLIFICATION: a preference whose phi is statically TRUE (e.g. an
    // `imply` whose antecedent tests a static relation like storage's
    // `(connected s1 s2)` on an unconnected pair) can never be violated —
    // contributing exactly 0 to the metric in every reachable state — so it
    // never needs collect/forgo ops or a hard-goal fact. IPC-5 storage's
    // quadratic forall-preference expands to crates²·storeareas² instances, of
    // which ~90%+ are statically satisfied; dropping them here is what makes
    // p03+ (1601/4211 raw instances) searchable at all. Survivors keep the
    // simplified phi (cheaper DNF at grounding). The independent verifier
    // scores from the ORIGINAL goal, so reported metrics are unaffected.
    // `FF_PREF_NO_STATIC=1` restores the blind expansion.
    if std::env::var("FF_PREF_NO_STATIC").is_err() {
        let statics = static_predicates(domain);
        let init: HashSet<(Sym, Vec<Sym>)> = problem.init_atoms.iter().cloned().collect();
        prefs = prefs
            .into_iter()
            .filter_map(|(name, phi)| match peval_static(&phi, &statics, &init) {
                Formula::True => None,
                simplified => Some((name, simplified)),
            })
            .collect();
        if std::env::var("FF_RES_DEBUG").is_ok() && prefs.len() < n_prefs_total {
            eprintln!(
                "[P3] static simplification: dropped {} of {} preference instance(s)",
                n_prefs_total - prefs.len(),
                n_prefs_total
            );
        }
    }

    let mut w = HashMap::new();
    let mut tc = 0.0;
    let mut others: HashMap<String, f64> = HashMap::new();
    let mut konst = 0.0;
    let mut other = false;
    // NORMALIZE the direction: `maximize E` is compiled as `minimize -E` by
    // extracting with scale -1 — IPC6 net-benefit (`maximize (- CONST (+
    // (total-cost) (* (is-violated p) w)...))`) then lands EXACTLY in the
    // supported minimize class (tc = 1, positive weights), and the dropped
    // affine constant is carried in `metric_konst` so reporting can
    // reconstruct the original metric's value (net benefit = -(cost+konst)).
    let maximized = matches!(&problem.metric, Some((MetricDir::Maximize, _)));
    match &problem.metric {
        Some((MetricDir::Minimize, e)) => {
            extract(e, 1.0, &mut w, &mut tc, &mut others, &mut konst, &mut other);
        }
        Some((MetricDir::Maximize, e)) => {
            extract(
                e,
                -1.0,
                &mut w,
                &mut tc,
                &mut others,
                &mut konst,
                &mut other,
            );
        }
        None => {}
    }
    let metric_absent = problem.metric.is_none();
    let _ = tc;

    let mut d = domain.clone();
    let mut p = problem.clone();
    if !d.functions.iter().any(|(n, _)| n == COST) {
        d.functions.push((COST.to_string(), vec![]));
    }
    if !p.init_fluents.iter().any(|((n, _), _)| n == COST) {
        p.init_fluents.push(((COST.to_string(), vec![]), 0.0));
    }

    // FOLD monotone numeric metric terms (e.g. `(sum-traverse-cost)` in rovers)
    // into total-cost: mirror every `(increase f X)` with `(increase total-cost
    // coeff*X)`. Then total-cost == the FULL metric, and the existing single-cost
    // B&B optimizes + reports it correctly. Terms that can't be folded (non-
    // monotone, under forall) are left out and surfaced via `warn_other`.
    let mut metric_other = other;
    let mut folded_metric = false;
    // In NAME order: `others` is a hash map, and walking it as it lies
    // appended the mirrors -- two metric fluents one action increases, e.g.
    // settlers' labour and resource-use -- in an order that changed from
    // run to run, and the grounded task with it (found by the 0.32 flat
    // leaf's differential: one binary, two fingerprints).
    let mut folded_terms: Vec<(&String, &f64)> = others.iter().collect();
    folded_terms.sort_by(|a, b| a.0.cmp(b.0));
    for (fname, &coeff) in folded_terms {
        if coeff == 0.0 {
            continue;
        }
        // A NEGATIVE (post-normalization) coefficient would mirror as a
        // negative increase on total-cost — silently breaking the B&B's
        // monotonicity. A maximized reward fluent lands here; optimize the
        // supported part only and say so.
        if coeff < 0.0 || fluent_foldable(domain, problem, fname).is_some() {
            metric_other = true; // optimize the supported part only
            continue;
        }
        for a in &mut d.actions {
            let mut mirror = Vec::new();
            collect_cost_mirror(&a.effect, fname, coeff, &mut mirror);
            if !mirror.is_empty() {
                folded_metric = true;
                let mut v = vec![a.effect.clone()];
                v.append(&mut mirror);
                a.effect = Effect::And(v);
            }
        }
    }

    // Precondition preferences: split each action with soft preconditions into
    // satisfied/violated variants (same name). The satisfied variant requires the
    // soft condition (free); the violated variant requires its negation and pays
    // the weight. Because the variants are mutually exclusive and the planner
    // applies exactly one per use, `(is-violated p)` counts per-application
    // violations EXACTLY (no over-count from disjunctive negations — applying one
    // grounded op charges the weight once).
    let mut pp_negative = false;
    let mut pp_overflow = false;
    let mut new_actions = Vec::new();
    let mut pctr = 0usize;
    for a in &d.actions {
        let (hard_pre, pprefs) = extract_precond_prefs(&a.precond, &mut pctr);
        if pprefs.is_empty() {
            new_actions.push(a.clone());
            continue;
        }
        let k = pprefs.len();
        if k > 6 {
            pp_overflow = true;
            new_actions.push(Action {
                precond: hard_pre,
                ..a.clone()
            });
            continue;
        }
        for mask in 0u32..(1u32 << k) {
            let mut conj = vec![hard_pre.clone()];
            let mut cost = 0.0;
            for (i, (name, phi)) in pprefs.iter().enumerate() {
                if mask & (1 << i) != 0 {
                    conj.push(Formula::Not(Box::new(phi.clone()))); // violated
                    let raw = w
                        .get(name)
                        .copied()
                        .unwrap_or(if metric_absent { 1.0 } else { 0.0 });
                    if raw < 0.0 {
                        pp_negative = true;
                    }
                    cost += raw.max(0.0);
                } else {
                    conj.push(phi.clone()); // satisfied
                }
            }
            let mut eff = vec![a.effect.clone()];
            if cost != 0.0 {
                eff.push(Effect::Num(
                    AssignOp::Increase,
                    COST.to_string(),
                    vec![],
                    Expr::Num(cost),
                ));
            }
            new_actions.push(Action {
                name: a.name.clone(),
                params: a.params.clone(),
                precond: Formula::And(conj),
                effect: Effect::And(eff),
                // a 2^k variant of a REAL action — it keeps applying the
                // shared monitor block (0.8 Phase 2)
                monitored: a.monitored,
            });
        }
    }
    d.actions = new_actions;

    // End-marker phasing (Keyder–Geffner): simple preferences are evaluated in
    // the FINAL state, so collect/forgo must run only after planning ends — else
    // a preference could be "collected" while transiently true mid-plan. Real
    // actions require (P3PLANNING); `end` flips to (P3ENDED) and freezes the
    // state; collect_p (which checks phi) and forgo_p require (P3ENDED).
    const PLANNING: &str = "P3PLANNING";
    const ENDED: &str = "P3ENDED";
    d.predicates.push((PLANNING.to_string(), vec![]));
    d.predicates.push((ENDED.to_string(), vec![]));
    p.init_atoms.push((PLANNING.to_string(), vec![]));
    for a in &mut d.actions {
        a.precond = Formula::And(vec![
            Formula::Atom(PLANNING.to_string(), vec![]),
            a.precond.clone(),
        ]);
    }
    let mut synthetic = HashSet::new();
    synthetic.insert("P3END".to_string());
    d.actions.push(Action {
        name: "P3END".to_string(),
        params: vec![],
        monitored: false,
        precond: Formula::Atom(PLANNING.to_string(), vec![]),
        effect: Effect::And(vec![
            Effect::Del(PLANNING.to_string(), vec![]),
            Effect::Add(ENDED.to_string(), vec![]),
        ]),
    });

    let mut goal_parts = hard;
    let mut any_negative = false;
    // (forgo-action name, weight) per preference — lets the optimizer force-collect
    // high-weight preferences (forbid forgoing them) during relax-and-tighten.
    let mut forgos: Vec<(String, f64)> = Vec::new();
    for (i, (name, phi)) in prefs.iter().enumerate() {
        let col = format!("P3COLLECTED-{}", i);
        d.predicates.push((col.clone(), vec![]));
        let collect = format!("P3COLLECT-{}", i);
        let forgo = format!("P3FORGO-{}", i);
        synthetic.insert(collect.clone());
        synthetic.insert(forgo.clone());
        // collect: phi must hold in the FINAL (ended) state — free
        d.actions.push(Action {
            name: collect,
            params: vec![],
            precond: Formula::And(vec![Formula::Atom(ENDED.to_string(), vec![]), phi.clone()]),
            effect: Effect::Add(col.clone(), vec![]),
            monitored: false,
        });
        // forgo: skip it, paying its weight (clamped >= 0 to keep cost monotone;
        // a negative weight is flagged unsupported below, not silently applied)
        let raw = w
            .get(name)
            .copied()
            .unwrap_or(if metric_absent { 1.0 } else { 0.0 });
        if raw < 0.0 {
            any_negative = true;
        }
        forgos.push((format!("P3FORGO-{}", i), raw.max(0.0)));
        d.actions.push(Action {
            name: forgo,
            params: vec![],
            monitored: false,
            precond: Formula::Atom(ENDED.to_string(), vec![]),
            effect: Effect::And(vec![
                Effect::Add(col.clone(), vec![]),
                Effect::Num(
                    AssignOp::Increase,
                    COST.to_string(),
                    vec![],
                    Expr::Num(raw.max(0.0)),
                ),
            ]),
        });
        goal_parts.push(Formula::Atom(col, vec![]));
    }
    // require the end marker so the planner closes the planning phase
    goal_parts.push(Formula::Atom(ENDED.to_string(), vec![]));
    p.goal = Formula::And(goal_parts);

    // determine whether the metric is inside the supported (optimizable)
    // class. Maximize is handled by normalization above, so the ladder tests
    // the NORMALIZED coefficients — a maximize whose normalization lands
    // outside the class (e.g. maximized total-cost => tc = -1) still gets an
    // honest refusal below rather than a silently wrong objective.
    let unsupported = if any_negative || pp_negative {
        Some("negative preference weight (cannot be encoded monotonically)".into())
    } else if pp_overflow {
        Some("an action has too many precondition preferences (>6)".into())
    } else if !(tc == 0.0 || tc == 1.0) {
        Some(format!(
            "scaled total-cost coefficient ({}) is not supported",
            tc
        ))
    } else if !cost_monotone(domain, problem) {
        Some("non-monotone total-cost (decrease/scale effects) breaks branch-and-bound".into())
    } else {
        None
    };

    Compiled {
        domain: d,
        problem: p,
        minimize: !maximized,
        maximized,
        metric_konst: konst,
        // full pre-simplification count: statically-satisfied instances are
        // still real preferences (satisfied ones), so reporting stays stable
        n_prefs: n_prefs_total,
        warn_other: metric_other,
        unsupported,
        synthetic,
        forgos,
        folded_metric,
    }
}

/// Final value of the cost fluent after executing `ops` from the initial state.
pub(crate) fn plan_cost(task: &PackedTask, ops: &[usize], cf: usize) -> f64 {
    let mut s = task.initial();
    for &oi in ops {
        s = task.apply(oi, &s);
    }
    if s.fdef[cf] {
        s.fv[cf]
    } else {
        0.0
    }
}

pub struct MetricResult {
    pub ops: Vec<usize>,
    pub cost: f64,
    pub iterations: usize,
    /// True only if the search exhausted the space proving no cheaper plan
    /// exists. False if a resource bound (MAX_EVAL / MAX_ITERS) cut it short, in
    /// which case `cost` is the best found, not provably optimal.
    pub proven: bool,
}

/// Minimize `cost_fluent` (total preference-violation weight) by relax-and-tighten:
/// an EHC first incumbent, then SGPlan-style force-collect tightening (force the
/// highest-weight preferences to actually be satisfied), then a bounded B&B polish.
/// `forgos` are the (op-id, weight) of the synthetic forgo actions.
/// Default per-`occupancy²` weight for the renewable-resource guidance term.
///
/// **Off (0) by default — deliberately.** A swept experiment (FF_RES_WEIGHT ×
/// FF_RES_THRESH on openstacks p01–p05) showed a soft occupancy penalty never
/// lowers the metric: small weights *raise* it (penalizing live occupancy
/// suppresses the necessary start→make→ship pipeline — a started-but-unshipped
/// order carries both a forgone-pref penalty and occupancy cost), and large
/// thresholds are inert. This is principled: openstacks is min-open-stacks
/// scheduling (an order's products must be made while it is *started*, so orders
/// sharing a product must be open simultaneously — the MOSP/pathwidth constraint),
/// a combinatorial *peak/throughput* objective that no per-state penalty can
/// express. Closing that gap needs the ESPC partition+penalty loop or a real
/// scheduler, not this term.
///
/// The detection + concrete-state hook are kept as the **foundation** for
/// capacity-aware scheduling (numeric resources, and renewable-resource
/// feasibility in the temporal planner — where capacity is a *hard* constraint,
/// the case that actually matters for durative resource allocation). Override at
/// runtime with `FF_RES_WEIGHT` / `FF_RES_THRESH` to experiment.
const RES_WEIGHT_DEFAULT: i64 = 0;

/// Default `SearchCfg::w_c` for the FOLDED-numeric-metric legacy B&B. ZERO ON
/// PURPOSE: the 2026-07 rovers p01–p08 sweep (w_c ∈ {0, 0.25, 0.5, 1, 2, 5})
/// showed every non-zero weight COLLAPSES quality to the all-forgo floor
/// (p01: 935.3 → 1162.1; p07: no result at all) — accumulated cost only grows
/// along a path, so cost-ordering buries the deep goal-reaching prefixes the
/// tightening B&B needs behind shallow cheap ones, and the bounded searches
/// stop finding ANY plan under the incumbent. The closure-path probe was
/// neutral (identical metrics). The rovers gains came from the escalating
/// retry instead (p02 659.3→596.7, p05 649.9→523.3). `w_c` stays available
/// for experiments via `FF_PREF_COST_WEIGHT`.
const COST_WEIGHT_FOLDED_DEFAULT: f64 = 0.0;

pub fn metric_optimize(
    task: &PackedTask,
    cost_fluent: usize,
    forgos: &[(usize, f64)],
    groups: &[Vec<u32>],
    folded_metric: bool,
    threads: usize,
) -> Option<MetricResult> {
    metric_optimize_seeded(
        task,
        cost_fluent,
        forgos,
        groups,
        folded_metric,
        threads,
        None,
    )
    .map(|s| s.result)
}

/// [`metric_optimize`]'s verdict, and whether it is the hard-goal seed's.
pub struct SeededResult {
    pub result: MetricResult,
    /// The optimizer found nothing cheaper than incumbent zero inside its
    /// budgets: the reported plan is a plan for the HARD goals, closed by the
    /// phase tail, and its metric is whatever that plan happens to violate.
    pub from_seed: bool,
}

/// INCUMBENT ZERO (0.28 Lane I). `seed` is a plan for the task's HARD goals,
/// as real-op ids of THIS compiled task (see [`hard_goal_plan`] / [`lift_seed`]). Closed by
/// the phase tail it is a complete, valid compiled plan -- so the optimizer
/// can no longer end a run with nothing to report.
///
/// It used to. The compiled task prices every preference into the goal and
/// rides a monitor block on every op, so its FIRST plan is far more expensive
/// to find than the hard goals' plan is: rovers-qualitative i9 spends 70k
/// evaluations (~3,600/s) and the whole wall without reaching the hard goal
/// once, while the classical ladder reaches it in 133 evaluations and 30 ms.
/// `metric_optimize` then returned `None` and the row read "unsolved" -- 46
/// of the 49 rows `ipc5-qual-pref` missed at 60 s, and all 11 that
/// `ipc5-simple-pref` missed, by the 2026-09-20 probe. SGPlan5's median on
/// those boards is under a second for exactly this reason: it finds a
/// feasible plan first and improves it second.
///
/// By default the seed is a FLOOR, not a bound: the B&B runs exactly as it
/// did (so every row that solved before solves to the same metric), and the
/// seed is what comes back only when the optimizer found nothing cheaper.
/// `FF_PREF_SEED_BOUND=1` additionally hands it to the B&B as its opening
/// incumbent; `FF_PREF_NO_SEED=1` is the 0.27 restore.
pub fn metric_optimize_seeded(
    task: &PackedTask,
    cost_fluent: usize,
    forgos: &[(usize, f64)],
    groups: &[Vec<u32>],
    folded_metric: bool,
    threads: usize,
    seed: Option<&[usize]>,
) -> Option<SeededResult> {
    let dbg = std::env::var("FF_RES_DEBUG").is_ok();
    let floor = seed.and_then(|prefix| close_seed(task, cost_fluent, forgos, prefix));
    if dbg {
        match (&floor, seed) {
            (Some((ops, cost)), _) => {
                eprintln!("[seed0] incumbent zero: {} ops, cost {cost}", ops.len())
            }
            (None, Some(_)) => eprintln!("[seed0] the hard-goal plan did not close; no floor"),
            (None, None) => {}
        }
    }
    // With the floor in hand and the wall already inside its report reserve
    // (the compiled task's grounding can take most of a wall by itself),
    // there is nothing the optimizer could finish: report the floor now.
    //
    // "Inside its reserve" is the easy case. The other is a wall mostly
    // SPENT getting here: an optimizer whose task took 40 s to ground will
    // not finish its own analysis in the 15 s left, and every second it
    // tries is a second of wall-blind work between the floor and its report.
    // More than two thirds of the wall gone at the door means do not open it.
    let late = match (
        crate::search::wall_remaining_secs(),
        crate::search::wall_elapsed_secs(),
    ) {
        (Some(rem), Some(spent)) => crate::search::rung_wallcap_on() && rem < 0.5 * spent,
        _ => false,
    };
    if floor.is_some() && (late || crate::search::wall_hard_expired()) {
        if dbg {
            eprintln!("[seed0] no wall left to optimize in; reporting incumbent zero");
        }
        return floor.map(|(ops, cost)| SeededResult {
            result: MetricResult {
                ops,
                cost,
                iterations: 0,
                proven: cost <= 0.0,
            },
            from_seed: true,
        });
    }
    let as_bound = std::env::var("FF_PREF_SEED_BOUND").is_ok();
    let optimized = metric_optimize_inner(
        task,
        cost_fluent,
        forgos,
        groups,
        folded_metric,
        threads,
        if as_bound { floor.clone() } else { None },
    );
    match (optimized, floor) {
        (Some(r), Some((_, c))) if r.cost <= c => Some(SeededResult {
            result: r,
            from_seed: false,
        }),
        (Some(r), None) => Some(SeededResult {
            result: r,
            from_seed: false,
        }),
        (_, Some((ops, cost))) => Some(SeededResult {
            result: MetricResult {
                ops,
                cost,
                iterations: 0,
                proven: cost <= 0.0,
            },
            from_seed: true,
        }),
        (None, None) => None,
    }
}

/// Replay a hard-goal prefix and close it with the phase tail: the complete
/// compiled plan and its cost, or `None` if any step of that fails to hold
/// (an incumbent that is not a valid plan must never exist).
pub fn close_seed(
    task: &PackedTask,
    cost_fluent: usize,
    forgos: &[(usize, f64)],
    prefix: &[usize],
) -> Option<(Vec<usize>, f64)> {
    let tail = build_phase_tail(task, forgos)?;
    let real_pos: Vec<u32> = task
        .goal_pos
        .iter()
        .copied()
        .filter(|&f| {
            !task.fact_names[f as usize]
                .to_ascii_uppercase()
                .starts_with("(P3")
        })
        .collect();
    let mut s = task.initial();
    for &oi in prefix {
        if !task.op_applicable(oi, &s) {
            return None;
        }
        s = task.apply(oi, &s);
    }
    if !task.goal_met_with(&s, &real_pos, &task.goal_num) {
        return None;
    }
    let tail_ops = apply_tail(task, &mut s, &tail)?;
    if !task.goal_met_with(&s, &task.goal_pos, &task.goal_num) {
        return None;
    }
    let mut ops = prefix.to_vec();
    ops.extend(tail_ops);
    let cost = plan_cost(task, &ops, cost_fluent);
    Some((ops, cost))
}

/// A plan for the HARD goals of `(domain, problem)`, as op display names --
/// the first half of incumbent zero, and deliberately independent of the
/// compiled task so it can be found BEFORE that task is grounded.
///
/// It comes from the classical ladder over the ORIGINAL pair, where grounding
/// reads every preference as true: that task has no collect/forgo goals and
/// no monitor block on its ops, which is the whole reason its first plan is
/// cheap. An empty vector is a real answer (the hard goal already holds --
/// every all-soft IPC-5 instance).
///
/// The ladder runs against the WHOLE remaining wall by default, because its
/// rungs are sliced in proportion to the wall they can see: handed 80 % of a
/// 60 s wall, EHC's quarter-slice is 12 s and rovers-qualitative i20 -- which
/// EHC solves at 14.6 s -- is handed down the ladder and lost. A hard-goal
/// search that fails has cost the optimizer nothing it could have used: the
/// compiled task is the same search made harder and ~10x dearer per state.
/// `FF_PREF_SEED_WALL_FRAC=<f>` (f < 1) caps it for experiments.
pub fn hard_goal_plan(
    domain: &Domain,
    problem: &Problem,
    threads: usize,
    cfg: SearchCfg,
) -> Option<Vec<String>> {
    hard_goal_plan_with_task(domain, problem, threads, cfg).0
}

/// [`hard_goal_plan`], keeping the grounded task for the polish ([`SeedTask`]).
pub fn hard_goal_plan_with_task(
    domain: &Domain,
    problem: &Problem,
    threads: usize,
    cfg: SearchCfg,
) -> (Option<Vec<String>>, Option<SeedTask>) {
    if std::env::var("FF_PREF_NO_SEED").is_ok() {
        return (None, None);
    }
    let dbg = std::env::var("FF_RES_DEBUG").is_ok();
    let t0 = crate::clock::Clock::now();
    let frac = crate::search::wall_frac_env("FF_PREF_SEED_WALL_FRAC", 1.0);
    let _seed_wall = (frac < 1.0)
        .then(crate::search::wall_remaining_secs)
        .flatten()
        .map(|rem| rem * (1.0 - frac))
        .and_then(crate::search::tighten_deadline);
    match crate::ground::ground(domain, problem, threads) {
        // A trivial hard goal (every goal a preference): the plan is empty,
        // and the task the polish wants is grounded by force.
        crate::ground::Outcome::GoalTrue => (
            Some(Vec::new()),
            crate::ground::ground_task(domain, problem, threads).map(|task| SeedTask {
                task,
                ground_secs: t0.elapsed_secs(),
            }),
        ),
        crate::ground::Outcome::Task(hard) => {
            let ground_secs = t0.elapsed_secs();
            // EHC is what finds this plan when anything does; it gets the
            // larger share of the wall here (see `SearchCfg::ehc_wall_frac`).
            let cfg = SearchCfg {
                ehc_wall_frac: Some(crate::search::wall_frac_env("FF_PREF_SEED_EHC_FRAC", 0.6)),
                ..cfg
            };
            let o = plan(&hard, threads, cfg, true, None);
            if dbg {
                eprintln!(
                    "[seed0] hard-goal ladder: {} in {} evals, {:.2} s",
                    if o.ops.is_some() { "plan" } else { "no plan" },
                    o.evaluated,
                    t0.elapsed_secs()
                );
            }
            let names = o.ops.map(|ops| {
                ops.into_iter()
                    .map(|oi| hard.op_display[oi].clone())
                    .collect()
            });
            (
                names,
                Some(SeedTask {
                    task: hard,
                    ground_secs,
                }),
            )
        }
        other => {
            if dbg {
                eprintln!(
                    "[seed0] hard-goal grounding gave no task ({}) after {:.2} s",
                    match &other {
                        crate::ground::Outcome::GoalFalse(why) => format!("goal false: {why}"),
                        crate::ground::Outcome::WallExhausted(why) => format!("wall: {why}"),
                        _ => "not a task".to_string(),
                    },
                    t0.elapsed_secs()
                );
            }
            (None, None)
        }
    }
}

/// Lift a [`hard_goal_plan`] into the compiled task as real-op ids -- what
/// [`metric_optimize_seeded`] takes as `seed`. A replay BY DISPLAY NAME:
/// precondition-preference variants share their action's name and are
/// mutually exclusive by construction ([`compile`]), so "the applicable op
/// of that name" is well defined; a step with no applicable namesake aborts
/// the lift.
///
/// The names may come from a task with FEWER monitors than `compiled` -- the
/// solve path plans the hard goals on the pair with its soft constraints
/// stripped (`constraints::hard_only_gated`) -- and that is safe by
/// construction: monitors ride ops as conditional effects and add no ops of
/// their own, and the one op the gate does add, `TRAJ-END`, exists iff the
/// pair has HARD constraints, which the stripped pair keeps.
pub fn lift_seed(compiled: &PackedTask, names: &[String]) -> Option<Vec<usize>> {
    let mut by_name: HashMap<&str, Vec<usize>> = HashMap::new();
    for (oi, name) in compiled.op_display.iter().enumerate() {
        by_name.entry(name.as_str()).or_default().push(oi);
    }
    let mut s = compiled.initial();
    let mut prefix = Vec::with_capacity(names.len());
    for name in names {
        let oi = by_name
            .get(name.as_str())?
            .iter()
            .copied()
            .find(|&oi| compiled.op_applicable(oi, &s))?;
        s = compiled.apply(oi, &s);
        prefix.push(oi);
    }
    Some(prefix)
}

/// [`hard_goal_plan`] then [`lift_seed`], for callers that already hold the
/// compiled task.
pub fn hard_goal_seed(
    domain: &Domain,
    problem: &Problem,
    compiled: &PackedTask,
    threads: usize,
    cfg: SearchCfg,
) -> Option<Vec<usize>> {
    hard_goal_seed_with_task(domain, problem, compiled, threads, cfg).0
}

/// [`hard_goal_seed`], keeping the grounded task for the polish.
pub fn hard_goal_seed_with_task(
    domain: &Domain,
    problem: &Problem,
    compiled: &PackedTask,
    threads: usize,
    cfg: SearchCfg,
) -> (Option<Vec<usize>>, Option<SeedTask>) {
    let (names, seed) = hard_goal_plan_with_task(domain, problem, threads, cfg);
    (names.and_then(|n| lift_seed(compiled, &n)), seed)
}

fn metric_optimize_inner(
    task: &PackedTask,
    cost_fluent: usize,
    forgos: &[(usize, f64)],
    groups: &[Vec<u32>],
    folded_metric: bool,
    threads: usize,
    // Incumbent zero as the B&B's OPENING incumbent (`FF_PREF_SEED_BOUND`);
    // `None` leaves every loop below byte-identical to 0.27.
    incumbent0: Option<(Vec<usize>, f64)>,
) -> Option<MetricResult> {
    const MAX_ITERS: usize = 10_000;
    let init = task.initial();

    // 1. SATISFACTION GUIDANCE (pure analysis, built before any search) — the
    // earlier "force-collect" variants all failed
    // because under delete-relaxation the free forgo action makes every preference
    // look reachable, so the heuristic was blind to satisfaction (see
    // docs/espc-preferences-spec.md). Instead, bias the B&B open list by a penalty
    // that counts preferences forgone in the CONCRETE state — this sees real
    // satisfaction and gives the search a gradient toward delivering, breaking the
    // all-forgo floor. (It still can't see the openstacks `stacks-avail` resource —
    // that needs the SAS+ partition + penalty loop — so it narrows, not closes, the
    // gap.) Built from each preference's P3COLLECT-i `phi` precondition.
    let phase_clock = crate::clock::Clock::now();
    let phase_dbg = std::env::var("FF_RES_DEBUG").is_ok();
    let phase = |name: &str| {
        if phase_dbg {
            eprintln!("[p3] {name}: +{:.2} s", phase_clock.elapsed_secs());
        }
    };
    let mut sat = build_sat_guidance(task, forgos);
    phase("sat guidance");
    // Resource-aware guidance foundation: detect any renewable "counter" resource
    // the delete-relaxed heuristic is blind to (e.g. openstacks' stacks-avail).
    // The occupancy penalty in SatGuidance is OFF by default — see
    // RES_WEIGHT_DEFAULT for why a soft penalty can't crack openstacks; this stays
    // as the substrate for capacity-aware scheduling. Empty (no-op) on domains
    // with no such resource. Tunable via FF_RES_WEIGHT / FF_RES_THRESH.
    sat.res = crate::resource::detect_resources(task, groups, &task.init_bits);
    if !sat.res.is_empty() {
        sat.res_weight = std::env::var("FF_RES_WEIGHT")
            .ok()
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(RES_WEIGHT_DEFAULT);
        sat.res_thresh = std::env::var("FF_RES_THRESH")
            .ok()
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(0);
        if std::env::var("FF_RES_DEBUG").is_ok() {
            let caps: Vec<usize> = sat.res.iter().map(|r| r.members.len() - 1).collect();
            eprintln!(
                "[C3] {} renewable resource(s), capacities {:?}; w={} thresh={}",
                sat.res.len(),
                caps,
                sat.res_weight,
                sat.res_thresh
            );
        }
    }

    // ESPC make-deadline guidance. Penalizes once-only conditional achievements
    // that fire without delivering (openstacks: a product made while its orders
    // still wait — a permanently locked metric loss the delete-relaxed RPG is blind
    // to). Built unconditionally (pure analysis, inert on domains without the
    // structure); only the heap WEIGHT is gated, so the default path stays
    // bit-identical until a flag is set.
    phase("resources");
    sat.deadline = build_deadline_guidance(task, forgos);
    phase("deadline guidance");
    // The analysis above is wall-blind and, on the widest tasks, most of a
    // wall long (storage-qualitative i20: 37k live preference instances).
    // A search opened after the wall is work nobody can collect.
    if crate::search::wall_hard_expired() {
        return None;
    }
    let refine_cfg = SearchCfg::from_weights(1.0, 5.0, Some(300_000));
    // Cost-aware open-list ordering (see `SearchCfg::w_c`) — experimental,
    // default OFF everywhere: the sweep that was meant to pick a folded-metric
    // default found it collapses rovers instead (see COST_WEIGHT_FOLDED_DEFAULT
    // for the measured post-mortem). `FF_PREF_COST_WEIGHT` enables it for
    // experiments on either metric loop.
    let cost_w = std::env::var("FF_PREF_COST_WEIGHT")
        .ok()
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(if folded_metric {
            COST_WEIGHT_FOLDED_DEFAULT
        } else {
            0.0
        });

    // FULL ESPC (FF_ESPC): an adaptive per-trigger penalty-resolution outer loop.
    // It re-solves under fixed penalties, raises the penalty on triggers whose
    // deliveries were missed, and keeps the best plan as an anytime incumbent,
    // terminating at a saddle point / stall / budget. Auto-tunes the penalty per
    // instance (no manual weight) and never claims optimality. See `crate::espc`
    // and docs/espc-preferences-spec.md. Seeded by the same compiled-goal EHC
    // pass as always — this branch is deliberately untouched by the closure path.
    if crate::features::espc() && !sat.deadline.is_empty() {
        let mut best: Option<(Vec<usize>, f64)> = None;
        let first = plan(
            task,
            threads,
            SearchCfg::from_weights(1.0, 5.0, Some(1_500_000)),
            true,
            None,
        );
        if let Some(ops) = first.ops {
            let cost = plan_cost(task, &ops, cost_fluent);
            if cost <= 0.0 {
                return Some(MetricResult {
                    ops,
                    cost,
                    iterations: 0,
                    proven: true,
                });
            }
            best = Some((ops, cost));
        }
        if let Some((ops, cost)) = incumbent0.clone() {
            if best.as_ref().map_or(true, |(_, c)| cost < *c) {
                best = Some((ops, cost));
            }
        }
        let part = build_espc_partition(task, forgos, groups, &sat);
        return crate::espc::espc_optimize(
            task,
            cost_fluent,
            &mut sat,
            best.clone(),
            part,
            threads,
            refine_cfg,
        )
        .map(|r| MetricResult {
            ops: r.ops,
            cost: r.cost,
            iterations: r.iterations,
            proven: false, // anytime: a saddle point is not a global-optimality proof
        })
        .or_else(|| {
            best.map(|(ops, cost)| MetricResult {
                ops,
                cost,
                iterations: 0,
                proven: false,
            })
        });
    }

    // Phase-0 lever (OFF by default): a FIXED deadline penalty for manual sweeps /
    // ablation. With it unset the heap key is bit-identical to the non-ESPC path.
    if !sat.deadline.is_empty() {
        sat.deadline_weight = std::env::var("FF_DEADLINE_WEIGHT")
            .ok()
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(0);
        if std::env::var("FF_RES_DEBUG").is_ok() {
            eprintln!(
                "[ESPC] {} deadline pair(s), fixed lambda={}",
                sat.deadline.len(),
                sat.deadline_weight
            );
        }
    }

    // 2. EXACT-CLOSURE METRIC SEARCH (the default for pure-preference metrics):
    // search REAL states only and close the preference bookkeeping with the
    // exact phase tail, instead of searching a hard goal made of hundreds/
    // thousands of `P3COLLECTED-i` facts with a satisfaction-blind heuristic
    // (the storage p03+ wall, and the tpp budget sink). Precondition-preference
    // variant costs on real ops are fine — they accrue in `g`, which the
    // acceptance test sums with the closure exactly. What is NOT routed here is
    // FOLDED numeric metrics (rovers' mirrored traverse costs) route here TOO
    // since 0.5: the 0.4.0 verdict that the closure search measures worse on
    // them (tiny-epsilon tightening churn to MAX_ITERS, a poorer incumbent
    // than the EHC seed) was an artifact of first-improvement restarts — with
    // anytime sweeps the closure path dominates the legacy B&B on every
    // rovers instance (p01 935.3→811.3 ties SGPlan5, p04 485.5→418.7 and p06
    // 664.6→655.7 beat it, p05 483.6 ties; the domain flips to a lead under
    // both quality conventions). `FF_PREF_NUMLEGACY=1` restores the pre-0.5
    // split (folded → legacy); `FF_PREF_COMPILED=1` routes EVERYTHING legacy.
    // Also falls back when the closure search cannot produce an incumbent.
    let numlegacy = folded_metric && std::env::var("FF_PREF_NUMLEGACY").is_ok();
    if !forgos.is_empty() && !numlegacy && std::env::var("FF_PREF_COMPILED").is_err() {
        if let Some(tail) = build_phase_tail(task, forgos) {
            if let Some(r) = metric_optimize_closure(
                task,
                cost_fluent,
                forgos,
                &tail,
                &sat,
                groups,
                threads,
                refine_cfg.with_cost_weight(cost_w),
                incumbent0.clone(),
            ) {
                return Some(r);
            }
        }
    }

    // 3. LEGACY compiled-goal path: EHC seed on the full compiled goal, then the
    // bounded polish B&B from the incumbent. Reached only via `FF_PREF_COMPILED=1`
    // or the closure fallback above. The tightening loop shares the closure
    // path's deterministic eval-count budget and capped-failure escalation
    // (see `metric_optimize_closure`); the 1.5M EHC seed stays outside the
    // budget, mirroring the closure path's free init-tail incumbent.
    if crate::search::wall_hard_expired() {
        // The closure path ran out of WALL, not of ideas: the legacy seed
        // below is a fresh 1.5M-eval ladder nobody has time for.
        return None;
    }
    let mut bound = f64::INFINITY;
    let mut best: Option<(Vec<usize>, f64)> = None;
    let mut iterations = 0;
    let mut proven = false;
    let first = plan(
        task,
        threads,
        SearchCfg::from_weights(1.0, 5.0, Some(1_500_000)),
        true,
        None,
    );
    if let Some(ops) = first.ops {
        let cost = plan_cost(task, &ops, cost_fluent);
        if cost <= 0.0 {
            return Some(MetricResult {
                ops,
                cost,
                iterations: 0,
                proven: true,
            });
        }
        bound = cost;
        best = Some((ops, cost));
    }
    if let Some((ops, cost)) = incumbent0 {
        if cost < bound {
            if cost <= 0.0 {
                return Some(MetricResult {
                    ops,
                    cost,
                    iterations: 0,
                    proven: true,
                });
            }
            bound = cost;
            best = Some((ops, cost));
        }
    }

    // FORGO-AWARE SECOND SEED (completion pricing) — experimental, opt-in via
    // `FF_PREF_SEED=1`, default OFF after measuring NEUTRAL (2026-07): the
    // idea is to price what a preference COSTS to deliver (the relaxation is
    // blind to it — on rovers a forced traverse round-trip can cost more than
    // the preference's weight, and prefix-cost ordering `w_c` was a measured
    // dead end because cost only grows along a path). Estimate each
    // preference's delivery cost with a cost-aware relaxed plan from the
    // initial state (`heuristic::relaxed_plan_cost`), pre-forgo any preference
    // whose estimate exceeds its weight (forbid its P3COLLECT ops) in ONE
    // extra seeded solve, and keep the cheaper of the two incumbents.
    // MEASURED: on rovers the estimates fire correctly (p01: est 157 vs
    // weight 76.5 → pre-forgo) but the plain EHC seed already lands at the
    // same incumbent cost, and final metrics are identical with the seed on
    // or off (p01–p08). The residual rovers gap lives in the B&B's reachable
    // trade curve, not the seed bound — the diversified restart ladder is
    // what moved it (p04 559.9 → 485.5). Machinery kept for experiments;
    // a wrong estimate can never hurt quality (min of both seeds).
    if !forgos.is_empty() && std::env::var("FF_PREF_SEED").is_ok() {
        let mut sc = crate::heuristic::Scratch::new(task);
        let collect = collect_ops(task);
        let mut banned: Vec<bool> = vec![false; task.n_ops];
        let mut any = false;
        for (i, (_, weight)) in forgos.iter().enumerate() {
            let Some(ops_i) = collect.get(&i) else {
                continue;
            };
            // completion estimate = the cheapest disjunct's relaxed-plan cost
            let mut est = f64::INFINITY;
            for &oi in ops_i {
                let pos: Vec<u32> = task
                    .pre_pos
                    .slice(oi)
                    .iter()
                    .copied()
                    .filter(|&f| {
                        !task.fact_names[f as usize]
                            .to_ascii_uppercase()
                            .starts_with("(P3")
                    })
                    .collect();
                let c = crate::heuristic::relaxed_plan_cost(
                    task,
                    &mut sc,
                    &init.bits,
                    &init.fv,
                    &init.fdef,
                    &pos,
                    task.pre_num.slice(oi),
                    cost_fluent,
                )
                .unwrap_or(f64::INFINITY);
                est = est.min(c);
            }
            if std::env::var("FF_RES_DEBUG").is_ok() {
                eprintln!("[seed] pref {i}: completion est {est:.1} vs weight {weight:.1}");
            }
            if est > *weight {
                for &oi in ops_i {
                    banned[oi] = true;
                }
                any = true;
            }
        }
        if any {
            let (seeded, _evaluated) = crate::search::solve_subgoal_guided(
                task,
                &init,
                &task.goal_pos,
                &task.goal_num,
                &banned,
                threads,
                SearchCfg::from_weights(1.0, 5.0, Some(1_500_000)),
                None,
            );
            if std::env::var("FF_RES_DEBUG").is_ok() {
                let c = seeded.as_ref().map(|o| plan_cost(task, o, cost_fluent));
                eprintln!("[seed] seeded solve: {c:?} vs EHC incumbent {bound:.1}");
            }
            if let Some(ops) = seeded {
                let cost = plan_cost(task, &ops, cost_fluent);
                if cost < bound {
                    if cost <= 0.0 {
                        return Some(MetricResult {
                            ops,
                            cost,
                            iterations: 0,
                            proven: true,
                        });
                    }
                    bound = cost;
                    best = Some((ops, cost));
                }
            }
        }
    }
    let budget = pref_eval_budget();
    let no_escalate = std::env::var("FF_PREF_NO_ESCALATE").is_ok();
    // Anytime in-sweep tightening + the diversified restart ladder, exactly as
    // in the closure loop (acceptance here is plain `final cost < bound` — no
    // closure term). Same hatches (`FF_PREF_GREEDY`, `FF_PREF_NO_RESTARTS`).
    const PROFILES: &[(f64, f64)] = &[(1.0, 2.0), (1.0, 8.0), (2.0, 3.0), (0.0, 1.0)];
    let anytime = std::env::var("FF_PREF_GREEDY").is_err();
    let restarts = anytime && std::env::var("FF_PREF_NO_RESTARTS").is_err();
    // RWA* (0.31 Lane E probe, see `rwa_schedule`): the default sweep's
    // weight steps down the schedule on every improvement.
    let rwa = rwa_schedule();
    let mut rwa_step = 0usize;
    let mut spent = 0usize;
    let mut escalated = false;
    let mut rung = 0usize;
    while iterations < MAX_ITERS && spent < budget {
        // A sweep opened after the wall is work nobody can collect (0.28):
        // each one still pays a root evaluation on the compiled task, and a
        // ladder of them is what stood between the deadline and the report.
        if crate::search::wall_hard_expired() {
            break;
        }
        iterations += 1;
        let cap = if escalated {
            budget - spent
        } else if rung > 0 {
            // Half-size diversification rungs — see the closure loop.
            (refine_cfg.max_eval / 2).min(budget - spent)
        } else {
            refine_cfg.max_eval.min(budget - spent)
        };
        let iter_cfg = if rung == 0 {
            match &rwa {
                Some(sched) => rwa_cfg(refine_cfg.with_cost_weight(cost_w), sched, rwa_step, cap),
                None => SearchCfg {
                    max_eval: cap,
                    anytime,
                    ..refine_cfg.with_cost_weight(cost_w)
                },
            }
        } else {
            let (wg, wh) = PROFILES[rung - 1];
            SearchCfg {
                max_eval: cap,
                anytime,
                ..SearchCfg::from_weights(wg, wh, Some(cap)).with_cost_weight(cost_w)
            }
        };
        let (opt, evaluated, capped) = solve_subgoal_bounded(
            task,
            &init,
            &task.goal_pos,
            &task.goal_num,
            cost_fluent,
            bound,
            threads,
            iter_cfg,
            Some(&sat),
        );
        spent += evaluated;
        // Snapshot the rung that ran: the match below re-arms the ladder
        // before narrating an improvement.
        let (ran_rung, ran_escalated) = (rung, escalated);
        let narrate = |outcome: Option<f64>| {
            bnb_narrate(
                "legacy",
                iterations,
                &iter_cfg,
                ran_rung,
                ran_escalated,
                rwa.as_ref().map(|_| rwa_step),
                bound,
                outcome,
                evaluated,
                capped,
                spent,
                budget,
            )
        };
        match opt {
            Some(ops) => {
                escalated = false;
                rung = 0; // an improvement re-arms the ladder
                let cost = plan_cost(task, &ops, cost_fluent);
                narrate(Some(cost));
                best = Some((ops, cost));
                if cost <= 0.0 {
                    proven = true; // cannot beat zero cost
                    break;
                }
                bound = cost; // next plan must be strictly cheaper (prune cost >= bound)
                if let Some(sched) = &rwa {
                    // RWA*: restart one step lower on the schedule.
                    rwa_step = (rwa_step + 1).min(sched.len() - 1);
                }
            }
            None => {
                narrate(None);
                // A capped failure is inconclusive: diversify the open-list
                // order first (same bound, different region), then retry the
                // same bound with all remaining budget (see the closure
                // loop's rationale). Proven optimal IFF a retry-exempt
                // failure exhausted the space un-capped.
                if capped && !no_escalate {
                    if restarts && rung < PROFILES.len() && budget > spent {
                        rung += 1;
                        continue;
                    }
                    if budget.saturating_sub(spent) > cap {
                        escalated = true;
                        rung = 0;
                        continue;
                    }
                }
                proven = !capped;
                break;
            }
        }
    }
    best.map(|(ops, cost)| MetricResult {
        ops,
        cost,
        iterations,
        proven,
    })
}

/// The shared deterministic tightening budget (evaluated-state count) for both
/// metric B&B loops — never wall-clock, so results are thread-independent.
fn pref_eval_budget() -> usize {
    std::env::var("FF_PREF_EVAL_BUDGET")
        .ok()
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(2_000_000)
}

/// RESTARTING WEIGHTED A* over the compiled task (0.31 Lane E's probe;
/// Richter, Thayer & Ruml ICAPS 2010, `docs/papers/richter-etal-2010-
/// joy-of-forgetting.pdf`): `FF_PREF_RWA=1` arms the default weight
/// schedule, `FF_PREF_RWA=5,3,2,1.5,1` a schedule of the caller's. `None`
/// (unset, empty, `0`) leaves both loops byte-identical.
///
/// What it changes, and what it keeps. Every sweep of the B&B already
/// starts at the root (`solve_*_bounded` rebuild from `task.initial()`),
/// so "restart" is free; what the loops do today on an IMPROVEMENT is the
/// opposite of the paper — the in-sweep anytime drain keeps the stale
/// open list, and the stall ladder re-arms to the DEFAULT weight (5) on
/// every improvement, so the weight never comes down. Under the schedule a
/// sweep returns on its first improving plan (`anytime` off), and the next
/// sweep restarts from the root one step LOWER on the schedule: greedy
/// first for a fast incumbent, then progressively nearer A* for the plan
/// the greedy ordering walked past. The stall ladder (`PROFILES`, half-cap
/// rungs under the same bound) and the final escalation stay as they are;
/// an RWA* sweep is the `rung == 0` shape. The paper's second half — a
/// heuristic cache across restarts — has nothing to attach to (no h cache
/// exists in `search_from`); the probe reads whether the restart alone
/// moves the ten worst trucks/tpp cells (roadmap-0.31.md, Lane E's
/// groundwork read) before anyone builds one.
///
/// The schedule is clamped at its last entry: once there, every further
/// improvement restarts at that weight.
fn rwa_schedule() -> Option<Vec<f64>> {
    const DEFAULT: [f64; 5] = [5.0, 3.0, 2.0, 1.5, 1.0];
    let v = std::env::var("FF_PREF_RWA").ok()?;
    let v = v.trim();
    if v.is_empty() || v == "0" {
        return None;
    }
    if v == "1" || v.eq_ignore_ascii_case("on") {
        return Some(DEFAULT.to_vec());
    }
    let parsed: Vec<f64> = v
        .split(',')
        .filter_map(|s| s.trim().parse::<f64>().ok())
        .filter(|w| w.is_finite() && *w > 0.0)
        .collect();
    Some(if parsed.is_empty() {
        DEFAULT.to_vec()
    } else {
        parsed
    })
}

/// The `rung == 0` sweep config under the RWA* schedule: `base`'s every
/// other field (cost weight, h_cost, pref_ops, …), the schedule's weight
/// at `step` as w_h over w_g = 1, first-improvement acceptance.
fn rwa_cfg(base: SearchCfg, schedule: &[f64], step: usize, cap: usize) -> SearchCfg {
    let w = schedule[step.min(schedule.len() - 1)];
    let weights = SearchCfg::from_weights(1.0, w, Some(cap));
    SearchCfg {
        w_g: weights.w_g,
        w_h: weights.w_h,
        max_eval: cap,
        anytime: false,
        ..base
    }
}

/// `FF_RES_DEBUG` narration of one B&B sweep — the probe's eyes: which
/// ordering ran, against what bound, and what it brought back.
#[allow(clippy::too_many_arguments)]
fn bnb_narrate(
    loop_name: &str,
    iteration: usize,
    cfg: &SearchCfg,
    rung: usize,
    escalated: bool,
    rwa_step: Option<usize>,
    bound: f64,
    outcome: Option<f64>,
    evaluated: usize,
    capped: bool,
    spent: usize,
    budget: usize,
) {
    if std::env::var("FF_RES_DEBUG").is_err() {
        return;
    }
    let order = match rwa_step {
        Some(s) if rung == 0 => format!("rwa step {s}"),
        _ if rung == 0 => "default".to_string(),
        _ => format!("profile {rung}"),
    };
    eprintln!(
        "[bnb/{loop_name}] sweep {iteration}: {order} w_h/w_g={:.2}{} bound {bound:.3} -> {} ({evaluated} evals{}, spent {spent}/{budget})",
        cfg.w_h as f64 / cfg.w_g.max(1) as f64,
        if escalated { " ESCALATED" } else { "" },
        match outcome {
            Some(c) => format!("plan cost {c:.3}"),
            None => "none".to_string(),
        },
        if capped { ", capped" } else { "" },
    );
}

/// Each preference's DNF disjunct fact-sets: the `P3COLLECT-i` ops' non-P3
/// positive precondition facts, one set per disjunct — the same extraction
/// the guidance and the seeds use, exposed once for the selection layer.
fn pref_dnf(
    task: &PackedTask,
    forgos: &[(usize, f64)],
) -> crate::hash::FxHashMap<usize, Vec<Vec<u32>>> {
    let collect = collect_ops(task);
    let mut dnf: crate::hash::FxHashMap<usize, Vec<Vec<u32>>> = crate::hash::FxHashMap::default();
    for (i, _) in forgos.iter().enumerate() {
        let Some(ops_i) = collect.get(&i) else {
            continue;
        };
        let djs: Vec<Vec<u32>> = ops_i
            .iter()
            .filter(|&&oi| task.pre_num.slice(oi).is_empty())
            .map(|&oi| {
                task.pre_pos
                    .slice(oi)
                    .iter()
                    .copied()
                    .filter(|&f| {
                        !task.fact_names[f as usize]
                            .to_ascii_uppercase()
                            .starts_with("(P3")
                    })
                    .collect()
            })
            .collect();
        if !djs.is_empty() {
            dnf.insert(i, djs);
        }
    }
    dnf
}

/// SELECTION SEED (0.6 headline; docs/forensics-tpp.md): solve the
/// preference-subset selection EXACTLY (`crate::selection`), then plan to the
/// chosen facts as one concrete hard-goal target — coordination the h-guided
/// search structurally cannot discover (goods5 held at L2 purely so goods6
/// can match it). Joint reachability is not guaranteed by the model, so a
/// failed target attempt BANS the chosen fact with the costliest relaxed
/// completion (the best deterministic culprit guess), re-selects, and retries
/// — bounded by `MAX_REPAIRS` and its budget slice. Returns the incumbent
/// candidate plus the selection BOUND (admissible: `final == bound` proves
/// optimality). Charged to the caller's deterministic budget.
type SeedOutcome = (Option<(Vec<usize>, f64)>, Option<f64>, usize);

#[allow(clippy::too_many_arguments)]
fn selection_seed(
    task: &PackedTask,
    cost_fluent: usize,
    groups: &[Vec<u32>],
    forgos: &[(usize, f64)],
    tail: &PhaseTail,
    p3_mask: &[bool],
    threads: usize,
    cfg: SearchCfg,
    budget: usize,
) -> SeedOutcome {
    // ONE joint attempt: per-fact unreachability is fully handled by the
    // probes BEFORE the attempt (tpp's supply caps), and a target that is
    // jointly infeasible despite clean probes fails for reasons no ban or
    // core-subset retry repairs (both measured: storage's counting
    // infeasibility, trucks' shared-timeline scheduling — the retry only
    // added wall time, p08 213 s → 341 s, and changed nothing).
    const MAX_REPAIRS: usize = 8;
    let dbg = std::env::var("FF_RES_DEBUG").is_ok();
    let weights: Vec<f64> = forgos.iter().map(|&(_, w)| w).collect();
    let dnf = pref_dnf(task, forgos);
    let init = task.initial();
    let real_goals: Vec<u32> = task
        .goal_pos
        .iter()
        .copied()
        .filter(|&f| {
            !task.fact_names[f as usize]
                .to_ascii_uppercase()
                .starts_with("(P3")
        })
        .collect();
    let mut banned: crate::hash::FxHashSet<u32> = crate::hash::FxHashSet::default();
    let mut spent = 0usize;
    let seed_slice = budget / 4;
    // Singleton pre-probe cap: an actually-reachable end-state fact on these
    // domains solves in hundreds of evals; a supply-capped one exhausts. A
    // capped probe is INCONCLUSIVE unreachability but conclusive "too hard
    // to be a seed target" — banning it only weakens the seed, never the
    // final result (min-incumbent).
    const PROBE_CAP: usize = 5_000;
    let mut probed: crate::hash::FxHashMap<u32, bool> = crate::hash::FxHashMap::default();
    let mut bound_out = None;
    for round in 0..=MAX_REPAIRS {
        if crate::search::wall_hard_expired() {
            break;
        }
        let Some(sel) = crate::selection::select(task, groups, &weights, &dnf, &banned) else {
            break;
        };
        if sel.capped {
            // Node-capped DFS: best-found assignment, not the model optimum —
            // neither a trustworthy target nor an admissible bound. Skip the
            // whole layer rather than burn the seed slice on a junk target
            // (measured: storage p08, 83 → 104).
            if dbg {
                eprintln!("[sel] skip: selection DFS node-capped");
            }
            return (None, None, spent);
        }
        if round == 0 {
            bound_out = Some(sel.bound); // the un-banned bound is the admissible one
        }
        // Pre-probe every chosen fact not yet true at init; ban the suspects.
        let mut newly_banned = false;
        let chosen_facts: Vec<u32> = {
            let mut v: Vec<u32> = sel
                .chosen
                .iter()
                .flat_map(|(_, fs)| fs.iter().copied())
                .filter(|&f| !crate::bitset::test(&init.bits, f as usize))
                .collect();
            v.sort_unstable();
            v.dedup();
            v
        };
        for &f in &chosen_facts {
            if spent >= seed_slice || crate::search::wall_hard_expired() {
                break;
            }
            let ok = *probed.entry(f).or_insert_with(|| {
                let (ops, evaluated) = crate::search::solve_subgoal_guided(
                    task,
                    &init,
                    &[f],
                    &[],
                    p3_mask,
                    threads,
                    SearchCfg {
                        max_eval: PROBE_CAP,
                        ..cfg
                    },
                    None,
                );
                spent += evaluated;
                ops.is_some()
            });
            if !ok && banned.insert(f) {
                newly_banned = true;
                if dbg {
                    eprintln!("[sel] probe bans {}", task.fact_names[f as usize]);
                }
            }
        }
        if newly_banned {
            continue; // re-select under the new bans before attempting a target
        }
        // Joint target attempt with the remaining slice.
        let mut target: Vec<u32> = real_goals.clone();
        target.extend(chosen_facts.iter().copied());
        target.sort_unstable();
        target.dedup();
        if target.is_empty() || spent >= seed_slice {
            break;
        }
        let stage_cfg = SearchCfg {
            max_eval: cfg.max_eval.min(seed_slice - spent),
            ..cfg
        };
        let (ops, evaluated) = crate::search::solve_subgoal_guided(
            task,
            &init,
            &target,
            &task.goal_num,
            p3_mask,
            threads,
            stage_cfg,
            None,
        );
        spent += evaluated;
        match ops {
            Some(mut ops) => {
                let mut s = init.clone();
                for &oi in &ops {
                    s = task.apply(oi, &s);
                }
                let Some(tail_ops) = apply_tail(task, &mut s, tail) else {
                    break;
                };
                ops.extend(tail_ops);
                if !task.goal_met_with(&s, &task.goal_pos, &task.goal_num) {
                    break;
                }
                let cost = plan_cost(task, &ops, cost_fluent);
                if dbg {
                    eprintln!(
                        "[sel] round {round}: target of {} facts reached, cost {cost} \
                         (selection bound {:.1}), {spent} evals",
                        target.len(),
                        sel.bound
                    );
                }
                return (Some((ops, cost)), bound_out, spent);
            }
            None => {
                // Joint failure with individually-probed facts = interaction
                // the model cannot express (counting/scheduling). No repair
                // helps (measured); give up and keep the loop's full budget.
                if dbg {
                    eprintln!("[sel] round {round}: joint target failed; no seed");
                }
                break;
            }
        }
    }
    if dbg {
        eprintln!("[sel] no reachable selection target ({spent} evals spent)");
    }
    (None, bound_out, spent)
}

/// PARTITIONED CLOSURE SEED — ESPC increment 3, generalized past deadline
/// pairs: compose a high-quality incumbent from per-component stages BEFORE
/// the monolithic tightening loop runs. Measured motivation: the remaining
/// tpp/pathways/trucks tails are DIRECTION-bound (identical metrics at 4× the
/// eval budget), so the fix is a structurally different plan constructor, not
/// more budget. The construction:
///
/// 1. Candidate selection — for every unsatisfied preference, price its
///    cheapest positive disjunct with a cost-aware relaxed plan from the
///    initial state (`heuristic::relaxed_plan_cost`); keep it iff the estimate
///    does not exceed its violation weight (deliverable at a profit). Real
///    hard-goal facts enter as MANDATORY candidates.
/// 2. Components — union-find over the candidates' facts through the
///    invariant-synthesis mutex variables (two candidates interact iff their
///    facts share a variable; ungrouped facts are private). Needs ≥ 2
///    components to differ from the monolithic path.
/// 3. Composition — one P3-masked, satisfaction-guided stage per component on
///    the evolving state (deterministic order: min fact id). Mandatory facts
///    of DONE components are protected (ops deleting them are forbidden). An
///    infeasible stage drops its priciest optional preference and retries;
///    a stage that cannot even meet its mandatory facts aborts the seed.
/// 4. The exact phase tail closes the bookkeeping and the composed plan
///    becomes the tightening loop's starting incumbent iff it beats the
///    init-tail one. Stage evals are charged against the SAME deterministic
///    budget the loop spends.
///
/// `FF_PREF_MONO=1` disables the composed seed (monolithic path, bit-compat).
#[allow(clippy::too_many_arguments)]
fn compose_pref_seed(
    task: &PackedTask,
    cost_fluent: usize,
    groups: &[Vec<u32>],
    forgos: &[(usize, f64)],
    tail: &PhaseTail,
    sat: &SatGuidance,
    p3_mask: &[bool],
    threads: usize,
    cfg: SearchCfg,
    budget: usize,
) -> Option<(Vec<usize>, f64, usize)> {
    use crate::types::eval_numpre;
    let init = task.initial();
    let mut spent = 0usize;

    // 1. Candidates: mandatory real goals + profitably-satisfiable preferences.
    struct Cand {
        pos: Vec<u32>,
        num: Vec<crate::types::NumPre>,
        est: f64,
        value: f64, // weight - est (mandatory: +inf); the mutex-conflict tiebreak
        mandatory: bool,
    }
    let mut cands: Vec<Cand> = Vec::new();
    for &g in task.goal_pos.iter().filter(|&&f| {
        !task.fact_names[f as usize]
            .to_ascii_uppercase()
            .starts_with("(P3")
    }) {
        cands.push(Cand {
            pos: vec![g],
            num: Vec::new(),
            est: 0.0,
            value: f64::INFINITY,
            mandatory: true,
        });
    }
    let collect = collect_ops(task);
    let mut sc = crate::heuristic::Scratch::new(task);
    for (i, _) in forgos.iter().enumerate() {
        let Some(ops_i) = collect.get(&i) else {
            continue;
        };
        let weight = forgos[i].1;
        let mut cheapest: Option<(Vec<u32>, Vec<crate::types::NumPre>, f64)> = None;
        let mut already = false;
        for &oi in ops_i {
            let pos: Vec<u32> = task
                .pre_pos
                .slice(oi)
                .iter()
                .copied()
                .filter(|&f| {
                    !task.fact_names[f as usize]
                        .to_ascii_uppercase()
                        .starts_with("(P3")
                })
                .collect();
            let num = task.pre_num.slice(oi).to_vec();
            let true_now = pos
                .iter()
                .all(|&f| crate::bitset::test(&init.bits, f as usize))
                && num
                    .iter()
                    .all(|np| eval_numpre(np, &init.fv, &init.fdef) == Some(true));
            if true_now {
                already = true; // phi holds at init: nothing to chase
                break;
            }
            let est = crate::heuristic::relaxed_plan_cost(
                task,
                &mut sc,
                &init.bits,
                &init.fv,
                &init.fdef,
                &pos,
                &num,
                cost_fluent,
            )
            .unwrap_or(f64::INFINITY);
            if cheapest.as_ref().map_or(true, |(_, _, c)| est < *c) {
                cheapest = Some((pos, num, est));
            }
        }
        if already {
            continue;
        }
        if let Some((pos, num, est)) = cheapest {
            if est <= weight && !pos.is_empty() {
                cands.push(Cand {
                    pos,
                    num,
                    est,
                    value: weight - est,
                    mandatory: false,
                });
            }
        }
    }
    let dbg = std::env::var("FF_RES_DEBUG").is_ok();
    if cands.len() < 2 {
        if dbg {
            eprintln!("[seed3] skip: {} candidate(s)", cands.len());
        }
        return None;
    }

    let mut var_of: crate::hash::FxHashMap<u32, usize> = crate::hash::FxHashMap::default();
    for (gi, g) in groups.iter().enumerate() {
        for &f in g {
            var_of.insert(f, gi);
        }
    }

    // 1b. Mutex-conflict pruning: two OPTIONAL candidates claiming DIFFERENT
    // facts of the same mutex group are jointly unsatisfiable at the end
    // (tpp's per-goods `stored g level1..4` ladder — at most one level holds),
    // so a stage goal containing both is infeasible by construction and only
    // burns budget. Keep the best-value claimant per (group, distinct-fact)
    // conflict; the tail forgoes the dropped ones. Deterministic (groups in
    // index order, min-index tiebreak). Mandatory candidates always win.
    {
        let mut claimed: crate::hash::FxHashMap<usize, (u32, usize)> =
            crate::hash::FxHashMap::default();
        let mut drop = vec![false; cands.len()];
        for ci in 0..cands.len() {
            for k in 0..cands[ci].pos.len() {
                let f = cands[ci].pos[k];
                let Some(&gi) = var_of.get(&f) else { continue };
                match claimed.entry(gi) {
                    std::collections::hash_map::Entry::Vacant(e) => {
                        e.insert((f, ci));
                    }
                    std::collections::hash_map::Entry::Occupied(mut o) => {
                        let (held_f, held_ci) = *o.get();
                        if held_f == f || drop[held_ci] {
                            if drop[held_ci] {
                                o.insert((f, ci));
                            }
                            continue; // same fact: compatible
                        }
                        // Different facts of one group: keep the better value.
                        let (a, b) = (held_ci, ci);
                        let better_b = cands[b].value.partial_cmp(&cands[a].value)
                            == Some(std::cmp::Ordering::Greater);
                        if better_b {
                            drop[a] = true;
                            o.insert((f, b));
                        } else {
                            drop[b] = true;
                        }
                    }
                }
            }
        }
        let before = cands.len();
        let mut keep = drop.iter().map(|d| !d);
        cands.retain(|_| keep.next().unwrap());
        if dbg && cands.len() != before {
            eprintln!(
                "[seed3] mutex pruning: {before} -> {} candidate(s)",
                cands.len()
            );
        }
        if cands.len() < 2 {
            return None;
        }
    }

    // 2. Union-find through mutex variables.
    let var = |f: u32| var_of.get(&f).copied().unwrap_or(groups.len() + f as usize);
    let mut uf: Vec<usize> = (0..cands.len()).collect();
    fn find(uf: &mut [usize], mut x: usize) -> usize {
        while uf[x] != x {
            uf[x] = uf[uf[x]];
            x = uf[x];
        }
        x
    }
    let mut owner: crate::hash::FxHashMap<usize, usize> = crate::hash::FxHashMap::default();
    for (ci, cand) in cands.iter().enumerate() {
        for &f in &cand.pos {
            let v = var(f);
            match owner.entry(v) {
                std::collections::hash_map::Entry::Occupied(o) => {
                    let a = find(&mut uf, ci);
                    let b = find(&mut uf, *o.get());
                    uf[a.max(b)] = a.min(b);
                }
                std::collections::hash_map::Entry::Vacant(e) => {
                    e.insert(ci);
                }
            }
        }
    }
    let mut comp_of: crate::hash::FxHashMap<usize, Vec<usize>> = crate::hash::FxHashMap::default();
    for ci in 0..cands.len() {
        let r = find(&mut uf, ci);
        comp_of.entry(r).or_default().push(ci);
    }
    if comp_of.len() < 2 {
        if dbg {
            eprintln!(
                "[seed3] skip: {} candidate(s) collapse into {} component(s)",
                cands.len(),
                comp_of.len()
            );
        }
        return None;
    }
    let mut comps: Vec<Vec<usize>> = comp_of.into_values().collect();
    comps.sort_by_key(|members| {
        members
            .iter()
            .flat_map(|&ci| cands[ci].pos.iter().copied())
            .min()
            .unwrap_or(u32::MAX)
    });

    // 3. Compose: one protected, sat-guided stage per component. Stage
    // attempts run at a TENTH of the loop's per-probe cap — a stage that
    // needs more is not composing cheaply and gets its priciest preference
    // dropped instead — and the whole composition may spend at most a
    // QUARTER of the budget (an infeasible-joint-goal component would
    // otherwise burn the tightening loop's entire allowance on retries).
    let stage_cap = (cfg.max_eval / 10).max(1_000);
    let seed_budget = budget / 4;
    let mut state = init.clone();
    let mut plan: Vec<usize> = Vec::new();
    let mut protected: crate::hash::FxHashSet<u32> = crate::hash::FxHashSet::default();
    for members in &comps {
        let mut alive: Vec<usize> = members.clone();
        loop {
            // Facts still to achieve for the alive members in the CURRENT state.
            let satisfied = |ci: usize| {
                cands[ci]
                    .pos
                    .iter()
                    .all(|&f| crate::bitset::test(&state.bits, f as usize))
                    && cands[ci]
                        .num
                        .iter()
                        .all(|np| eval_numpre(np, &state.fv, &state.fdef) == Some(true))
            };
            alive.retain(|&ci| !satisfied(ci));
            if alive.is_empty() {
                break;
            }
            let mut goal: Vec<u32> = alive
                .iter()
                .flat_map(|&ci| cands[ci].pos.iter().copied())
                .collect();
            goal.sort_unstable();
            goal.dedup();
            let nums: Vec<crate::types::NumPre> = alive
                .iter()
                .flat_map(|&ci| cands[ci].num.iter().cloned())
                .collect();
            let forbidden: Vec<bool> = (0..task.n_ops)
                .map(|oi| {
                    p3_mask.get(oi).copied().unwrap_or(false)
                        || task.del.slice(oi).iter().any(|f| protected.contains(f))
                })
                .collect();
            if spent >= seed_budget {
                if dbg {
                    eprintln!("[seed3] abort: seed budget exhausted mid-composition");
                }
                return None;
            }
            let stage_cfg = SearchCfg {
                max_eval: stage_cap.min(seed_budget - spent),
                ..cfg
            };
            let (ops, evaluated) = crate::search::solve_subgoal_guided(
                task,
                &state,
                &goal,
                &nums,
                &forbidden,
                threads,
                stage_cfg,
                Some(sat),
            );
            spent += evaluated;
            match ops {
                Some(ops) => {
                    for &oi in &ops {
                        state = task.apply(oi, &state);
                    }
                    plan.extend(ops);
                    break;
                }
                None => {
                    // Drop the priciest optional member and retry; a stage that
                    // cannot meet its mandatory facts sinks the whole seed.
                    let worst = alive
                        .iter()
                        .copied()
                        .filter(|&ci| !cands[ci].mandatory)
                        .max_by(|&a, &b| {
                            cands[a]
                                .est
                                .partial_cmp(&cands[b].est)
                                .unwrap_or(std::cmp::Ordering::Equal)
                                .then(a.cmp(&b))
                        });
                    match worst {
                        Some(w) => alive.retain(|&ci| ci != w),
                        None => {
                            if dbg {
                                eprintln!("[seed3] abort: mandatory facts infeasible in a stage");
                            }
                            return None;
                        }
                    }
                }
            }
        }
        for &ci in members {
            if cands[ci].mandatory {
                protected.extend(cands[ci].pos.iter().copied());
            }
        }
    }

    // 4. Close the bookkeeping and validate the composed plan.
    let Some(tail_ops) = apply_tail(task, &mut state, tail) else {
        if dbg {
            eprintln!("[seed3] abort: phase tail failed on the composed state");
        }
        return None;
    };
    plan.extend(tail_ops);
    if !task.goal_met_with(&state, &task.goal_pos, &task.goal_num) {
        if dbg {
            eprintln!("[seed3] abort: composed state fails the full goal");
        }
        return None; // never expected; an invalid seed must not become the incumbent
    }
    let cost = plan_cost(task, &plan, cost_fluent);
    Some((plan, cost, spent))
}

/// The exact-closure metric optimizer (see `metric_optimize` step 2): anytime
/// B&B where each iteration searches REAL states under a metric-bounded
/// acceptance test (`cost-so-far + closure(state) < bound`, closure = the exact
/// weight the phase tail will forgo), then appends the tail. Every valid
/// compiled plan is a real prefix + `P3END` + a collect/forgo permutation whose
/// optimal closure IS the tail, so un-capped exhaustion proves optimality.
///
/// The first incumbent is the tail applied directly to the initial state
/// (whenever the real hard goal already holds there — always, on the pure-
/// preference IPC-5 tracks), so even the largest instances report a metric
/// instantly. The tightening budget is a DETERMINISTIC evaluated-state count
/// (`FF_PREF_EVAL_BUDGET`, default 2M) — never wall-clock — so results are
/// thread-count independent. Returns `None` (→ legacy fallback) only when no
/// incumbent could be produced at all.
#[allow(clippy::too_many_arguments)]
fn metric_optimize_closure(
    task: &PackedTask,
    cost_fluent: usize,
    forgos: &[(usize, f64)],
    tail: &PhaseTail,
    sat: &SatGuidance,
    groups: &[Vec<u32>],
    threads: usize,
    cfg: SearchCfg,
    incumbent0: Option<(Vec<usize>, f64)>,
) -> Option<MetricResult> {
    const MAX_ITERS: usize = 10_000;
    let real_pos: Vec<u32> = task
        .goal_pos
        .iter()
        .copied()
        .filter(|&f| {
            !task.fact_names[f as usize]
                .to_ascii_uppercase()
                .starts_with("(P3")
        })
        .collect();
    let closure = build_closure_cost(task, forgos);
    // The search explores real states only: every synthetic op is masked.
    let forbidden: Vec<bool> = (0..task.n_ops)
        .map(|oi| {
            let n = task.op_display[oi].to_ascii_uppercase();
            n == "P3END" || n.starts_with("P3COLLECT-") || n.starts_with("P3FORGO-")
        })
        .collect();
    let init = task.initial();

    // Trivial incumbent: close the initial state directly. Instant coverage —
    // this is what puts storage p05-p08 on the board at all.
    let mut best: Option<(Vec<usize>, f64)> = None;
    if task.goal_met_with(&init, &real_pos, &task.goal_num) {
        let mut s = init.clone();
        if let Some(tail_ops) = apply_tail(task, &mut s, tail) {
            if task.goal_met_with(&s, &task.goal_pos, &task.goal_num) {
                let cost = plan_cost(task, &tail_ops, cost_fluent);
                if cost <= 0.0 {
                    return Some(MetricResult {
                        ops: tail_ops,
                        cost,
                        iterations: 0,
                        proven: true,
                    });
                }
                best = Some((tail_ops, cost));
            }
        }
    }

    // Incumbent zero (`FF_PREF_SEED_BOUND`): the hard goals' plan, closed.
    if let Some((ops, cost)) = incumbent0 {
        if best.as_ref().map_or(true, |(_, c)| cost < *c) {
            if cost <= 0.0 {
                return Some(MetricResult {
                    ops,
                    cost,
                    iterations: 0,
                    proven: true,
                });
            }
            best = Some((ops, cost));
        }
    }

    let budget = pref_eval_budget();
    let mut spent = 0usize;
    let mut iterations = 0usize;
    let mut proven = false;
    let mut sel_bound: Option<f64> = None;

    // SELECTION SEED (the 0.6 headline, default ON; `FF_PREF_NO_SELECT=1`
    // restores 0.5.1): exact preference-subset selection planned as a
    // hard-goal target. See `selection_seed` and docs/forensics-tpp.md.
    // Like the legacy path's EHC seed, its (bounded, deterministic) evals
    // stay OUTSIDE the tightening budget — charging them starved the loop
    // exactly on the instances where the joint target is infeasible
    // (measured: storage p08, 83 → 104). Measured wins: tpp p05 89 → 80
    // (bound 79 = the forensics optimum, reproduced by the solver), p06
    // 104 → 101 (exact tie with SGPlan5), p07 110 → 103.
    if std::env::var("FF_PREF_NO_SELECT").is_err() && task.goal_num.is_empty() {
        let (seeded, bound, _evals) = selection_seed(
            task,
            cost_fluent,
            groups,
            forgos,
            tail,
            &forbidden,
            threads,
            cfg,
            budget,
        );
        sel_bound = bound;
        if let Some((ops, cost)) = seeded {
            if best.as_ref().map_or(true, |(_, c)| cost < *c) {
                if cost <= 0.0 {
                    return Some(MetricResult {
                        ops,
                        cost,
                        iterations: 0,
                        proven: true,
                    });
                }
                best = Some((ops, cost));
            }
        }
    }

    // PARTITIONED CLOSURE SEED (increment 3) — experimental, opt-in via
    // `FF_PREF_SEED3=1`, default OFF after measuring NEUTRAL (2026-07): with
    // mutex-conflict pruning the composition genuinely works (tpp p05 composes
    // a 99 incumbent vs the init-tail 105; p07 120 vs 135; pathways p05 9 vs
    // 10.2) — but the anytime+ladder tightening loop reaches the same final
    // metric from either starting bound on every instance measured, and an
    // aborted composition wastes up to a quarter of the budget. The mechanism
    // is kept as the substrate for real per-stage λ pricing (the un-built rest
    // of increment 3); composition-as-seeding alone does not move finals.
    if std::env::var("FF_PREF_SEED3").is_ok() && task.goal_num.is_empty() {
        let dbg = std::env::var("FF_RES_DEBUG").is_ok();
        match compose_pref_seed(
            task,
            cost_fluent,
            groups,
            forgos,
            tail,
            sat,
            &forbidden,
            threads,
            cfg,
            budget,
        ) {
            Some((ops, cost, evals)) => {
                spent += evals;
                if best.as_ref().map_or(true, |(_, c)| cost < *c) {
                    if dbg {
                        eprintln!(
                            "[seed3] composed incumbent {cost} (was {:?}), {evals} evals",
                            best.as_ref().map(|(_, c)| *c)
                        );
                    }
                    if cost <= 0.0 {
                        return Some(MetricResult {
                            ops,
                            cost,
                            iterations: 0,
                            proven: true,
                        });
                    }
                    best = Some((ops, cost));
                } else if dbg {
                    eprintln!(
                        "[seed3] composed {cost} LOST to incumbent {:?} ({evals} evals)",
                        best.as_ref().map(|(_, c)| *c)
                    );
                }
            }
            None => {
                if dbg {
                    eprintln!("[seed3] no composition");
                }
            }
        }
    }
    let mut bound = best.as_ref().map_or(f64::INFINITY, |(_, c)| *c);

    // ESCALATION: a tightening probe that hits its per-iteration eval cap
    // without finding a cheaper plan is INCONCLUSIVE, not a reason to abandon
    // the optimization — with budget remaining, retry the SAME bound with ALL
    // of it (not a doubling ladder: a retry at the same bound+cfg re-treads a
    // deterministic prefix, so intermediate rungs only re-pay it; `evaluated`
    // is actual usage, so a large cap that succeeds early costs only what it
    // used). This is what makes FF_PREF_EVAL_BUDGET the real contract — before
    // it, one failed 300k sweep ended the loop with millions unspent. All
    // quantities are deterministic eval counts, so t1≡t8 is preserved.
    // `FF_PREF_NO_ESCALATE=1` restores break-on-first-capped-failure.
    //
    // ANYTIME TIGHTENING (see `SearchCfg::anytime`): each sweep tightens its
    // bound in place on every acceptance and keeps draining, so a restart (and
    // its deterministic prefix re-tread) happens once per CAP instead of once
    // per improvement. `FF_PREF_GREEDY=1` restores first-improvement sweeps.
    //
    // DIVERSIFIED RESTART LADDER: a capped no-improvement sweep is not just
    // inconclusive — it says the current h-ordering cannot reach a better
    // plan in this region (measured: pouring the whole budget into the same
    // direction re-treads the same prefix and changes nothing). Before the
    // final all-remaining escalation, rotate the open-list weights through a
    // fixed profile ladder — each rung orders the frontier differently
    // (h-greedier / g-heavier / pure-h), exploring a genuinely different
    // region under the SAME bound. Fully deterministic (fixed profiles, eval-
    // count budgets); an improvement resets the ladder to the default rung.
    // `FF_PREF_NO_RESTARTS=1` disables the ladder alone.
    const PROFILES: &[(f64, f64)] = &[(1.0, 2.0), (1.0, 8.0), (2.0, 3.0), (0.0, 1.0)];
    let no_escalate = std::env::var("FF_PREF_NO_ESCALATE").is_ok();
    let anytime = std::env::var("FF_PREF_GREEDY").is_err();
    let restarts = anytime && std::env::var("FF_PREF_NO_RESTARTS").is_err();
    // RWA* (0.31 Lane E probe, see `rwa_schedule`): the default sweep's
    // weight steps down the schedule on every improvement.
    let rwa = rwa_schedule();
    let mut rwa_step = 0usize;
    let mut escalated = false;
    let mut rung = 0usize; // 0 = default profile; 1..=len = PROFILES
    while iterations < MAX_ITERS && spent < budget {
        // A sweep opened after the wall is work nobody can collect (0.28):
        // each one still pays a root evaluation on the compiled task, and a
        // ladder of them is what stood between the deadline and the report.
        if crate::search::wall_hard_expired() {
            break;
        }
        iterations += 1;
        let cap = if escalated {
            budget - spent
        } else if rung > 0 {
            // Diversification rungs run at HALF the probe cap: they exist to
            // find a different region fast, and the budget they don't spend
            // is what keeps the final full-budget escalation strong (measured:
            // full-size rungs starved it and gave back tpp p04 / trucks p07).
            (cfg.max_eval / 2).min(budget - spent)
        } else {
            cfg.max_eval.min(budget - spent)
        };
        let iter_cfg = if rung == 0 {
            match &rwa {
                Some(sched) => rwa_cfg(cfg, sched, rwa_step, cap),
                None => SearchCfg {
                    max_eval: cap,
                    anytime,
                    ..cfg
                },
            }
        } else {
            let (wg, wh) = PROFILES[rung - 1];
            SearchCfg {
                max_eval: cap,
                anytime,
                w_c: cfg.w_c,
                ..SearchCfg::from_weights(wg, wh, Some(cap))
            }
        };
        let (opt, evaluated, capped) = crate::search::solve_closure_bounded(
            task,
            &real_pos,
            &task.goal_num,
            cost_fluent,
            bound,
            &closure,
            &forbidden,
            threads,
            iter_cfg,
            Some(sat),
        );
        spent += evaluated;
        // Snapshot the rung that ran: the match below re-arms the ladder
        // before narrating an improvement.
        let (ran_rung, ran_escalated) = (rung, escalated);
        let narrate = |outcome: Option<f64>| {
            bnb_narrate(
                "closure",
                iterations,
                &iter_cfg,
                ran_rung,
                ran_escalated,
                rwa.as_ref().map(|_| rwa_step),
                bound,
                outcome,
                evaluated,
                capped,
                spent,
                budget,
            )
        };
        match opt {
            Some(mut ops) => {
                escalated = false;
                rung = 0; // an improvement re-arms the whole ladder
                let mut s = init.clone();
                for &oi in &ops {
                    s = task.apply(oi, &s);
                }
                let Some(tail_ops) = apply_tail(task, &mut s, tail) else {
                    break; // never expected (P3 ops are masked); keep the incumbent
                };
                if !task.goal_met_with(&s, &task.goal_pos, &task.goal_num) {
                    break; // safety: an invalid composition must not become the incumbent
                }
                ops.extend(tail_ops);
                let cost = plan_cost(task, &ops, cost_fluent);
                narrate(Some(cost));
                best = Some((ops, cost));
                if cost <= 0.0 {
                    proven = true;
                    break;
                }
                bound = cost;
                if let Some(sched) = &rwa {
                    // RWA*: restart one step lower on the schedule.
                    rwa_step = (rwa_step + 1).min(sched.len() - 1);
                }
            }
            None => {
                narrate(None);
                if capped && !no_escalate {
                    // Diversify first: same bound, different open-list order.
                    if restarts && rung < PROFILES.len() && budget > spent {
                        rung += 1;
                        continue;
                    }
                    if budget.saturating_sub(spent) > cap {
                        escalated = true; // ladder spent: all remaining budget, default order
                        rung = 0;
                        continue;
                    }
                }
                proven = !capped;
                break;
            }
        }
    }

    best.map(|(ops, cost)| MetricResult {
        ops,
        cost,
        // The selection bound is ADMISSIBLE (per-fact reachability is
        // optimistic), so matching it proves optimality even when the
        // eval budget was exhausted.
        proven: proven || sel_bound.is_some_and(|b| (cost - b).abs() < 1e-6),
        iterations,
    })
}

/// `P3COLLECT-i` op ids per preference index (ascending) — the shared scan
/// behind the satisfaction guidance, the deadline guidance, the phase tail,
/// and the closure cost. A preference whose phi's DNF has several disjuncts
/// grounds to SEVERAL ops all named `P3COLLECT-i` — one per disjunct — so the
/// value is a Vec: phi holds iff ANY of them is applicable. (A single-op map
/// here once silently kept an arbitrary disjunct, which would make the tail
/// forgo satisfied preferences on `imply`/`exists` phis.)
fn collect_ops(task: &PackedTask) -> std::collections::HashMap<usize, Vec<usize>> {
    let mut collect_op: std::collections::HashMap<usize, Vec<usize>> =
        std::collections::HashMap::new();
    for oi in 0..task.n_ops {
        if let Some(rest) = task.op_display[oi]
            .to_ascii_uppercase()
            .strip_prefix("P3COLLECT-")
        {
            if let Ok(i) = rest.trim().parse::<usize>() {
                collect_op.entry(i).or_default().push(oi);
            }
        }
    }
    collect_op
}

/// Op ids for the deterministic post-search **phase tail**: `P3END` freezes the
/// state, then each preference is closed in fixed order — its first applicable
/// `P3COLLECT-i` disjunct op when phi holds (free), else `P3FORGO-i` (pays the
/// weight). Exact, not heuristic: after `P3END` the state is frozen and each
/// preference's collected fact is independent, so collect-iff-applicable is the
/// optimal closure of whatever final state the search reached. Used by the
/// default closure-metric optimizer and the partitioned-ESPC composition.
/// `None` only when the compile has no `P3END` (not a preference task).
pub struct PhaseTail {
    pub end_op: usize,
    /// `(collect_ops [one per phi disjunct, possibly empty = always-forgo],
    /// forgo_op)` per preference, in preference order.
    pub prefs: Vec<(Vec<usize>, usize)>,
}

pub(crate) fn build_phase_tail(task: &PackedTask, forgos: &[(usize, f64)]) -> Option<PhaseTail> {
    let end_op = (0..task.n_ops).find(|&oi| task.op_display[oi].eq_ignore_ascii_case("P3END"))?;
    let mut collect = collect_ops(task);
    let mut prefs = Vec::with_capacity(forgos.len());
    for (i, &(forgo_op, _)) in forgos.iter().enumerate() {
        prefs.push((collect.remove(&i).unwrap_or_default(), forgo_op));
    }
    Some(PhaseTail { end_op, prefs })
}

/// Build the exact closure-cost table ([`ClosureCost`]) from the compiled
/// `P3COLLECT-i` ops: one DNF disjunct per collect op (its positive
/// precondition minus the `P3*` control facts, plus its numeric precondition),
/// weighted by the preference's forgo cost. Zero-weight preferences are
/// omitted — forgoing them is free, so they never contribute to the metric.
pub(crate) fn build_closure_cost(task: &PackedTask, forgos: &[(usize, f64)]) -> ClosureCost {
    let mut collect = collect_ops(task);
    let mut prefs = Vec::new();
    for (i, &(_, weight)) in forgos.iter().enumerate() {
        if weight <= 0.0 {
            continue;
        }
        let disjuncts: Vec<(Vec<u32>, Vec<crate::types::NumPre>)> = collect
            .remove(&i)
            .unwrap_or_default()
            .into_iter()
            .map(|oi| {
                let pos: Vec<u32> = task
                    .pre_pos
                    .slice(oi)
                    .iter()
                    .copied()
                    .filter(|&f| {
                        !task.fact_names[f as usize]
                            .to_ascii_uppercase()
                            .starts_with("(P3")
                    })
                    .collect();
                (pos, task.pre_num.slice(oi).to_vec())
            })
            .collect();
        prefs.push((weight, PrefPhi { disjuncts }));
    }
    ClosureCost { prefs }
}

/// Close the preference bookkeeping on `state` with the exact phase tail: apply
/// `P3END` (freezing the planning phase), then per preference in fixed order the
/// first applicable `P3COLLECT-i` disjunct (free) else `P3FORGO-i` (pays the
/// weight). Returns the tail ops and advances `state` through them. `None` when
/// an op is inapplicable (e.g. a searched plan already fired `P3END`) — callers
/// treat the composition as invalid and fall back, so this can't corrupt a plan.
pub(crate) fn apply_tail(
    task: &PackedTask,
    state: &mut crate::packed::State,
    tail: &PhaseTail,
) -> Option<Vec<usize>> {
    let mut ops = Vec::with_capacity(1 + tail.prefs.len());
    if !task.op_applicable(tail.end_op, state) {
        return None;
    }
    *state = task.apply(tail.end_op, state);
    ops.push(tail.end_op);
    for (collects, forgo) in &tail.prefs {
        let oi = collects
            .iter()
            .copied()
            .find(|&c| task.op_applicable(c, state))
            .unwrap_or(*forgo);
        if !task.op_applicable(oi, state) {
            return None;
        }
        *state = task.apply(oi, state);
        ops.push(oi);
    }
    Some(ops)
}

/// Build the partitioned-ESPC subproblems ("increment 2", see `crate::espc`):
/// interaction components over the REAL goal (the compiled `P3*` bookkeeping
/// goals are closed by the phase tail instead), with the detected renewable
/// resource variables (openstacks' `stacks-avail` chain) excluded from edge
/// formation — that shared coupling is priced by the λ schedule as a global
/// constraint, not solved inside any one subproblem. `None` (→ monolithic loop)
/// when the compile shape is unsupported: no phase tail, numeric goals present,
/// no real positive goals, or fewer than 2 components.
fn build_espc_partition(
    task: &PackedTask,
    forgos: &[(usize, f64)],
    groups: &[Vec<u32>],
    sat: &SatGuidance,
) -> Option<crate::espc::EspcPartition> {
    if !task.goal_num.is_empty() {
        return None; // components carry positive facts only; don't drop a numeric goal
    }
    let tail = build_phase_tail(task, forgos)?;
    let real_goals: Vec<u32> = task
        .goal_pos
        .iter()
        .copied()
        .filter(|&f| {
            !task.fact_names[f as usize]
                .to_ascii_uppercase()
                .starts_with("(P3")
        })
        .collect();
    if real_goals.is_empty() {
        return None;
    }
    // Global-constraint variables: any mutex group carrying a detected renewable
    // resource member (detect_resources accepts whole groups, so member-overlap
    // identifies exactly the accepted group indices).
    let res_member: crate::hash::FxHashSet<u32> = sat
        .res
        .iter()
        .flat_map(|r| r.members.iter().map(|&(f, _)| f))
        .collect();
    let excluded: crate::hash::FxHashSet<usize> = groups
        .iter()
        .enumerate()
        .filter(|(_, g)| g.iter().any(|f| res_member.contains(f)))
        .map(|(gi, _)| gi)
        .collect();
    let mut comps =
        crate::partition::interaction_partition_of(task, groups, &real_goals, &excluded);
    // Deterministic composition order regardless of hash-map component order.
    comps.sort_by_key(|c| c.pos.iter().min().copied().unwrap_or(u32::MAX));
    if comps.len() < 2 {
        return None;
    }
    // Stage-goal enrichment map: deliverable D → the real goals structurally
    // tied to it. D's conditional-achievement CONDITION facts name the party the
    // delivery is FOR (openstacks: `delivered(o,p)` fires on `started(o)`), and
    // a goal fact claims D when one of the goal's ACHIEVER ops requires such a
    // condition fact (`ship-order(o)` adds `shipped(o)` and requires
    // `started(o)`), so the stage solving that goal also tries to earn its own
    // preferences (see `EspcPartition::assoc`).
    let deliverables: crate::hash::FxHashSet<u32> =
        sat.deadline.iter().map(|&(_, d, _)| d).collect();
    let mut by_cond: crate::hash::FxHashMap<u32, Vec<u32>> = crate::hash::FxHashMap::default();
    for oi in 0..task.n_ops {
        for ce in task.cond_effs(oi) {
            for &d in &ce.add {
                if !deliverables.contains(&d) {
                    continue;
                }
                for &c in &ce.cond_pos {
                    by_cond.entry(c).or_default().push(d);
                }
            }
        }
    }
    let mut assoc: crate::hash::FxHashMap<u32, Vec<u32>> = crate::hash::FxHashMap::default();
    for &g in &real_goals {
        let mut ds: Vec<u32> = task
            .achievers(g as usize)
            .flat_map(|oi| task.pre_pos.slice(oi as usize))
            .filter_map(|p| by_cond.get(p))
            .flatten()
            .copied()
            .collect();
        if !ds.is_empty() {
            ds.sort_unstable();
            ds.dedup();
            assoc.insert(g, ds);
        }
    }
    if std::env::var("FF_RES_DEBUG").is_ok() {
        eprintln!(
            "[ESPC] partition: {} component(s) over {} real goal(s), {} excluded var(s), {} enriched goal(s)",
            comps.len(),
            real_goals.len(),
            excluded.len(),
            assoc.len()
        );
    }
    Some(crate::espc::EspcPartition { comps, tail, assoc })
}

/// Build the metric satisfaction guidance: for each preference, its full phi
/// in DNF ([`PrefPhi`], one disjunct per `P3COLLECT-i` op — so `imply`/`exists`
/// preferences guide correctly) and a heap penalty scaled from its forgo
/// weight. Two exclusions keep the gradient honest:
/// - phi unachievable (no collect ops) or trivially true — a constant penalty
///   can't order anything;
/// - phi already satisfied in the INITIAL state (unless `FF_PREF_BARRIER=1`) —
///   penalizing its transient dips erects a wall in front of every improving
///   trajectory (tpp: the weight-16 `p4A` must dip during any real delivery),
///   while its real protection is the exact closure acceptance on the FINAL
///   state. Guidance should pull toward the not-yet-earned, not punish transit.
fn build_sat_guidance(task: &PackedTask, forgos: &[(usize, f64)]) -> SatGuidance {
    let mut collect_op = collect_ops(task);
    let init = task.initial();
    // Init-satisfied preferences are KEPT in the guidance since 0.5.1 — the
    // forensics on tpp p05 (docs/forensics-tpp.md) showed excluding them
    // makes the search blind to high-weight TRAP preferences (`not (stored
    // goods1 level3)` is satisfied at init; the guidance then rewards
    // trampling it for a cheaper positive pref, and every restart-ladder
    // profile inherits the blindness). Re-measured on the 0.5 engine the
    // exclusion's original justification no longer holds: keeping them wins
    // storage p05–p08 (31/121/124/148 → 25/43/60/83 — an 8/8 domain sweep vs
    // SGPlan5), tpp p05/p07/p08 (−4/−7/−18), pathways p06 (−1.9), at the
    // cost of pathways p05 alone (6 → 6.5, a win becoming an exact tie).
    // `FF_PREF_NO_BARRIER=1` restores the 0.4–0.5.0 exclusion;
    // `FF_PREF_BARRIER` is accepted (now redundant).
    let keep_barrier = std::env::var("FF_PREF_NO_BARRIER").is_err();
    let mut prefs = Vec::new();
    for (i, (_, weight)) in forgos.iter().enumerate() {
        let disjuncts: Vec<(Vec<u32>, Vec<crate::types::NumPre>)> = collect_op
            .remove(&i)
            .unwrap_or_default()
            .into_iter()
            .map(|oi| {
                let pos: Vec<u32> = task
                    .pre_pos
                    .slice(oi)
                    .iter()
                    .copied()
                    .filter(|&f| {
                        !task.fact_names[f as usize]
                            .to_ascii_uppercase()
                            .starts_with("(P3")
                    })
                    .collect();
                (pos, task.pre_num.slice(oi).to_vec())
            })
            .collect();
        if disjuncts.is_empty() || disjuncts.iter().any(|(p, n)| p.is_empty() && n.is_empty()) {
            continue; // unachievable or trivially-true phi: constant, can't guide
        }
        let phi = PrefPhi { disjuncts };
        if !keep_barrier && phi.holds(&init) {
            continue; // init-satisfied: no barrier on its transient dips
        }
        // Init-satisfied preferences guide at FULL weight. A half-weight
        // variant was measured (2026-07, the pathways-p05 recovery attempt)
        // and REJECTED: it left pathways p05 at 6.5 and gave back large
        // storage wins (p05 25 → 46, p07 60 → 75). The p05 win→tie trade is
        // the recorded cost of the barrier, not a tunable.
        prefs.push((phi, (weight * 100.0).round().max(1.0) as i64));
    }
    SatGuidance {
        prefs,
        res: Vec::new(),
        res_weight: 0,
        res_thresh: 0,
        deadline: Vec::new(),
        deadline_weight: 0,
    }
}

/// Build ESPC make-deadline guidance (see [`SatGuidance::deadline`]). For each
/// preference deliverable fact `D` (extracted from each `P3COLLECT-i` `phi`, as in
/// [`build_sat_guidance`]), locate the op whose CONDITIONAL effect adds `D` and that
/// op's unique unconditional add `M` — the once-only "trigger" (e.g. `(made p)`),
/// which fires at most once because the op requires its own trigger absent. Emit
/// `(M, D, value)` where `value` is the summed weight of the preferences that
/// require `D`, so a deliverable shared by the weight-1/2/4 chain is valued highest.
/// Returns empty on domains without this conditional-achievement structure (⇒ inert),
/// in a deterministic, hashmap-iteration-independent order.
fn build_deadline_guidance(task: &PackedTask, forgos: &[(usize, f64)]) -> Vec<(u32, u32, i64)> {
    use std::collections::{HashMap, HashSet};
    // P3COLLECT-i op per preference index (mirrors build_sat_guidance).
    let collect_op = collect_ops(task);
    // value[D] = Σ weight over preferences whose phi (P3COLLECT precondition,
    // minus synthetic P3* control facts) contains the deliverable fact D.
    let mut value: HashMap<u32, i64> = HashMap::new();
    for (i, (_, weight)) in forgos.iter().enumerate() {
        let Some(ops) = collect_op.get(&i) else {
            continue;
        };
        let w = (*weight).round().max(1.0) as i64;
        // union of the pref's disjunct facts, deduped so a fact shared by
        // several disjuncts of the SAME pref is valued once (single-disjunct
        // phi — openstacks — is unchanged).
        let mut facts: Vec<u32> = ops
            .iter()
            .flat_map(|&oi| task.pre_pos.slice(oi))
            .copied()
            .filter(|&f| {
                !task.fact_names[f as usize]
                    .to_ascii_uppercase()
                    .starts_with("(P3")
            })
            .collect();
        facts.sort_unstable();
        facts.dedup();
        for f in facts {
            *value.entry(f).or_insert(0) += w;
        }
    }
    if value.is_empty() {
        return Vec::new();
    }
    // For each deliverable D, find its conditional achiever op and that op's
    // UNIQUE unconditional trigger M (skip ops with non-unique unconditional adds —
    // they aren't the clean once-only achiever this models).
    //
    // 0.8 Phase 3 (docs/roadmap-0.8.md): the SHARED monitor block is
    // deliberately NOT scanned for deliverables. Its conditional adds are
    // trajectory-monitor bits (TRAJ*, riding every monitored op), and pairing
    // them made ESPC engage on monitor-compiled tasks through ARTIFACTS
    // rather than real once-only achievement structure — then OOM its
    // monolithic tightening pass on the monitor-widened states (storage
    // qualpref p05–p08; dmesg-confirmed ~16 GB inside one pass, below every
    // eval budget). Without monitor pairs those tasks fall through to the
    // closure optimizer — exactly the known-good behavior the scoreboard
    // documented as `FF_NO_ESPC=1` — while real deliverables (openstacks'
    // per-op `When` adds live in the op's OWN cond row) keep their pairs.
    // `FF_ESPC_TRAJ_PAIRS=1` restores the 0.7 monitor-artifact pairing.
    let traj_pairs = std::env::var("FF_ESPC_TRAJ_PAIRS").is_ok();
    let mut out: Vec<(u32, u32, i64)> = Vec::new();
    let mut seen: HashSet<(u32, u32)> = HashSet::new();
    for oi in 0..task.n_ops {
        let uncond = task.add.slice(oi);
        if uncond.len() != 1 {
            continue;
        }
        let trigger = uncond[0];
        let include_shared = traj_pairs && task.monitored[oi];
        let shared_iter = task.shared_cond.iter().filter(|_| include_shared);
        for ce in task.cond.slice(oi).iter().chain(shared_iter) {
            for &d in &ce.add {
                if let Some(&val) = value.get(&d) {
                    if seen.insert((trigger, d)) {
                        out.push((trigger, d, val));
                    }
                }
            }
        }
    }
    out.sort_unstable();
    out
}

#[cfg(test)]
mod monitor_pairs {
    //! 0.8 Phase 3 (docs/roadmap-0.8.md): the shared monitor block must not
    //! feed ESPC's deadline-pair detection — monitor bits are artifacts, not
    //! once-only achievement structure, and pairing them engaged ESPC on
    //! monitor-widened tasks it then OOM'd on (storage qualpref p05–p08).

    #[test]
    fn shared_monitor_adds_emit_no_deadline_pairs() {
        // A soft (sometime (on)): the collect precondition values both
        // TRAJ0-SEEN and ON, and FLIP-ON is a clean unique-unconditional-add
        // trigger — under the 0.7 per-op scan this task emitted the
        // (ON -> TRAJ0-SEEN) monitor-artifact pair; the shared-block scan
        // must emit nothing (assumes FF_ESPC_TRAJ_PAIRS unset, like every
        // env-sensitive default in this suite).
        let dom = "(define (domain sw)
          (:requirements :strips :constraints)
          (:predicates (on) (off) (lamp))
          (:action flip-on :precondition (off) :effect (and (not (off)) (on)))
          (:action flip-off :precondition (on) :effect (and (not (on)) (off)))
          (:action light :precondition (on) :effect (lamp)))";
        let prob = "(define (problem sw-1) (:domain sw) (:init (off)) (:goal (off))
             (:constraints (preference pv (sometime (on)))))";
        let d = crate::parser::parse_domain(dom).unwrap();
        let p = crate::parser::parse_problem(prob).unwrap();
        let (d, p) = crate::derived::compile(&d, &p).unwrap();
        let (d, p) = crate::constraints::gate(&d, &p).unwrap().unwrap();
        let c = super::compile(&d, &p);
        let task = crate::ground::ground_task(&c.domain, &c.problem, 1).unwrap();
        assert!(
            !task.shared_cond.is_empty(),
            "the monitor block must exist for this test to mean anything"
        );
        let forgos: Vec<(usize, f64)> = c
            .forgos
            .iter()
            .filter_map(|(name, w)| {
                task.op_display
                    .iter()
                    .position(|disp| disp == name)
                    .map(|oi| (oi, *w))
            })
            .collect();
        let pairs = super::build_deadline_guidance(&task, &forgos);
        assert!(
            pairs.is_empty(),
            "monitor-artifact deadline pairs must not be emitted: {pairs:?}"
        );
    }
}
