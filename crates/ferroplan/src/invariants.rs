//! Mutex-group synthesis: Helmert-style monotonicity invariants (multi-predicate).
//!
//! Produces **mutex groups** (sets of ground facts of which at most one is ever
//! true) WITHOUT moving the planner off its propositional bitset state. The groups
//! are exactly what a SAS+ representation would give as multi-valued variables and
//! are the load-bearing dependency for SGPlan/ESPC subgoal partitioning.
//!
//! A candidate invariant has `nparams` universally-quantified parameters and one
//! "counted" variable. Each **member** is a predicate whose argument positions are
//! roles: `Some(j)` binds parameter `j`, `None` is the counted variable (≤1 per
//! member). The group, for each binding of the parameters, is the union over
//! members of the matching ground atoms — at most one ever true.
//!
//! Verification (per action, lifted):
//!   - an add of a member is **balanced** only by a delete of a member with the
//!     same parameter binding *that is also a positive precondition* of the action
//!     (so the removed unit was provably the true one — this is what makes it sound);
//!   - two adds with the same binding ⇒ the candidate is false ("too heavy");
//!   - an unbalanced add is **refined**: branch, extending the candidate with each
//!     deleted-and-required fact that could supply the missing balance, then
//!     re-verify to a fixpoint.
//!
//! Finally every instantiated group must be at-most-one true in the initial state.
//! Anything uncertain is rejected, so emitted groups are always sound.

use crate::packed::PackedTask;
use crate::types::{Domain, Effect, Formula, Term};
use crate::{bitset, hash::FxHashMap};

type Atom = (String, Vec<Term>); // lifted: (lowercased predicate, term args)
type GAtom = (String, Vec<String>); // ground: (lowercased predicate, object args)

const MAX_MEMBERS: usize = 5;
const REFINE_BUDGET: usize = 600;

/// THE COVER FIXES (0.32 Lane V.0), each behind its own switch and OFF by
/// default until the cover receipt and the boards have read them -- the
/// groups feed partitioning, the SAT encoding and the selection, so a
/// larger family is a different search everywhere. `FF_INV=all` turns the
/// lot on (with `FF_INV_TRIM`, which is `vars.rs`'s).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InvOpts {
    /// `FF_INV_ZERO_SEED`: also seed every added predicate with NO counted
    /// position, every argument a parameter (Helmert 2009 §5.1). The
    /// per-object variables whose members are all unary -- openstacks'
    /// {waiting, started, shipped}(o) -- are reachable from no other seed.
    pub zero_seed: bool,
    /// `FF_INV_PER_INSTANCE`: an instance overcrowded in the initial state
    /// drops that instance, not the whole candidate (the balance proof is
    /// per instance, so the others still hold).
    pub per_instance: bool,
    /// `FF_INV_NEG_TWIN`: a fact and its compiled `(NOT p)` twin are one
    /// group, checked op by op on the grounded task.
    pub neg_twin: bool,
}

/// Is cover fix `name` (`FF_INV_<NAME>`) switched on?
pub fn inv_flag(name: &str) -> bool {
    std::env::var(format!("FF_INV_{name}")).is_ok_and(|v| v != "0")
        || std::env::var("FF_INV").is_ok_and(|v| v == "all")
}

impl InvOpts {
    pub fn from_env() -> Self {
        InvOpts {
            zero_seed: inv_flag("ZERO_SEED"),
            per_instance: inv_flag("PER_INSTANCE"),
            neg_twin: inv_flag("NEG_TWIN"),
        }
    }

    pub fn all() -> Self {
        InvOpts {
            zero_seed: true,
            per_instance: true,
            neg_twin: true,
        }
    }
}

/// Synthesize sound mutex groups (each a set of ground fact ids, ≥2 members, at
/// most one true at a time) for a grounded task.
pub fn synthesize(domain: &Domain, task: &PackedTask) -> Vec<Vec<u32>> {
    synthesize_with(domain, task, InvOpts::from_env())
}

/// [`synthesize`] with the cover fixes named, not read from the environment.
pub fn synthesize_with(domain: &Domain, task: &PackedTask, opts: InvOpts) -> Vec<Vec<u32>> {
    // fact id -> (predicate, args); None for compiled `(NOT …)` facts.
    let keys: Vec<Option<GAtom>> = task.fact_names.iter().map(|s| parse_fact(s)).collect();
    let mut by_pred: FxHashMap<String, Vec<u32>> = FxHashMap::default();
    for (id, k) in keys.iter().enumerate() {
        if let Some((p, _)) = k {
            by_pred.entry(p.clone()).or_default().push(id as u32);
        }
    }

    // Pre-compute each action's precondition / add / delete atoms.
    let effs: Vec<ActionEffects> = domain.actions.iter().map(ActionEffects::of).collect();

    // The zero-counted seed reads the balance off `domain.actions` alone, so
    // it is offered only to a predicate one of them adds (a never-added
    // predicate is "balanced" by nothing happening to it), and never beside
    // durative actions, whose effects this analysis does not see.
    let zero_seed = opts.zero_seed && domain.durative_actions.is_empty();
    let mut groups: Vec<Vec<u32>> = Vec::new();
    for (name, args) in &domain.predicates {
        let arity = args.len();
        let pred = name.to_ascii_lowercase();
        let mut seeds: Vec<Candidate> = Vec::new();
        // One counted position: nullary predicates only enter as refined
        // members, and a predicate with one fact has nothing to count.
        if arity > 0 && by_pred.get(&pred).map(|v| v.len()).unwrap_or(0) >= 2 {
            seeds.extend((0..arity).map(|counted| seed_candidate(&pred, arity, Some(counted))));
        }
        if zero_seed
            && by_pred.contains_key(&pred)
            && effs
                .iter()
                .any(|ae| ae.adds.iter().any(|(p, _)| *p == pred))
        {
            seeds.push(seed_candidate(&pred, arity, None));
        }
        for seed in seeds {
            for cand in refine(seed, &effs) {
                groups.append(&mut instantiate(
                    &cand,
                    &keys,
                    &by_pred,
                    task,
                    opts.per_instance,
                ));
            }
        }
    }
    if opts.neg_twin {
        groups.append(&mut neg_twins(task));
    }

    for g in &mut groups {
        g.sort_unstable();
    }
    groups.sort();
    groups.dedup();
    groups
}

/// Parse a rendered fact name `"(pred a0 a1)"` into `(pred, [args])`.
/// Returns None only for `"(NOT …)"` compiled facts. Nullary facts are kept.
fn parse_fact(s: &str) -> Option<GAtom> {
    let inner = s.strip_prefix('(')?.strip_suffix(')')?.trim();
    let mut toks = inner.split_whitespace();
    let pred = toks.next()?;
    if pred.eq_ignore_ascii_case("not") {
        return None;
    }
    let args = toks.map(|t| t.to_string()).collect();
    Some((pred.to_ascii_lowercase(), args))
}

#[derive(Clone)]
struct Member {
    pred: String,
    roles: Vec<Option<usize>>, // Some(param) | None (counted)
}

#[derive(Clone)]
struct Candidate {
    nparams: usize,
    members: Vec<Member>,
}

impl Candidate {
    fn has_pred(&self, p: &str) -> bool {
        self.members.iter().any(|m| m.pred == p)
    }
    /// Parameter binding if `(pred,args)` matches a member, else None.
    fn binding(&self, pred: &str, args: &[Term]) -> Option<Vec<Term>> {
        for m in &self.members {
            if m.pred == pred && m.roles.len() == args.len() {
                let mut bind: Vec<Option<Term>> = vec![None; self.nparams];
                for (i, r) in m.roles.iter().enumerate() {
                    if let Some(j) = r {
                        bind[*j] = Some(args[i].clone());
                    }
                }
                let mut out = Vec::with_capacity(self.nparams);
                for b in bind {
                    out.push(b?);
                }
                return Some(out);
            }
        }
        None
    }
}

/// The seed over `pred` with position `counted` counted, or (`None`) with
/// every position a parameter.
fn seed_candidate(pred: &str, arity: usize, counted: Option<usize>) -> Candidate {
    let mut roles = Vec::with_capacity(arity);
    let mut next = 0;
    for i in 0..arity {
        if Some(i) == counted {
            roles.push(None);
        } else {
            roles.push(Some(next));
            next += 1;
        }
    }
    Candidate {
        nparams: next,
        members: vec![Member {
            pred: pred.to_string(),
            roles,
        }],
    }
}

struct ActionEffects {
    pre: Vec<Atom>,
    adds: Vec<Atom>,
    dels: Vec<Atom>,
    guarded: Vec<String>, // predicates touched under when/forall (unverifiable)
}

impl ActionEffects {
    fn of(act: &crate::types::Action) -> Self {
        let mut pre = Vec::new();
        collect_pre(&act.precond, &mut pre);
        let mut ae = ActionEffects {
            pre,
            adds: Vec::new(),
            dels: Vec::new(),
            guarded: Vec::new(),
        };
        collect_eff(&act.effect, &mut ae, false);
        ae
    }
}

fn collect_pre(f: &Formula, out: &mut Vec<Atom>) {
    match f {
        Formula::And(fs) => fs.iter().for_each(|x| collect_pre(x, out)),
        Formula::Atom(p, a) => out.push((p.to_ascii_lowercase(), a.clone())),
        _ => {} // negative / disjunctive precond atoms are not "guaranteed true"
    }
}

fn collect_eff(e: &Effect, out: &mut ActionEffects, guarded: bool) {
    match e {
        Effect::And(es) => es.iter().for_each(|x| collect_eff(x, out, guarded)),
        Effect::Add(p, a) => {
            let p = p.to_ascii_lowercase();
            if guarded {
                out.guarded.push(p.clone());
            }
            out.adds.push((p, a.clone()));
        }
        Effect::Del(p, a) => {
            let p = p.to_ascii_lowercase();
            if guarded {
                out.guarded.push(p.clone());
            }
            out.dels.push((p, a.clone()));
        }
        Effect::When(_, inner) => collect_eff(inner, out, true),
        Effect::Forall(_, inner) => collect_eff(inner, out, true),
        _ => {}
    }
}

fn term_eq(a: &Term, b: &Term) -> bool {
    match (a, b) {
        (Term::Var(x), Term::Var(y)) => x.eq_ignore_ascii_case(y),
        (Term::Const(x), Term::Const(y)) => x.eq_ignore_ascii_case(y),
        _ => false,
    }
}

fn terms_eq(a: &[Term], b: &[Term]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| term_eq(x, y))
}

fn atom_required(pre: &[Atom], pred: &str, args: &[Term]) -> bool {
    pre.iter().any(|(p, a)| p == pred && terms_eq(a, args))
}

enum Verdict {
    Balanced,
    Drop,
    Refine(Vec<Member>),
}

fn first_problem(cand: &Candidate, effs: &[ActionEffects]) -> Verdict {
    for ae in effs {
        if cand.members.iter().any(|m| ae.guarded.contains(&m.pred)) {
            return Verdict::Drop;
        }
        let adds: Vec<Vec<Term>> = ae
            .adds
            .iter()
            .filter_map(|(p, a)| cand.binding(p, a))
            .collect();
        // too heavy: two adds into the same group instance
        for i in 0..adds.len() {
            for j in (i + 1)..adds.len() {
                if terms_eq(&adds[i], &adds[j]) {
                    return Verdict::Drop;
                }
            }
        }
        // deletes that the action also *requires* (so removal is effective)
        let dels_req: Vec<Vec<Term>> = ae
            .dels
            .iter()
            .filter(|(p, a)| atom_required(&ae.pre, p, a))
            .filter_map(|(p, a)| cand.binding(p, a))
            .collect();
        for ab in &adds {
            if !dels_req.iter().any(|db| terms_eq(ab, db)) {
                let props = propose(cand, ae, ab);
                return if props.is_empty() {
                    Verdict::Drop
                } else {
                    Verdict::Refine(props)
                };
            }
        }
    }
    Verdict::Balanced
}

/// New members that would balance an unbalanced add `ab`: a deleted-and-required
/// fact of a not-yet-member predicate, whose args bind the parameters of `ab`.
fn propose(cand: &Candidate, ae: &ActionEffects, ab: &[Term]) -> Vec<Member> {
    let mut out = Vec::new();
    for (p, a) in &ae.dels {
        if cand.has_pred(p) || !atom_required(&ae.pre, p, a) {
            continue;
        }
        if let Some(m) = build_member(p, a, ab, cand.nparams) {
            out.push(m);
        }
    }
    out
}

fn build_member(pred: &str, args: &[Term], binding: &[Term], nparams: usize) -> Option<Member> {
    let mut roles = vec![None; args.len()];
    let mut covered = vec![false; nparams];
    let mut counted = 0;
    for (i, t) in args.iter().enumerate() {
        match (0..nparams).find(|&j| term_eq(t, &binding[j])) {
            Some(j) => {
                roles[i] = Some(j);
                covered[j] = true;
            }
            None => counted += 1,
        }
    }
    if counted > 1 || !covered.iter().all(|&c| c) {
        return None; // need every param bound and at most one counted position
    }
    Some(Member {
        pred: pred.to_string(),
        roles,
    })
}

/// Branch-and-verify a seed to all balanced extensions.
fn refine(seed: Candidate, effs: &[ActionEffects]) -> Vec<Candidate> {
    let mut out = Vec::new();
    let mut stack = vec![seed];
    let mut budget = REFINE_BUDGET;
    while let Some(cand) = stack.pop() {
        if budget == 0 {
            break;
        }
        budget -= 1;
        match first_problem(&cand, effs) {
            Verdict::Balanced => out.push(cand),
            Verdict::Drop => {}
            Verdict::Refine(props) => {
                if cand.members.len() < MAX_MEMBERS {
                    for m in props {
                        if cand.has_pred(&m.pred) {
                            continue;
                        }
                        let mut c2 = cand.clone();
                        c2.members.push(m);
                        stack.push(c2);
                    }
                }
            }
        }
    }
    out
}

/// Instantiate the per-parameter-binding ground groups. An instance with two
/// facts true in the initial state is not a group: it takes the whole
/// candidate with it, or (`per_instance`) only itself.
fn instantiate(
    cand: &Candidate,
    keys: &[Option<GAtom>],
    by_pred: &FxHashMap<String, Vec<u32>>,
    task: &PackedTask,
    per_instance: bool,
) -> Vec<Vec<u32>> {
    let mut by_binding: FxHashMap<Vec<String>, Vec<u32>> = FxHashMap::default();
    for m in &cand.members {
        let Some(ids) = by_pred.get(&m.pred) else {
            continue;
        };
        for &id in ids {
            let Some((_, args)) = keys[id as usize].as_ref() else {
                continue; // `by_pred` only lists parsed facts
            };
            if args.len() != m.roles.len() {
                continue;
            }
            let mut tuple = vec![String::new(); cand.nparams];
            for (i, r) in m.roles.iter().enumerate() {
                if let Some(j) = r {
                    tuple[*j] = args[i].to_ascii_lowercase();
                }
            }
            by_binding.entry(tuple).or_default().push(id);
        }
    }
    let mut out = Vec::new();
    for (_, g) in by_binding {
        let true_in_init = g
            .iter()
            .filter(|&&id| bitset::test(&task.init_bits, id as usize))
            .count();
        if true_in_init > 1 {
            if per_instance {
                continue;
            }
            return Vec::new();
        }
        if g.len() >= 2 {
            out.push(g);
        }
    }
    out
}

/// `{p, (NOT p)}` for every fact with a compiled complement (0.32 Lane V.0):
/// the grounder makes the twin for a negative precondition and keeps it
/// opposite to `p`, so the pair is one two-valued variable, not two.
/// Nothing is taken on trust -- the pair is a group only if at most one is
/// true initially and, op by op on the grounded task, whatever may add one
/// of them deletes the other in the same breath and nothing may add both
/// (effects apply deletes-then-adds, add winning, so an op that adds and
/// deletes `p` leaves both true and that `p` is skipped).
fn neg_twins(task: &PackedTask) -> Vec<Vec<u32>> {
    let by_name: FxHashMap<&str, u32> = task
        .fact_names
        .iter()
        .enumerate()
        .map(|(i, s)| (s.as_str(), i as u32))
        .collect();
    // fact -> its twin (both directions).
    let mut twin: Vec<u32> = vec![u32::MAX; task.n_facts];
    for (n, name) in task.fact_names.iter().enumerate() {
        let Some(inner) = name.strip_prefix("(NOT ").and_then(|r| r.strip_suffix(')')) else {
            continue;
        };
        if let Some(&p) = by_name.get(inner) {
            twin[p as usize] = n as u32;
            twin[n] = p;
        }
    }
    let mut ok: Vec<bool> = twin.iter().map(|&t| t != u32::MAX).collect();
    let mut may_add: Vec<u32> = Vec::new();
    for oi in 0..task.n_ops {
        let uncond_del = task.del.slice(oi);
        may_add.clear();
        may_add.extend_from_slice(task.add.slice(oi));
        for ce in task.cond_effs(oi) {
            may_add.extend_from_slice(&ce.add);
        }
        // Each block that adds `f` must delete its twin (an unconditional
        // delete serves every block), and nothing in the op may add it.
        let mut block = |adds: &[u32], dels: &[u32]| {
            for &f in adds {
                let t = twin[f as usize];
                if t == u32::MAX {
                    continue;
                }
                let deleted = uncond_del.contains(&t) || dels.contains(&t);
                if !deleted || may_add.contains(&t) {
                    ok[f as usize] = false;
                    ok[t as usize] = false;
                }
            }
        };
        block(task.add.slice(oi), &[]);
        for ce in task.cond_effs(oi) {
            block(&ce.add, &ce.del);
        }
    }
    let mut out = Vec::new();
    for (f, &t) in twin.iter().enumerate() {
        if t == u32::MAX || (t as usize) < f || !ok[f] || !ok[t as usize] {
            continue;
        }
        let both = bitset::test(&task.init_bits, f) && bitset::test(&task.init_bits, t as usize);
        if !both {
            out.push(vec![f as u32, t]);
        }
    }
    out
}

/// THE SOUNDNESS FIXTURE (0.32 Lane V.0): walk the task at random from its
/// initial state (`walks` walks of up to `steps` applicable ops, a fixed
/// seed) and count the (state, group) pairs where a group has two facts
/// true. Returns `(states visited, violations)`; a sound family reads 0 on
/// every task, and a walk reaches far more states than a plan does.
pub fn violations_on_walks(
    task: &PackedTask,
    groups: &[Vec<u32>],
    walks: usize,
    steps: usize,
) -> (usize, usize) {
    let crowded = |s: &crate::packed::State| {
        groups
            .iter()
            .filter(|g| {
                g.iter()
                    .filter(|&&f| bitset::test(&s.bits, f as usize))
                    .count()
                    > 1
            })
            .count()
    };
    let mut rng: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut next = move || {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng
    };
    let (mut states, mut bad) = (0usize, 0usize);
    let mut ops: Vec<u32> = Vec::new();
    for _ in 0..walks {
        let mut s = task.initial();
        states += 1;
        bad += crowded(&s);
        for _ in 0..steps {
            task.applicable_ops(&s, &mut ops);
            if ops.is_empty() {
                break;
            }
            let oi = ops[(next() % ops.len() as u64) as usize];
            s = task.apply(oi as usize, &s);
            states += 1;
            bad += crowded(&s);
        }
    }
    (states, bad)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ground::{ground, Outcome};
    use crate::parser::{parse_domain, parse_problem};

    fn groups_of(dom: &str, prob: &str) -> (PackedTask, Vec<Vec<u32>>) {
        let d = parse_domain(dom).expect("domain");
        let p = parse_problem(prob).expect("problem");
        let task = match ground(&d, &p, 1) {
            Outcome::Task(t) => t,
            _ => panic!("expected a task"),
        };
        let g = synthesize(&d, &task);
        (task, g)
    }

    fn groups_with(dom: &str, prob: &str, opts: InvOpts) -> (PackedTask, Vec<Vec<u32>>) {
        let d = parse_domain(dom).expect("domain");
        let p = parse_problem(prob).expect("problem");
        let task = match ground(&d, &p, 1) {
            Outcome::Task(t) => t,
            _ => panic!("expected a task"),
        };
        let g = synthesize_with(&d, &task, opts);
        // Every family these tests look at is also walked: no group ever
        // has two facts true.
        let (states, bad) = violations_on_walks(&task, &g, 30, 60);
        assert!(states > 30, "the walks went nowhere");
        assert_eq!(bad, 0, "a group was crowded on a random walk");
        (task, g)
    }

    fn has_exact(task: &PackedTask, groups: &[Vec<u32>], want: &[&str]) -> bool {
        let mut want: Vec<String> = want.iter().map(|s| s.to_string()).collect();
        want.sort();
        groups.iter().any(|g| names(task, g) == want)
    }

    // Openstacks' shape: an order's status is three UNARY predicates, a
    // product's two -- no argument to count, so only the seed with every
    // argument a parameter reaches them.
    const ORDERS: &str = "(define (domain orders)
      (:requirements :strips :typing)
      (:types order product)
      (:predicates (waiting ?o - order) (started ?o - order) (shipped ?o - order)
                   (made ?p - product) (not-made ?p - product)
                   (includes ?o - order ?p - product))
      (:action start :parameters (?o - order)
        :precondition (waiting ?o)
        :effect (and (not (waiting ?o)) (started ?o)))
      (:action make :parameters (?p - product)
        :precondition (not-made ?p)
        :effect (and (not (not-made ?p)) (made ?p)))
      (:action ship :parameters (?o - order ?p - product)
        :precondition (and (started ?o) (includes ?o ?p) (made ?p))
        :effect (and (not (started ?o)) (shipped ?o))))";
    const ORDERS_PROB: &str = "(define (problem p) (:domain orders)
      (:objects o1 o2 - order p1 p2 - product)
      (:init (waiting o1) (waiting o2) (not-made p1) (not-made p2)
             (includes o1 p1) (includes o2 p2))
      (:goal (and (shipped o1) (shipped o2))))";

    #[test]
    fn zero_counted_seed_finds_unary_status_variables() {
        let (task, before) = groups_with(ORDERS, ORDERS_PROB, InvOpts::default());
        assert!(
            !has_group_with(&task, &before, &["waiting", "started"]),
            "the one-counted seeds were not expected to find the order status"
        );
        let opts = InvOpts {
            zero_seed: true,
            ..InvOpts::default()
        };
        let (task, after) = groups_with(ORDERS, ORDERS_PROB, opts);
        let pretty = || after.iter().map(|g| names(&task, g)).collect::<Vec<_>>();
        for o in ["o1", "o2"] {
            assert!(
                has_exact(
                    &task,
                    &after,
                    &[
                        &format!("(shipped {o})"),
                        &format!("(started {o})"),
                        &format!("(waiting {o})")
                    ]
                ),
                "expected the status variable of {o}; got {:?}",
                pretty()
            );
        }
        assert!(
            has_exact(&task, &after, &["(made p1)", "(not-made p1)"]),
            "expected the product variable; got {:?}",
            pretty()
        );
    }

    // Two trucks start in one depot-less world: truck t2 is at TWO places
    // initially (a malformed but legal init), t1 at one.
    const PER_INSTANCE_PROB: &str = "(define (problem p) (:domain log)
      (:objects v1 v2 - vehicle pk1 - package a b c - location)
      (:init (at v1 a) (at v2 a) (at v2 b) (at pk1 b) (road a b) (road b c) (road a c))
      (:goal (at pk1 c)))";

    #[test]
    fn an_overcrowded_instance_drops_itself_only() {
        let (task, before) = groups_with(LOGISTICS, PER_INSTANCE_PROB, InvOpts::default());
        assert!(
            !before
                .iter()
                .any(|g| names(&task, g).contains(&"(at v1 a)".to_string())),
            "v2 at two places was expected to cost v1 its group too"
        );
        let opts = InvOpts {
            per_instance: true,
            ..InvOpts::default()
        };
        let (task, after) = groups_with(LOGISTICS, PER_INSTANCE_PROB, opts);
        assert!(after
            .iter()
            .any(|g| names(&task, g).contains(&"(at v1 a)".to_string())));
        assert!(
            !after.iter().any(|g| {
                let ns = names(&task, g);
                ns.contains(&"(at v2 a)".to_string()) && ns.contains(&"(at v2 b)".to_string())
            }),
            "v2's own instance is not a group"
        );
    }

    // A negative precondition compiles `(NOT (lit ?l))`, and `on` / `off`
    // keep the pair opposite.
    const LAMPS: &str = "(define (domain lamps)
      (:requirements :strips :typing :negative-preconditions)
      (:types lamp)
      (:predicates (lit ?l - lamp) (wet ?l - lamp) (seen ?l - lamp))
      (:action on :parameters (?l - lamp)
        :precondition (not (lit ?l))
        :effect (lit ?l))
      (:action off :parameters (?l - lamp)
        :precondition (lit ?l)
        :effect (not (lit ?l)))
      (:action dry :parameters (?l - lamp)
        :precondition (not (wet ?l))
        :effect (seen ?l))
      (:action spoil :parameters (?l - lamp)
        :precondition (lit ?l)
        :effect (and (not (wet ?l)) (wet ?l))))";
    const LAMPS_PROB: &str = "(define (problem p) (:domain lamps)
      (:objects l1 l2 - lamp)
      (:init (lit l2))
      (:goal (and (lit l1) (seen l1) (seen l2))))";

    #[test]
    fn a_fact_and_its_compiled_complement_are_one_group() {
        let (task, before) = groups_with(LAMPS, LAMPS_PROB, InvOpts::default());
        assert!(!has_exact(&task, &before, &["(lit l1)", "(not (lit l1))"]));
        let opts = InvOpts {
            neg_twin: true,
            ..InvOpts::default()
        };
        let (task, after) = groups_with(LAMPS, LAMPS_PROB, opts);
        let pretty = || after.iter().map(|g| names(&task, g)).collect::<Vec<_>>();
        for l in ["l1", "l2"] {
            assert!(
                has_exact(
                    &task,
                    &after,
                    &[&format!("(lit {l})"), &format!("(not (lit {l}))")]
                ),
                "expected the lit pair of {l}; got {:?}",
                pretty()
            );
        }
        // `spoil` adds and deletes (wet l) in one op. The pair is judged on
        // the GROUNDED op, whatever the grounder made of that: here it
        // keeps the add and deletes the twin, so the pair holds -- and
        // `groups_with` walked it.
        assert!(
            has_exact(&task, &after, &["(not (wet l1))", "(wet l1)"]),
            "got {:?}",
            pretty()
        );
    }

    #[test]
    fn the_walk_catches_a_false_group() {
        // {at(v1,a), road(a,b)} is no mutex: both hold initially.
        let (task, _) = groups_with(LOGISTICS, LOG_PROB, InvOpts::default());
        let id = |n: &str| {
            task.fact_names
                .iter()
                .position(|f| f.eq_ignore_ascii_case(n))
                .map(|i| i as u32)
        };
        if let (Some(a), Some(b)) = (id("(at v1 a)"), id("(at pk1 b)")) {
            let (_, bad) = violations_on_walks(&task, &[vec![a, b]], 5, 20);
            assert!(bad > 0);
        } else {
            panic!("fixture facts missing: {:?}", task.fact_names);
        }
    }

    fn names(task: &PackedTask, g: &[u32]) -> Vec<String> {
        let mut v: Vec<String> = g
            .iter()
            .map(|&i| task.fact_names[i as usize].to_lowercase())
            .collect();
        v.sort();
        v
    }

    fn has_group_with(task: &PackedTask, groups: &[Vec<u32>], preds: &[&str]) -> bool {
        groups.iter().any(|g| {
            let ns = names(task, g);
            preds
                .iter()
                .all(|pred| ns.iter().any(|n| n.starts_with(&format!("({pred} "))))
        })
    }

    const LOGISTICS: &str = "(define (domain log)
      (:requirements :strips :typing)
      (:types vehicle package location)
      (:predicates (at ?x - object ?l - location) (in ?p - package ?v - vehicle)
                   (road ?a ?b - location))
      (:action drive :parameters (?v - vehicle ?from ?to - location)
        :precondition (and (at ?v ?from) (road ?from ?to))
        :effect (and (not (at ?v ?from)) (at ?v ?to)))
      (:action load :parameters (?p - package ?v - vehicle ?l - location)
        :precondition (and (at ?p ?l) (at ?v ?l))
        :effect (and (not (at ?p ?l)) (in ?p ?v)))
      (:action unload :parameters (?p - package ?v - vehicle ?l - location)
        :precondition (and (in ?p ?v) (at ?v ?l))
        :effect (and (not (in ?p ?v)) (at ?p ?l))))";
    const LOG_PROB: &str = "(define (problem p) (:domain log)
      (:objects v1 - vehicle pk1 - package a b c - location)
      (:init (at v1 a) (at pk1 b) (road a b) (road b c) (road a c))
      (:goal (at pk1 c)))";

    #[test]
    fn package_location_spans_at_and_in() {
        let (task, groups) = groups_of(LOGISTICS, LOG_PROB);
        // a package's location is the multi-predicate variable {at(pk,·), in(pk,·)}
        assert!(
            has_group_with(&task, &groups, &["at", "in"]),
            "expected a package-location group spanning at + in; got {:?}",
            groups.iter().map(|g| names(&task, g)).collect::<Vec<_>>()
        );
    }

    const BLOCKS: &str = "(define (domain blocks)
      (:requirements :strips :typing)
      (:types block)
      (:predicates (on ?x ?y - block) (ontable ?x - block) (clear ?x - block)
                   (handempty) (holding ?x - block))
      (:action pickup :parameters (?x - block)
        :precondition (and (clear ?x) (ontable ?x) (handempty))
        :effect (and (not (ontable ?x)) (not (clear ?x)) (not (handempty)) (holding ?x)))
      (:action putdown :parameters (?x - block)
        :precondition (holding ?x)
        :effect (and (not (holding ?x)) (clear ?x) (handempty) (ontable ?x)))
      (:action stack :parameters (?x ?y - block)
        :precondition (and (holding ?x) (clear ?y))
        :effect (and (not (holding ?x)) (not (clear ?y)) (clear ?x) (handempty) (on ?x ?y)))
      (:action unstack :parameters (?x ?y - block)
        :precondition (and (on ?x ?y) (clear ?x) (handempty))
        :effect (and (holding ?x) (clear ?y) (not (clear ?x)) (not (on ?x ?y)) (not (handempty)))))";
    const BLOCKS_PROB: &str = "(define (problem p) (:domain blocks)
      (:objects a b c - block)
      (:init (ontable a) (on b a) (on c b) (clear c) (handempty))
      (:goal (on a b)))";

    #[test]
    fn blocks_support_and_hand_are_groups() {
        let (task, groups) = groups_of(BLOCKS, BLOCKS_PROB);
        let pretty = || groups.iter().map(|g| names(&task, g)).collect::<Vec<_>>();
        // a block's support variable: {on(x,·), ontable(x), holding(x)}
        assert!(
            has_group_with(&task, &groups, &["on", "ontable", "holding"]),
            "expected block-support group; got {:?}",
            pretty()
        );
        // the hand variable: {handempty, holding(·)}
        assert!(
            groups.iter().any(|g| {
                let ns = names(&task, g);
                ns.iter().any(|n| n.starts_with("(handempty"))
                    && ns.iter().any(|n| n.starts_with("(holding "))
            }),
            "expected hand group {{handempty, holding}}; got {:?}",
            pretty()
        );
    }

    const GRIPPER: &str = "(define (domain gripper)
      (:requirements :strips :typing)
      (:types room ball)
      (:predicates (at-robby ?r - room) (ball-at ?b - ball ?r - room) (carry ?b - ball))
      (:action move :parameters (?from ?to - room)
        :precondition (at-robby ?from)
        :effect (and (not (at-robby ?from)) (at-robby ?to)))
      (:action pick :parameters (?b - ball ?r - room)
        :precondition (and (ball-at ?b ?r) (at-robby ?r))
        :effect (and (not (ball-at ?b ?r)) (carry ?b)))
      (:action drop :parameters (?b - ball ?r - room)
        :precondition (and (carry ?b) (at-robby ?r))
        :effect (and (not (carry ?b)) (ball-at ?b ?r))))";
    const GRIP_PROB: &str = "(define (problem p) (:domain gripper)
      (:objects ra rb - room b1 - ball)
      (:init (at-robby ra) (ball-at b1 ra))
      (:goal (at-robby rb)))";

    #[test]
    fn robby_room_and_ball_location() {
        let (task, groups) = groups_of(GRIPPER, GRIP_PROB);
        let pretty = || groups.iter().map(|g| names(&task, g)).collect::<Vec<_>>();
        assert!(
            has_group_with(&task, &groups, &["at-robby"]),
            "expected at-robby group; got {:?}",
            pretty()
        );
        // a ball's location spans {ball-at(b,·), carry(b)}
        assert!(
            has_group_with(&task, &groups, &["ball-at", "carry"]),
            "expected ball-location group spanning ball-at + carry; got {:?}",
            pretty()
        );
    }
}
