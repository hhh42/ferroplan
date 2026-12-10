//! The smart, serde-serializable public API.
//!
//! [`solve`] grounds and plans, returning a typed [`Solution`] (plan as
//! structured [`Step`]s, statistics, optional PDDL3 metric) instead of text.
//! Everything here is `serde`-serializable, so it round-trips to/from JSON.

use std::collections::HashSet;

#[cfg(feature = "schema")]
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::ground::{ground, Outcome};
use crate::packed::PackedTask;
use crate::parser;
use crate::pddl3;
use crate::resolve::{self, Solved};
use crate::search;

/// Which planning strategy to use.
///
/// **The named seam (0.24 Phase 5, NOT yet a variant):** `Mode::Sat` —
/// bounded-horizon CNF over the absorbed solver core (`ferroplan-sat`) —
/// arrives with the 0.24 Wave 2 wing. It will serialize as `"sat"`, ride
/// `Solution::mode` on the session/MCP wire like every mode here, and
/// serve exactly the constraint-shaped tasks game puzzles are (a village
/// lock, a logistics riddle: bounded-horizon, small, SAT-trivial). Until
/// the encoder lands there is deliberately no variant to claim it — a
/// mode that cannot solve must not be nameable on the wire.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// PDDL3 metric mode if the problem has preferences/metric, else classic FF.
    #[default]
    Auto,
    /// Classic delete-relaxation FF best-first over the whole task.
    Ff,
    /// SGPlan-style partition-and-resolve.
    Partition,
    /// PDDL3 soft-goal preferences + anytime branch-and-bound metric optimization.
    Pddl3,
    /// PDDL2.1 durative actions via decision-epoch temporal search.
    Temporal,
    /// Sequential portfolio over complementary classical configurations
    /// under one shared eval budget (ferroplan-roadmap.md Phase 6).
    /// Classical-search only: temporal and preference/metric problems keep
    /// their own machinery (this mode falls back to it, like `auto`).
    Portfolio,
    /// Sequential-OPTIMAL planning (0.19 Phase 2, LM-cut 0.20): A* +
    /// admissible LM-cut (h^max behind `FF_NO_LMCUT=1`), proof-or-nothing.
    /// Explicit only — `auto` never routes here (the default remains
    /// satisficing). Classical tasks with constant action costs;
    /// everything else is rejected with a named note.
    Optimal,
    /// Bounded-layer SAT compilation over the in-tree CDCL solver (0.24,
    /// the wing): ∃-step encoding + horizon ramp for pure-STRIPS slices;
    /// snap events + pairing clauses + STN-taught CEGAR for temporal
    /// tasks. The encoder prices itself and DECLINES tasks outside its
    /// slice with a named note (numeric, conditional effects, TILs,
    /// constraints) — a decline or a budget cap is never "unsolvable".
    /// `auto` routes classical problems here only under the
    /// `FF_SAT_CLASSICAL` smoke opt-in (falling back to the classic path
    /// when SAT declines); temporal `auto` arms the rung on the ladder
    /// per [`crate::temporal::solve`]'s policy (`FF_NO_SAT` restores).
    Sat,
}

/// Which search strategy to use within a mode.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "kebab-case")]
pub enum Search {
    /// Let the engine choose: enforced hill-climbing, then weighted best-first if
    /// EHC gets stuck (the FF/Metric-FF default — fast on most problems).
    #[default]
    Auto,
    /// Enforced hill-climbing (+ helpful actions), falling back to best-first if
    /// it finds no improving state (kept complete).
    Ehc,
    /// Weighted best-first over the whole task (complete; ignores helpful actions).
    BestFirst,
    /// EHC first, fall back to best-first if it gets stuck (same as `auto`).
    EhcThenBestFirst,
}

fn default_weight_g() -> f64 {
    1.0
}
fn default_weight_h() -> f64 {
    5.0
}
fn default_true() -> bool {
    true
}

/// Solver options — the single, library-first configuration surface. Every knob
/// is settable from code and round-trips through JSON (`serde`); the CLI derives
/// the same flags. Unspecified JSON fields fall back to these defaults.
#[derive(Serialize, Deserialize, Clone, Debug)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct Options {
    /// Planning mode (`auto` routes by problem features).
    #[serde(default)]
    pub mode: Mode,
    /// Search strategy within the mode.
    #[serde(default)]
    pub search: Search,
    /// Restrict expansion to helpful actions (used by EHC; no effect on plain
    /// best-first yet).
    #[serde(default = "default_true")]
    pub helpful_actions: bool,
    /// Best-first `g` (path-length) weight.
    #[serde(default = "default_weight_g")]
    pub weight_g: f64,
    /// Best-first `h` (heuristic) weight. Default `1·g + 5·h`.
    #[serde(default = "default_weight_h")]
    pub weight_h: f64,
    /// Worker threads; `0` = auto (`min(cores, 6)` or `FFDP_THREADS`).
    #[serde(default)]
    pub threads: usize,
    /// Cap on evaluated states; `None` = engine default.
    #[serde(default)]
    pub max_evaluated: Option<usize>,
    /// PDDL3: optimize the metric (`true`) vs. return a satisficing plan over the
    /// hard goals only (`false`).
    #[serde(default = "default_true")]
    pub optimize: bool,
    /// THIS CALL'S WALL, in milliseconds (0.28). `None` = no per-call bound.
    ///
    /// Bounds the whole of [`solve`] — parsing, grounding AND search — from
    /// the moment the call is entered. It is the budget [`max_evaluated`]
    /// could not express: a cap on evaluated STATES cannot stop a binding
    /// enumeration that has not produced a state yet, which is how a call
    /// with `max_evaluated: Some(50_000)` can still run for minutes.
    ///
    /// It is also the budget `FF_TIME_LIMIT` could not express, for a
    /// different reason: that one is armed ONCE PER PROCESS and measured
    /// from the first solve, so in a long-lived host it either bounds
    /// nothing or, after a while, refuses everything.
    ///
    /// A call stopped by this budget returns `solved: false` with a note
    /// that names the budget and where it stopped. It NEVER reports
    /// unsolvable — running out of time is not a proof.
    ///
    /// [`max_evaluated`]: Options::max_evaluated
    #[serde(default)]
    pub wall_ms: Option<u64>,
    /// A flag the caller can flip to `false` to stop THIS call (0.28).
    ///
    /// Polled wherever the wall is: the grounding checkpoint (every 256
    /// bindings) and the search checkpoints (best-first batch boundaries,
    /// the EHC per-evaluation slice, the temporal pop). Stopping is
    /// cooperative, so a return is prompt rather than instant, bounded by
    /// one checkpoint's work.
    ///
    /// For a host that abandons work — a dropped future, a cancelled
    /// request, an entity that no longer needs a plan — this is what lets
    /// the thread END rather than run to completion for a caller that has
    /// gone away. Like [`wall_ms`], a stop yields `solved: false` with a
    /// note, never an unsolvable claim.
    ///
    /// Skipped by serde: an in-process handle has no JSON form, so a
    /// round-tripped `Options` comes back with `None` here.
    ///
    /// [`wall_ms`]: Options::wall_ms
    #[serde(skip)]
    #[cfg_attr(feature = "schema", schemars(skip))]
    pub should_continue: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            mode: Mode::Auto,
            search: Search::Auto,
            helpful_actions: true,
            weight_g: default_weight_g(),
            weight_h: default_weight_h(),
            threads: 0,
            max_evaluated: None,
            optimize: true,
            wall_ms: None,
            should_continue: None,
        }
    }
}

impl Options {
    fn search_cfg(&self) -> crate::search::SearchCfg {
        let mut cfg = crate::search::SearchCfg::from_weights(
            self.weight_g,
            self.weight_h,
            self.max_evaluated,
        );
        // The per-call wall travels IN the config (0.28) so the rung ladder
        // slices against the RIGHT total: `FF_LAMA_WALL_FRAC` and friends are
        // fractions of the remaining budget, and a caller's 250 ms has to be
        // the budget they divide. The stop flag needs no such passage — every
        // rung runs on the thread that entered `solve`, where the
        // thread-local is live.
        cfg.deadline =
            crate::search::sooner_deadline(cfg.deadline, crate::search::call_budget().deadline);
        cfg
    }
}

/// One grounded action in the plan.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Step {
    pub index: usize,
    pub action: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// Temporal mode: the action's dispatch time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time: Option<f64>,
    /// Temporal mode: the durative action's duration (absent for instantaneous).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration: Option<f64>,
}

/// A found plan.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Plan {
    pub steps: Vec<Step>,
    pub length: usize,
    /// PDDL3 metric value (cost), when a metric was optimized.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metric: Option<f64>,
    /// Temporal mode: total plan makespan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub makespan: Option<f64>,
}

/// Grounding/search statistics.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Statistics {
    pub grounded_facts: usize,
    pub grounded_actions: usize,
    pub evaluated_states: usize,
    pub threads: usize,
}

/// The result of a solve.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Solution {
    pub solved: bool,
    pub mode: Mode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan: Option<Plan>,
    pub statistics: Statistics,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

/// One contract in a [`Decomposition`]: a sub-goal small enough for the temporal
/// search to solve whole, the sub-plan that achieves it, and where that sub-plan sits
/// in the stitched global timeline.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Contract {
    pub index: usize,
    /// The sub-goal this contract discharges, rendered for inspection
    /// (e.g. `(order o1), (order o2)` or `coin >= 15`).
    pub goal: String,
    /// The contract's sub-plan, timed relative to its own start.
    pub steps: Vec<Step>,
    /// Sub-plan makespan.
    pub makespan: f64,
    /// Offset of this contract's sub-plan in the stitched whole-goal timeline.
    pub offset: f64,
}

/// The inspectable result of decomposing a temporal goal into solvable contracts:
/// the ordered contracts, the stitched whole-goal plan, and whether the goal had to
/// fall back to a single monolithic solve (un-splittable, or the split didn't
/// validate — then there is exactly one contract: the whole goal).
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Decomposition {
    pub solved: bool,
    pub contracts: Vec<Contract>,
    /// The stitched, validated whole-goal plan.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan: Option<Plan>,
    /// True when the goal couldn't be split — `contracts` is then the single whole goal.
    pub monolithic: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

/// A "just parse" report: validate PDDL **syntax** and summarize the structure
/// *without* grounding or solving. Auto-detects domain vs problem. `ok` is `false`
/// with `error` set on a parse failure. Serde-serializable — for editor tooling, an
/// LLM authoring loop that wants fast syntax feedback, or the MCP `parse` tool. For
/// the full typed AST, use [`crate::parser::parse_domain`] / `parse_problem`.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ParseReport {
    pub ok: bool,
    /// `"domain"` or `"problem"` (best-effort classification, set even on error).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requirements: Vec<String>,
    /// Parse error (with line number) when `ok` is false.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub domain: Option<DomainSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<ProblemSummary>,
}

/// Structure summary of a parsed domain (signatures rendered as `name argtypes…`).
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct DomainSummary {
    pub types: Vec<String>,
    pub predicates: Vec<String>,
    pub functions: Vec<String>,
    pub actions: Vec<String>,
    pub durative_actions: Vec<String>,
    pub derived: usize,
}

/// Structure summary of a parsed problem.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ProblemSummary {
    /// The domain name this problem references.
    pub domain: String,
    pub objects: usize,
    pub init_facts: usize,
    pub init_fluents: usize,
    pub timed_initial_literals: usize,
    pub has_goal: bool,
    pub has_metric: bool,
}

/// Parse a PDDL source string (auto-detecting domain vs problem) into a structured
/// [`ParseReport`] — syntax validation + a structure summary, no grounding or solving.
pub fn parse(src: &str) -> ParseReport {
    // Same content-routing heuristic the visualizer uses: whichever of `(problem` /
    // `(domain` appears first wins.
    let up = src.to_ascii_uppercase();
    let is_problem = match (up.find("(PROBLEM"), up.find("(DOMAIN")) {
        (Some(p), Some(d)) => p < d,
        (Some(_), None) => true,
        _ => false,
    };
    if is_problem {
        match parser::parse_problem(src) {
            Ok(p) => ParseReport {
                ok: true,
                kind: Some("problem".into()),
                name: Some(p.name.to_lowercase()),
                requirements: Vec::new(), // problem-file requirements are over-read
                error: None,
                domain: None,
                problem: Some(ProblemSummary {
                    domain: p.domain_name.to_lowercase(),
                    objects: p.objects.len(),
                    init_facts: p.init_atoms.len(),
                    init_fluents: p.init_fluents.len(),
                    timed_initial_literals: p.til.len(),
                    has_goal: !matches!(p.goal, crate::types::Formula::True),
                    has_metric: p.metric.is_some(),
                }),
            },
            Err(e) => parse_err("problem", e),
        }
    } else {
        match parser::parse_domain(src) {
            Ok(d) => ParseReport {
                ok: true,
                kind: Some("domain".into()),
                name: Some(d.name.to_lowercase()),
                requirements: d
                    .requirements
                    .iter()
                    .map(|r| format!(":{}", r.trim_start_matches(':').to_lowercase()))
                    .collect(),
                error: None,
                domain: Some(DomainSummary {
                    types: d.types.iter().map(|t| t.to_lowercase()).collect(),
                    predicates: d.predicates.iter().map(|(n, a)| render_sig(n, a)).collect(),
                    functions: d.functions.iter().map(|(n, a)| render_sig(n, a)).collect(),
                    actions: d.actions.iter().map(|a| a.name.to_lowercase()).collect(),
                    durative_actions: d
                        .durative_actions
                        .iter()
                        .map(|a| a.name.to_lowercase())
                        .collect(),
                    derived: d.derived.len(),
                }),
                problem: None,
            },
            Err(e) => parse_err("domain", e),
        }
    }
}

/// `name argtype1 argtype2 …` (just `name` for a 0-arity predicate/function).
fn render_sig(name: &str, arg_types: &[String]) -> String {
    if arg_types.is_empty() {
        name.to_lowercase()
    } else {
        let args = arg_types
            .iter()
            .map(|t| t.to_lowercase())
            .collect::<Vec<_>>()
            .join(" ");
        format!("{} {}", name.to_lowercase(), args)
    }
}

fn parse_err(kind: &str, e: crate::types::ParseError) -> ParseReport {
    ParseReport {
        ok: false,
        kind: Some(kind.to_string()),
        name: None,
        requirements: Vec::new(),
        error: Some(e.to_string()),
        domain: None,
        problem: None,
    }
}

/// Re-exported so callers can name the PDDL3 metric type if needed.
pub type Metric = f64;

/// Errors that prevent producing a [`Solution`].
#[derive(thiserror::Error, Debug)]
pub enum SolveError {
    #[error("domain parse error: {0}")]
    DomainParse(crate::types::ParseError),
    #[error("problem parse error: {0}")]
    ProblemParse(crate::types::ParseError),
    #[error("{kind} {pred} uses an unknown or empty type {ty}")]
    EmptyType {
        kind: String,
        pred: String,
        ty: String,
    },
    #[error("derived predicate error: {0}")]
    Derived(String),
    #[error("unsupported feature: {0}")]
    Unsupported(String),
}

enum Grounded {
    Task(Box<PackedTask>),
    /// goal already true — the empty plan solves it
    Trivial,
    /// goal provably false / references an undefined fluent — the payload
    /// names the mechanism, surfaced as a `Solution.notes` entry (0.19
    /// Phase 1: a silent unsolvable verdict at grounding is a bug).
    Unsolvable(String),
    /// grounding stopped at a declared budget — the armed wall
    /// (0.22 Phase 2: the enumeration did not finish inside
    /// `FF_TIME_LIMIT`) or the byte budget (0.22 Phase 1: the DNF
    /// balloon). A BUDGET note, never the word "unsolvable" (the 0.21
    /// honesty rider's wording bar: no substring classifier may read a
    /// cap as a proof). The string names which budget and where.
    Budget(String),
}

fn do_ground(
    domain: &crate::types::Domain,
    problem: &crate::types::Problem,
    threads: usize,
) -> Result<Grounded, SolveError> {
    match ground(domain, problem, threads) {
        Outcome::Task(t) => Ok(Grounded::Task(Box::new(t))),
        Outcome::GoalTrue => Ok(Grounded::Trivial),
        Outcome::GoalFalse(why) => Ok(Grounded::Unsolvable(why)),
        Outcome::GoalUndefinedFluent(fl) => Ok(Grounded::Unsolvable(format!(
            "goal reads fluent {fl}, which never has a defined value"
        ))),
        Outcome::WallExhausted(why) => Ok(Grounded::Budget(why)),
        Outcome::EmptyType { kind, pred, ty } => Err(SolveError::EmptyType {
            kind: kind.to_string(),
            pred,
            ty,
        }),
    }
}

pub(crate) fn steps_of(
    task: &PackedTask,
    ops: &[usize],
    synthetic: Option<&HashSet<String>>,
) -> Vec<Step> {
    let mut steps = Vec::new();
    let mut idx = 0;
    for &oi in ops {
        let disp = &task.op_display[oi];
        let mut it = disp.split_whitespace();
        let action = it.next().unwrap_or("").to_string();
        // strip the artificial goal-closer + PDDL3 bookkeeping actions
        if action == "REACH-GOAL" || synthetic.is_some_and(|s| s.contains(&action)) {
            continue;
        }
        steps.push(Step {
            index: idx,
            action,
            args: it.map(|s| s.to_string()).collect(),
            time: None,
            duration: None,
        });
        idx += 1;
    }
    steps
}

/// Strip the synthetic `TRAJ-END` step from a converted step list (0.8 END
/// construction), applied IFF the constraint gate compiled. Indices are
/// re-derived so they stay contiguous over real actions.
fn strip_end_steps(steps: Vec<Step>, constrained: bool) -> Vec<Step> {
    if !constrained {
        return steps;
    }
    steps
        .into_iter()
        .filter(|s| s.action != crate::constraints::END_ACTION)
        .enumerate()
        .map(|(i, mut s)| {
            s.index = i;
            s
        })
        .collect()
}

/// Convert a temporal plan's timed steps to API [`Step`]s (action head + args + time
/// + duration). Shared by the temporal solve and the decomposer.
pub(crate) fn timed_steps(tp: &crate::temporal::TimedPlan) -> Vec<Step> {
    tp.steps
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let mut it = s.action.split_whitespace();
            Step {
                index: i,
                action: it.next().unwrap_or("").to_string(),
                args: it.map(|x| x.to_string()).collect(),
                time: Some(s.time),
                duration: s.duration,
            }
        })
        .collect()
}

pub(crate) fn stats(task: &PackedTask, evaluated: usize, threads: usize) -> Statistics {
    Statistics {
        grounded_facts: task.n_reach_facts,
        grounded_actions: task.n_reach_actions,
        evaluated_states: evaluated,
        threads,
    }
}

fn trivial(mode: Mode, threads: usize) -> Solution {
    Solution {
        solved: true,
        mode,
        plan: Some(Plan {
            steps: Vec::new(),
            length: 0,
            metric: None,
            makespan: None,
        }),
        statistics: Statistics {
            threads,
            ..Default::default()
        },
        notes: vec!["goal already satisfied; the empty plan solves it".into()],
    }
}

fn unsolved(mode: Mode, stats: Statistics, notes: Vec<String>) -> Solution {
    Solution {
        solved: false,
        mode,
        plan: None,
        statistics: stats,
        notes,
    }
}

/// Ground and plan, returning a structured [`Solution`].
///
/// **Temporal domains, v0.3.0+:** on a failed default-tier search, this retries at
/// the `Full` demand tier and then the goal decomposer before giving up (see
/// [`crate::temporal::solve`]) — an instance that used to fail fast can now take
/// substantially longer to return `solved: false`. Set `FF_NO_ESCALATE` (or
/// [`crate::features::set_escalate_override`]`(false)` in-process) to restore the
/// single-pass pre-0.3.0 behavior.
pub fn solve(domain_src: &str, problem_src: &str, opts: &Options) -> Result<Solution, SolveError> {
    // Wall-budget clock (FF_TIME_LIMIT) starts BEFORE grounding: the
    // ladder's affordability gate must see grounding time as spent budget.
    crate::search::arm_wall_limit();
    // The PER-CALL budget (0.28) starts here too, and for the same reason:
    // a caller who asks for 250 ms means 250 ms of its own wall, not 250 ms
    // of search after an unbounded grounding. The guard clears the budget on
    // every exit — `?`, early return or panic — so it can never leak into
    // the next call on this thread. Held in a thread-local, so concurrent
    // solves on other threads keep their own budgets.
    let _budget = crate::search::arm_call_budget(opts.wall_ms, opts.should_continue.clone());
    let domain = parser::parse_domain(domain_src).map_err(SolveError::DomainParse)?;
    let problem = parser::parse_problem(problem_src).map_err(SolveError::ProblemParse)?;
    // Compile `:derived` axioms away (static rules -> init facts) before routing.
    let (domain, problem) =
        crate::derived::compile(&domain, &problem).map_err(SolveError::Derived)?;
    // 0.7: hard untimed trajectory constraints compile into monitor automata;
    // everything else gets a NAMED rejection (see constraints::gate).
    // `constrained` records that the gate compiled — the flag that tells
    // reporting to strip the synthetic TRAJ-END step (0.8 END construction);
    // it is never set on the constraint-free byte-identical path.
    // The pair the PDDL3 route finds its HARD-GOAL plan on, taken before the
    // gate shadows the originals (see `constraints::hard_only_gated`). Only
    // classical preference tasks use it; a gate that refuses the stripped
    // pair refuses the full one below, with the better message.
    let seed_pair = if crate::temporal::is_temporal(&domain) {
        None
    } else {
        crate::constraints::hard_only_gated(&domain, &problem).unwrap_or(None)
    };
    let (domain, problem, constrained) = match crate::constraints::gate(&domain, &problem) {
        Ok(Some((d, p))) => (d, p, true),
        Ok(None) => (domain, problem, false),
        Err(reason) => return Err(SolveError::Unsupported(reason)),
    };
    let threads = if opts.threads == 0 {
        crate::par::num_threads()
    } else {
        opts.threads
    };
    let _asked = crate::parallel::asked(opts.threads);

    // FF_SAT_CLASSICAL (0.24 Phase 2): the classical/puzzle face of the
    // SAT wing on the auto router, as the smoke test it is — band
    // honestly ~0. Only classical problems reroute; a decline inside
    // solve_sat falls back to the classic path with the note kept.
    let sat_smoke = std::env::var("FF_SAT_CLASSICAL").is_ok();
    let mode = match opts.mode {
        Mode::Auto => {
            if crate::temporal::is_temporal(&domain) {
                Mode::Temporal
            } else if pddl3::has_preferences(&problem) {
                Mode::Pddl3
            } else if sat_smoke {
                Mode::Sat
            } else {
                Mode::Ff
            }
        }
        m => m,
    };

    // Portfolio is a classical-search feature: problems the portfolio's
    // members cannot represent keep their own machinery, exactly like auto.
    let mode = if mode == Mode::Portfolio
        && (crate::temporal::is_temporal(&domain) || pddl3::has_preferences(&problem))
    {
        if crate::temporal::is_temporal(&domain) {
            Mode::Temporal
        } else {
            Mode::Pddl3
        }
    } else {
        mode
    };

    match mode {
        Mode::Temporal => solve_temporal(&domain, &problem, threads),
        Mode::Pddl3 => solve_pddl3(
            &domain,
            &problem,
            seed_pair.as_ref(),
            opts,
            threads,
            constrained,
        ),
        Mode::Optimal => solve_optimal(&domain, &problem, threads, constrained),
        Mode::Sat => solve_sat(
            &domain,
            &problem,
            opts,
            threads,
            constrained,
            // From-auto smoke routing keeps auto's contract: a decline or
            // cap falls back to the classic path (notes preserved).
            opts.mode == Mode::Auto,
        ),
        _ => solve_classic(
            &domain,
            &problem,
            opts,
            threads,
            mode,
            Vec::new(),
            constrained,
        ),
    }
}

/// `Mode::Sat` (0.24, the wing): the bounded-layer SAT compilation. The
/// temporal face runs snap events + pairing + STN-taught CEGAR
/// ([`crate::sat::solve_temporal`]); the classical face runs the ∃-step
/// encoder + horizon ramp over the grounded task. Every exit keeps the
/// capped/declined honesty: a decline names its mechanism, a budget trip
/// says "no plan within horizon H", and only budget-intact UNSAT sweeps
/// claim per-horizon proofs — the word "unsolvable" appears exactly for
/// grounding-time proofs, as everywhere else.
fn solve_sat(
    domain: &crate::types::Domain,
    problem: &crate::types::Problem,
    opts: &Options,
    threads: usize,
    constrained: bool,
    from_auto: bool,
) -> Result<Solution, SolveError> {
    let cfg = crate::sat::SatCfg::from_env();
    if crate::temporal::is_temporal(domain) {
        let o = crate::sat::solve_temporal(domain, problem, threads, &cfg);
        let stats = Statistics {
            grounded_facts: o.grounded_facts,
            grounded_actions: o.grounded_actions,
            evaluated_states: 0,
            threads,
        };
        return Ok(match o.plan {
            Some(tp) => {
                let steps = timed_steps(&tp);
                Solution {
                    solved: true,
                    mode: Mode::Sat,
                    plan: Some(Plan {
                        length: steps.len(),
                        steps,
                        metric: None,
                        makespan: Some(tp.makespan),
                    }),
                    statistics: stats,
                    notes: o.notes,
                }
            }
            None => unsolved(Mode::Sat, stats, o.notes),
        });
    }
    if pddl3::has_preferences(problem) {
        let notes = vec![
            "SAT encoder declined: PDDL3 preferences (the wing is STRIPS/temporal only)"
                .to_string(),
        ];
        return Ok(unsolved(
            Mode::Sat,
            Statistics {
                threads,
                ..Default::default()
            },
            notes,
        ));
    }
    let task = match do_ground(domain, problem, threads)? {
        Grounded::Task(t) => t,
        Grounded::Trivial => return Ok(trivial(Mode::Sat, threads)),
        Grounded::Unsolvable(why) => {
            return Ok(unsolved(
                Mode::Sat,
                Statistics {
                    threads,
                    ..Default::default()
                },
                vec![format!("unsolvable at grounding: {why}")],
            ));
        }
        Grounded::Budget(why) => {
            return Ok(unsolved(
                Mode::Sat,
                Statistics {
                    threads,
                    ..Default::default()
                },
                vec![format!("grounding stopped at the declared budget: {why}")],
            ));
        }
    };
    let groups = crate::invariants::synthesize(domain, &task);
    let o = crate::sat::solve_classical(&task, &groups, &cfg);
    match o.plan {
        Some(ops) => {
            let steps = steps_of(&task, &ops, None);
            Ok(Solution {
                solved: true,
                mode: Mode::Sat,
                plan: Some(Plan {
                    length: steps.len(),
                    steps,
                    metric: None,
                    makespan: None,
                }),
                statistics: stats(&task, 0, threads),
                notes: o.notes,
            })
        }
        None if from_auto => {
            // The smoke opt-in must not cost auto a solve: fall back to
            // the classic route, notes carried.
            let mut notes = o.notes;
            notes.push("FF_SAT_CLASSICAL: SAT found no plan; fell back to the classic path".into());
            solve_classic(domain, problem, opts, threads, Mode::Ff, notes, constrained)
        }
        None => Ok(unsolved(Mode::Sat, stats(&task, 0, threads), o.notes)),
    }
}

/// THE VARIABLE COVER RECEIPT (0.31 Lane C.0, `FF_VARS_DEBUG=1`): what a
/// multi-valued (SAS+) view of this task would cost, read off the mutex
/// groups `invariants::synthesize` already finds -- the abstraction
/// heuristics of Lane C want variables, and this is the only place the
/// engine could already have them. One stderr line: the groups, how many
/// facts they cover of the task's, the largest group, and the synthesis
/// time. Never affects the search; a probe reads it over the opt boards
/// (`benchmarks/probes-0.31/opt/vars.py`).
fn vars_debug(domain: &crate::types::Domain, task: &crate::packed::PackedTask) {
    ground_debug(task);
    if std::env::var("FF_VARS_DEBUG").is_err() {
        return;
    }
    let t0 = crate::clock::Clock::now();
    let groups = crate::invariants::synthesize(domain, task);
    let secs = t0.elapsed_secs();
    // The cover `vars.rs` would take (so `FF_INV_TRIM` shows here too):
    // disjoint groups, largest first, every uncovered fact its own binary
    // variable.
    let cover = crate::vars::Variables::from_groups(task.n_facts, &groups);
    let multi: Vec<&Vec<u32>> = cover.vars.iter().filter(|v| v.len() >= 2).collect();
    let in_groups: usize = multi.iter().map(|v| v.len()).sum();
    let largest = multi.iter().map(|v| v.len()).max().unwrap_or(0);
    let singletons = task.n_facts - in_groups;
    eprintln!(
        "vars: {} groups, {} disjoint ({} facts of {} covered, largest {}), {} singletons, {} variables, {:.3}s",
        groups.len(),
        multi.len(),
        in_groups,
        task.n_facts,
        largest,
        singletons,
        multi.len() + singletons,
        secs
    );
    // THE SOUNDNESS FIXTURE (0.32 Lane V.0, `FF_INV_CHECK=1`): every group
    // at-most-one in every state of a batch of random walks.
    if std::env::var("FF_INV_CHECK").is_ok() {
        let (states, bad) = crate::invariants::violations_on_walks(task, &groups, 20, 200);
        eprintln!(
            "inv check: {} groups, {} states, {} violations",
            groups.len(),
            states,
            bad
        );
    }
    if std::env::var("FF_VARS_DEBUG").is_ok_and(|v| v == "exit") {
        std::process::exit(0);
    }
}

/// THE GROUNDER'S BYTES-PER-OP RECEIPT (0.31 Phase 0.6, `FF_GROUND_DEBUG=1`):
/// the grounding class (folding, caldera, organic-synthesis, storage-
/// complex -- ~50 rows) sits at 5.9 of 6 GB before any search; one line
/// after grounding with the ops, the facts, the process's resident bytes
/// and the bytes per op names whether the fat is in the task's own
/// representation or in what grounding left behind. Never affects the
/// search.
fn ground_debug(task: &crate::packed::PackedTask) {
    if std::env::var("FF_GROUND_DEBUG").is_err() {
        return;
    }
    let rss = crate::mem::resident_bytes();
    eprintln!(
        "ground: {} ops, {} facts, {} conditional-effect rows, resident {} bytes, {} bytes/op",
        task.n_ops,
        task.n_facts,
        task.cond.flat.len(),
        rss.map_or("?".to_string(), |b| b.to_string()),
        rss.map_or("?".to_string(), |b| (b / task.n_ops.max(1) as u64)
            .to_string())
    );
}

/// `Mode::Optimal` (0.19 Phase 2, LM-cut 0.20): A* + an admissible
/// heuristic (LM-cut by default, h^max behind `FF_NO_LMCUT=1`) over the
/// classical grounding, proof-or-nothing — see [`crate::optimal`].
/// Problems outside the certified scope (temporal, preferences,
/// non-constant costs) return unsolved with a named note, never an
/// uncertified plan.
fn solve_optimal(
    domain: &crate::types::Domain,
    problem: &crate::types::Problem,
    threads: usize,
    // The constraint gate compiled monitor machinery in: stay orbit-free
    // (solve_classic's rule).
    constrained: bool,
) -> Result<Solution, SolveError> {
    let stats0 = Statistics {
        threads,
        ..Default::default()
    };
    if crate::temporal::is_temporal(domain) {
        return Ok(unsolved(
            Mode::Optimal,
            stats0,
            vec!["optimal mode is classical-only (temporal problem)".into()],
        ));
    }
    if pddl3::has_preferences(problem) {
        return Ok(unsolved(
            Mode::Optimal,
            stats0,
            vec!["optimal mode is classical-only (PDDL3 preferences)".into()],
        ));
    }
    let task = match do_ground(domain, problem, threads)? {
        Grounded::Task(t) => {
            vars_debug(domain, &t);
            t
        }
        Grounded::Trivial => return Ok(trivial(Mode::Optimal, threads)),
        Grounded::Unsolvable(why) => {
            return Ok(unsolved(
                Mode::Optimal,
                stats0,
                vec![format!("unsolvable at grounding: {why}")],
            ));
        }
        Grounded::Budget(why) => {
            return Ok(unsolved(
                Mode::Optimal,
                stats0,
                vec![format!("grounding stopped at the declared budget: {why}")],
            ));
        }
    };
    let cf = crate::costs::metric_fluent(problem).and_then(|d| task.fluent_id(&d));
    let mut pdb_notes: Vec<String> = Vec::new();
    // THE SYMBOLIC SEARCH (0.32 Lane V.2, `crate::symbolic`), ahead of the
    // A*: `FF_OPT_SYM=1` (both directions), `fw` or `bw`. In scope --
    // STRIPS with integer action costs, no compiled constraint -- it
    // either proves (a plan replayed on the task, or no plan) or stops at
    // its node budget or the wall, and a stop is a note: the A* below
    // runs on whatever wall is left. Ahead of the pattern databases too,
    // so a shared wall is not spent on a build the proof did not need.
    //
    // ON BY DEFAULT from 2026-12-10 (the boards whole, read with a tenth
    // of the wall: 727 of the cover's 1,672 optimal cells for the 626 of
    // the planner as it shipped, no cost disagreement) -- the lane's
    // configuration is the default of this route: the symbolic search
    // from both ends in a tenth of the wall, then the A* under the iPDB
    // collection, both over the cover with its fixes and its
    // exactly-one marks. `FF_OPT_LANE_V=0` is the route as it shipped in
    // 0.31; each switch below still overrides its own part. A compiled
    // constraint keeps the 0.31 route unless a switch asks otherwise.
    let lane_v = !constrained && !std::env::var("FF_OPT_LANE_V").is_ok_and(|v| v.trim() == "0");
    let lane_var = |key: &str, default: &str| {
        std::env::var(key)
            .ok()
            .or_else(|| lane_v.then(|| default.to_string()))
            .map(|v| v.trim().to_ascii_lowercase())
    };
    // The cover of this route: the fixes and the exactly-one marks are
    // the lane's unless the environment names them (`FF_INV`,
    // `FF_INV_<NAME>`, `FF_PDB_EXACT`). Named here, not switched in the
    // environment: the satisficing consumers of the mutex groups are not
    // part of what was read.
    let lane_cover = || {
        let named = std::env::var("FF_INV").is_ok();
        let all = lane_v && !named;
        let opts = if all {
            crate::invariants::InvOpts::all()
        } else {
            crate::invariants::InvOpts::from_env()
        };
        let groups = crate::invariants::synthesize_with(domain, &task, opts);
        let trim = all || crate::invariants::inv_flag("TRIM");
        let mut vars = crate::vars::Variables::from_groups_with(task.n_facts, &groups, trim);
        let exact = match std::env::var("FF_PDB_EXACT") {
            Ok(v) => v != "0",
            Err(_) => lane_v,
        };
        if exact {
            vars.mark_exact(&task);
        }
        (groups, vars)
    };
    let sym_mode = lane_var("FF_OPT_SYM", "1").filter(|v| v == "1" || v == "fw" || v == "bw");
    if let (Some(mode), false) = (sym_mode, constrained) {
        let t0 = crate::clock::Clock::now();
        let (sym_groups, vars) = lane_cover();
        match crate::optimal::op_costs(&task, cf) {
            Err(why) => pdb_notes.push(format!("symbolic: not run ({why})")),
            Ok(costs) => {
                // A node is 12 bytes, its table slot 4 to 8, its cache
                // line 16 at a quarter of the table: 48 keeps it honest.
                let cfg = crate::symbolic::Config {
                    max_nodes: std::env::var("FF_OPT_SYM_NODES")
                        .ok()
                        .and_then(|v| v.trim().parse::<usize>().ok())
                        .unwrap_or(crate::search::retained_bytes_budget() / 48)
                        .min(u32::MAX as usize / 2),
                    direction: match mode.as_str() {
                        "fw" => crate::symbolic::Direction::Forward,
                        "bw" => crate::symbolic::Direction::Backward,
                        _ => crate::symbolic::Direction::Both,
                    },
                    relation_cap: 100_000,
                    // `FF_OPT_SYM_ORDER=0`: the variables as the layer
                    // lists them, for the A/B of the ordering pass.
                    reorder: std::env::var("FF_OPT_SYM_ORDER").map_or(true, |v| v.trim() != "0"),
                    // `FF_OPT_SYM_MERGE=0`: relations of one written-variable
                    // set only, for the A/B of the merging.
                    merge: std::env::var("FF_OPT_SYM_MERGE").map_or(true, |v| v.trim() != "0"),
                    // `FF_OPT_SYM_MUTEX=0`: no mutex group conjoined on
                    // the backward side.
                    mutex_groups: if std::env::var("FF_OPT_SYM_MUTEX")
                        .is_ok_and(|v| v.trim() == "0")
                    {
                        Vec::new()
                    } else {
                        sym_groups
                    },
                    out_of_time: {
                        // `FF_OPT_SYM_SHARE=<0..1>`: the share of the wall
                        // left that the symbolic search may take before
                        // it hands over to the A* (a tenth, as read; 1
                        // is the whole of it). A run with no wall has no
                        // share to take: there the search stops after
                        // `FF_OPT_SYM_SECS` seconds (60; not read -- the
                        // boards all run under a wall), so the A* is
                        // not kept waiting on a search that is not
                        // closing.
                        let share = std::env::var("FF_OPT_SYM_SHARE")
                            .ok()
                            .and_then(|v| v.trim().parse::<f64>().ok())
                            .filter(|s| *s > 0.0 && *s <= 1.0)
                            .unwrap_or(0.1);
                        let floor = crate::search::wall_remaining_secs()
                            .map_or(0.5, |r| (r * (1.0 - share)).max(0.5));
                        let own = std::env::var("FF_OPT_SYM_SECS")
                            .ok()
                            .and_then(|v| v.trim().parse::<f64>().ok())
                            .filter(|s| *s > 0.0)
                            .unwrap_or(60.0);
                        let started = crate::clock::Clock::now();
                        std::rc::Rc::new(move || match crate::search::wall_remaining_secs() {
                            Some(r) => r <= floor,
                            None => started.elapsed_secs() >= own,
                        })
                    },
                };
                let o = crate::symbolic::solve(&task, &vars, cf, &costs, &cfg);
                let receipt = format!(
                    "{} bits, {} relation(s), {} image(s), layers {}+{}, {} step(s) undone, peak {} nodes, order {:.3}s, {:.3}s",
                    o.bits,
                    o.relations,
                    o.images,
                    o.layers.0,
                    o.layers.1,
                    o.undone,
                    o.peak_nodes,
                    o.order_secs,
                    t0.elapsed_secs()
                );
                let stats = Statistics {
                    grounded_facts: task.fact_names.len(),
                    grounded_actions: task.n_ops,
                    evaluated_states: o.images,
                    threads,
                };
                match (o.proven, o.ops) {
                    (true, Some(ops)) => {
                        let ops: Vec<usize> = ops.iter().map(|&o| o as usize).collect();
                        let steps = steps_of(&task, &ops, None);
                        pdb_notes.push(format!(
                            "PROVEN OPTIMAL: cost {} certified by symbolic search ({receipt})",
                            o.cost
                        ));
                        return Ok(Solution {
                            solved: true,
                            mode: Mode::Optimal,
                            plan: Some(Plan {
                                length: steps.len(),
                                steps,
                                metric: cf.map(|_| o.cost),
                                makespan: None,
                            }),
                            statistics: stats,
                            notes: pdb_notes,
                        });
                    }
                    (true, None) => {
                        pdb_notes.push(format!(
                            "PROVEN UNSOLVABLE: the symbolic search exhausted a side ({receipt})"
                        ));
                        return Ok(unsolved(Mode::Optimal, stats, pdb_notes));
                    }
                    _ => pdb_notes.push(format!(
                        "symbolic: stopped ({}; {receipt})",
                        o.stopped.unwrap_or_default()
                    )),
                }
            }
        }
    }
    // THE PATTERN DATABASES (0.31 Lane C.1, `crate::pdb`). `FF_OPT_PDB=1`:
    // the goal pattern over the mutex-group variables, under a state cap
    // (`FF_OPT_PDB_CAP`, 2^20). `FF_OPT_PDB=ipdb`: the iPDB collection
    // under saturated cost partitioning, diversified orders max()ed
    // (`FF_OPT_PDB_CAP` the per-pattern cap there, 2^16;
    // `FF_OPT_PDB_TOTAL` the collection's, 2^22). Either is built once
    // here under a quarter of the remaining wall and installed for every
    // engine of the ladder below. A refusal is a note and nothing else --
    // the A* runs on LM-cut as before. The iPDB collection is the default
    // with the lane (above); `FF_OPT_PDB=0` is LM-cut alone. With no wall
    // the build has 15 s, what it had under the boards' 60.
    let pdb_mode = lane_var("FF_OPT_PDB", "ipdb").filter(|v| v == "1" || v == "ipdb");
    let _pdb_guard = if let Some(mode) = pdb_mode {
        let env_usize = |k: &str| {
            std::env::var(k)
                .ok()
                .and_then(|v| v.trim().parse::<usize>().ok())
                .filter(|c| *c >= 2)
        };
        let cap =
            env_usize("FF_OPT_PDB_CAP").unwrap_or(if mode == "ipdb" { 1 << 16 } else { 1 << 20 });
        let vars = std::sync::Arc::new(lane_cover().1);
        let limits = crate::pdb::Limits {
            max_states: cap,
            max_edges: cap.saturating_mul(32),
            deadline: Some((
                crate::clock::Clock::now(),
                crate::search::wall_remaining_secs().map_or(15.0, |rem| 0.25 * rem),
            )),
        };
        let costs = crate::optimal::op_costs(&task, cf).map_err(|e| format!("costs: {e}"));
        let built: Result<(crate::pdb::Collection, String), String> = if mode == "ipdb" {
            let cfg = crate::pdb::IpdbConfig {
                pattern_cap: cap,
                collection_cap: env_usize("FF_OPT_PDB_TOTAL").unwrap_or(1 << 22),
                ..Default::default()
            };
            costs.and_then(|costs| {
                crate::pdb::ipdb(&task, vars.clone(), &costs, &cfg, &limits).map(|(c, rc)| {
                    let sizes: Vec<String> = rc
                        .patterns
                        .iter()
                        .map(|p| p.len().to_string())
                        .collect();
                    let line = format!(
                        "pdb: iPDB {} pattern(s) of {} variables ({} multi-valued), sizes [{}], {} step(s), {} candidate(s) built, {} refused, {} of {} SCP order(s) kept, {} abstract states, h(init) {}, built in {:.3}s, stopped: {}",
                        rc.patterns.len(),
                        vars.len(),
                        vars.multi_valued(),
                        sizes.join(","),
                        rc.steps,
                        rc.candidates_built,
                        rc.candidates_refused,
                        rc.orders_kept,
                        rc.orders_tried,
                        c.n_states(),
                        rc.h_init,
                        rc.secs,
                        rc.stop
                    );
                    (c, line)
                })
            })
        } else {
            let pattern = crate::pdb::Pdb::goal_pattern(&vars, &task, cap);
            costs
                .and_then(|costs| {
                    crate::pdb::Pdb::build(&task, vars.clone(), pattern, &costs, &limits)
                })
                .map(|p| {
                    let line = format!(
                        "pdb: {} of {} variables in the pattern ({} multi-valued), {} abstract states, {} edges, built in {:.3}s",
                        p.pattern.len(),
                        vars.len(),
                        vars.multi_valued(),
                        p.n_states,
                        p.n_edges,
                        p.build_secs
                    );
                    (
                        crate::pdb::Collection::single(std::sync::Arc::new(p)),
                        line,
                    )
                })
        };
        match built {
            Ok((c, line)) => {
                pdb_notes.push(line);
                if std::env::var("FF_WALL_DEBUG").is_ok() {
                    eprintln!("wall: {}", pdb_notes.last().unwrap());
                }
                Some(crate::pdb::install_collection(Some(std::sync::Arc::new(c))))
            }
            Err(why) => {
                pdb_notes.push(format!("pdb: not built ({why})"));
                if std::env::var("FF_WALL_DEBUG").is_ok() {
                    eprintln!("wall: {}", pdb_notes.last().unwrap());
                }
                None
            }
        }
    } else {
        None
    };
    // The optimal ladder's OWN byte model (0.22 Phase 2 lever 2): its
    // best_g memo retains a full StateKey per stored node, which the
    // satisficing model never counted — see `opt_per_node_model_bytes`.
    let max_nodes = crate::search::opt_node_cap_for(&task);
    if std::env::var("FF_WALL_DEBUG").is_ok() {
        eprintln!(
            "wall: opt node cap {max_nodes} ({} model bytes/node, {} retained-byte budget)",
            crate::search::opt_per_node_model_bytes(&task),
            crate::search::retained_bytes_budget()
        );
    }
    // The 0.22 Phase 6 L1 consumer: orbit-canonical visited keys on the
    // proof ladder (child-snack's factorial core is the constituency).
    // The L2 gate inside detection bails any cost shape σ cannot fix.
    // The iso-aware entry (0.23 Phase 4 probe 1): optimal A* is the one
    // classical consumer wired for the relaxed goal test, so it alone
    // may receive designations under FF_ORBIT_ISO=1; flag off this is
    // detect_classical byte-for-byte.
    let orbit = if constrained {
        None
    } else {
        crate::orbits::detect_classical_iso(domain, problem, &task)
    };
    // The orbit RECEIPT (0.31 C.s): what symmetry the optimal search
    // actually dedups under, in the notes where a sweep can count it —
    // detection narrated only under `FF_ORBIT_DEBUG` before, so the
    // unsolved opt cells' orbit count was unknowable from the rows.
    pdb_notes.push(match &orbit {
        None => "orbits: none (no usable object symmetry)".to_string(),
        Some(om) => {
            let sizes: Vec<usize> = om.orbits.iter().map(|o| o.facts.len()).collect();
            let log10_group: f64 = sizes
                .iter()
                .map(|&k| (2..=k).map(|i| (i as f64).log10()).sum::<f64>())
                .sum();
            format!(
                "orbits: {} orbit(s), members {:?}, group ~10^{:.1}{}",
                sizes.len(),
                sizes,
                log10_group,
                if om.iso.is_some() { ", goal-iso" } else { "" }
            )
        }
    });
    let o = crate::optimal::solve(&task, cf, max_nodes, orbit.as_ref());
    let stats = Statistics {
        grounded_facts: task.fact_names.len(),
        grounded_actions: task.n_ops,
        evaluated_states: o.evaluated,
        threads,
    };
    let mut sol = if let Some(why) = o.reject {
        unsolved(Mode::Optimal, stats, vec![why])
    } else {
        match (o.ops, o.proven) {
            (Some(ops), true) => {
                let steps = steps_of(&task, &ops, None);
                Solution {
                    solved: true,
                    mode: Mode::Optimal,
                    plan: Some(Plan {
                        length: steps.len(),
                        steps,
                        metric: cf.map(|_| o.cost),
                        makespan: None,
                    }),
                    statistics: stats,
                    notes: vec![format!(
                        "PROVEN OPTIMAL: cost {} certified by A* + admissible {} ({} expansions)",
                        o.cost, o.heuristic, o.expanded
                    )],
                }
            }
            (None, true) => unsolved(
                Mode::Optimal,
                stats,
                vec!["PROVEN UNSOLVABLE: A* exhausted the reachable space".into()],
            ),
            // Name the budget that actually stopped the last pass. Until 0.28
            // a clock trip wore the node-cap note, and the 0.27 cut's 937
            // "node cap reached" rows were mostly the 60 s wall.
            _ if o.clock_tripped => unsolved(
                Mode::Optimal,
                stats,
                vec![format!(
                    "inconclusive: wall reached after {} expansions — no certificate, no plan reported",
                    o.expanded
                )],
            ),
            _ => unsolved(
                Mode::Optimal,
                stats,
                vec![format!(
                    "inconclusive: node cap reached after {} expansions — no certificate, no plan reported",
                    o.expanded
                )],
            ),
        }
    };
    // The database's receipt rides ahead of the verdict (0.31 Lane C.1).
    if !pdb_notes.is_empty() {
        pdb_notes.append(&mut sol.notes);
        sol.notes = pdb_notes;
    }
    Ok(sol)
}

/// Decompose a temporal goal into solvable contracts, solve and stitch them, and
/// return the inspectable [`Decomposition`]. This always runs the partition-and-
/// resolve decomposer (independent of the `FF_TDECOMP` flag): a goal too big for the
/// one-shot temporal search is split into ordered sub-contracts — each solved whole
/// and verified — then stitched into one validated plan. A goal that can't be split
/// (or whose split doesn't validate) falls back to a single monolithic contract.
pub fn decompose(
    domain_src: &str,
    problem_src: &str,
    opts: &Options,
) -> Result<Decomposition, SolveError> {
    let domain = parser::parse_domain(domain_src).map_err(SolveError::DomainParse)?;
    let problem = parser::parse_problem(problem_src).map_err(SolveError::ProblemParse)?;
    let (domain, problem) =
        crate::derived::compile(&domain, &problem).map_err(SolveError::Derived)?;
    // The constraints gate: timed operators and soft-on-temporal keep NAMED
    // rejections; hard untimed constraints pass — classical inputs compiled
    // here, temporal inputs vetted and compiled post-snap inside the
    // temporal pipeline (0.23 Phase 2; the decomposer solves them
    // monolithically). `constrained` drives the classical TRAJ-END step
    // strip below — temporal plans never carry the step at all.
    let (domain, problem, constrained) = match crate::constraints::gate(&domain, &problem) {
        Ok(Some((d, p))) => (d, p, true),
        Ok(None) => (domain, problem, false),
        Err(reason) => return Err(SolveError::Unsupported(reason)),
    };
    let threads = if opts.threads == 0 {
        crate::par::num_threads()
    } else {
        opts.threads
    };
    let _asked = crate::parallel::asked(opts.threads);

    let mut notes = Vec::new();
    if !crate::temporal::is_temporal(&domain) {
        notes.push(
            "decomposition targets temporal (durative-action) goals; this domain has none".into(),
        );
    }

    match crate::tresolve::decompose(&domain, &problem, threads) {
        Some(d) => {
            let contracts = d
                .contracts
                .iter()
                .enumerate()
                .map(|(i, cr)| Contract {
                    index: i,
                    goal: cr.goal.clone(),
                    steps: strip_end_steps(timed_steps(&cr.plan), constrained),
                    makespan: cr.plan.makespan,
                    offset: cr.offset,
                })
                .collect();
            let steps = strip_end_steps(timed_steps(&d.plan), constrained);
            if d.monolithic {
                notes.push(
                    "goal could not be split into independent contracts; solved monolithically"
                        .into(),
                );
            }
            Ok(Decomposition {
                solved: true,
                contracts,
                plan: Some(Plan {
                    length: steps.len(),
                    steps,
                    metric: None,
                    makespan: Some(d.plan.makespan),
                }),
                monolithic: d.monolithic,
                notes,
            })
        }
        None => {
            notes.push("no plan found (decomposed or monolithic)".into());
            Ok(Decomposition {
                solved: false,
                contracts: Vec::new(),
                plan: None,
                monolithic: false,
                notes,
            })
        }
    }
}

fn solve_temporal(
    domain: &crate::types::Domain,
    problem: &crate::types::Problem,
    threads: usize,
) -> Result<Solution, SolveError> {
    // FF_TDECOMP routes through the partition-and-resolve decomposer (Phase B), the
    // same gate as the text path (run_planner); the default is `temporal::solve` —
    // the monolithic search plus its on-failure escalation ladder.
    // The score rides the solve (0.28 Lane S): the preference tiers build
    // their scorer BEFORE the quality chase, so a banked plan's report never
    // waits on a grounding paid after the wall. The decomposer path keeps
    // the post-hoc call -- it has no tiers to bank from.
    let result = if crate::features::tdecomp() {
        crate::tresolve::solve(domain, problem, threads).map(|plan| {
            let score = crate::temporal::score_soft(domain, problem, &plan);
            crate::temporal::ScoredPlan {
                plan,
                score,
                unscored: false,
            }
        })
    } else {
        crate::temporal::solve_scored(domain, problem, threads)
    };
    match result {
        Some(crate::temporal::ScoredPlan {
            plan: tp,
            score,
            unscored,
        }) => {
            // The complex-preferences entry (0.25 Phase 2): a temporal
            // plan's PDDL3 preferences are scored against the ORIGINAL
            // pair — the metric and the violated-instance list ride the
            // Solution; None means the pair carries none.
            let mut notes = Vec::new();
            if let Some(s) = &score {
                let viol = if s.violated.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", s.violated.join(", "))
                };
                let m = match (s.metric, problem.metric.is_some()) {
                    (Some(m), _) => format!("; metric {m}"),
                    (None, true) => "; metric not evaluable by the scorer".into(),
                    (None, false) => String::new(), // no :metric declared
                };
                notes.push(format!(
                    "PDDL3 preferences scored post-hoc: {} satisfied, {} \
                     violated{viol}{m}",
                    s.satisfied,
                    s.violated.len(),
                ));
            } else if unscored {
                // A valid plan with no metric beats a metric with no plan
                // (0.28 Lane S): the scorer grounds the ORIGINAL pair, and
                // a banked plan that arrives with the wall nearly spent --
                // or whose scorer does not fit the memory budget (Lane M) --
                // is reported without it rather than lost to the kill.
                notes.push(
                    "PDDL3 preferences NOT scored: the wall or the memory budget left \
                     no room to build the scorer; the plan is valid, its metric is omitted"
                        .into(),
                );
            }
            let steps = timed_steps(&tp);
            Ok(Solution {
                solved: true,
                mode: Mode::Temporal,
                plan: Some(Plan {
                    length: steps.len(),
                    steps,
                    metric: score.as_ref().and_then(|s| s.metric),
                    makespan: Some(tp.makespan),
                }),
                statistics: Statistics {
                    threads,
                    ..Default::default()
                },
                notes,
            })
        }
        None => {
            // The unsolved story (0.25 Phase 4 — the early-exit
            // classification found 35 rows whose reason nobody recorded):
            // one observable, wall-vs-budget, splits the two big classes
            // — a ladder that stopped AT the wall vs one that exhausted
            // its own budgets with wall still on the table (the refill
            // hand-back / instant-exhaust shapes). The runner plumbs this
            // into the raws' notes column, so the standings can classify
            // without a decode next time.
            let mut note = match crate::search::wall_remaining_secs() {
                Some(rem) if rem > 1.0 => {
                    format!("temporal ladder exhausted its budgets with {rem:.0} s of wall left")
                }
                Some(_) => "temporal ladder stopped at the wall".to_string(),
                None => "temporal ladder exhausted its budgets (no wall armed)".to_string(),
            };
            // What the wall was spent on (0.29 Lane 3's kill clause): the
            // node-cap refill rounds, if any ran.
            let refilled = crate::temporal::refill_scale_reached();
            if refilled > 1 {
                note.push_str(&format!(
                    " after refilling the temporal node cap to x{refilled}"
                ));
            }
            Ok(unsolved(
                Mode::Temporal,
                Statistics {
                    threads,
                    ..Default::default()
                },
                vec![note],
            ))
        }
    }
}

fn solve_classic(
    domain: &crate::types::Domain,
    problem: &crate::types::Problem,
    opts: &Options,
    threads: usize,
    mode: Mode,
    extra_notes: Vec<String>,
    // The constraint gate compiled: strip the synthetic TRAJ-END step
    // from the reported plan (0.8 END construction).
    strip_end: bool,
) -> Result<Solution, SolveError> {
    let mut notes = extra_notes;
    // The matrix hatch's grounding receipt (0.31 Phase 0.5): a rung's solo
    // time on a cell includes the grounding the ladder pays once, so the
    // allocator subtracts it; reported only under `FF_RUNG_ONLY`, where the
    // note is a measurement and not noise.
    let t_ground = crate::clock::Clock::now();
    let task = match do_ground(domain, problem, threads)? {
        Grounded::Task(t) => {
            if std::env::var("FF_RUNG_ONLY").is_ok() {
                notes.push(format!("ground: {:.3}s", t_ground.elapsed_secs()));
            }
            vars_debug(domain, &t);
            t
        }
        Grounded::Trivial => return Ok(trivial(mode, threads)),
        Grounded::Unsolvable(why) => {
            notes.push(format!("unsolvable at grounding: {why}"));
            return Ok(unsolved(
                mode,
                Statistics {
                    threads,
                    ..Default::default()
                },
                notes,
            ));
        }
        Grounded::Budget(why) => {
            notes.push(format!("grounding stopped at the declared budget: {why}"));
            return Ok(unsolved(
                mode,
                Statistics {
                    threads,
                    ..Default::default()
                },
                notes,
            ));
        }
    };

    // THE RED-BLACK INSTANCE (0.31 Lane D, `redblack.rs`): built here,
    // where the domain is in hand for the mutex-group cover, only under
    // `FF_RB=1` (LAMA's h) or `FF_RUNG_ONLY=rb` (the rung), and installed
    // on this thread for the ladder below; the guard clears it when the
    // solve returns. Unset, nothing is built and no note is written.
    let _rb_guard = if crate::redblack::requested() {
        let rb = crate::redblack::RedBlack::from_task(domain, &task);
        let line = rb.note(&task);
        if std::env::var("FF_WALL_DEBUG").is_ok() {
            eprintln!("wall: {line}");
        }
        notes.push(line);
        Some(crate::redblack::install(Some(std::sync::Arc::new(rb))))
    } else {
        None
    };
    // The classical orbit consumer (0.22 Phase 6): canonical visited
    // keys for the best-first dedup, the partition passdown, and the
    // B&B cost sweep. Constrained (monitor-compiled) tasks stay
    // orbit-free — a trajectory constraint can distinguish members over
    // time in ways the compiled artifacts alone are not re-audited for.
    let orbit = if strip_end {
        None
    } else {
        crate::orbits::detect_classical(domain, problem, &task)
    };
    // The matrix hatch's two ROUTES (0.31 Phase 0.5, `search.rs`
    // `FF_RUNG_ONLY`): `partition` and `portfolio` are modes, not rungs of
    // the ladder, so they are mapped here, before the ladder is entered.
    let mode = match std::env::var("FF_RUNG_ONLY").ok().as_deref().map(str::trim) {
        Some(v) if v.eq_ignore_ascii_case("partition") => Mode::Partition,
        Some(v) if v.eq_ignore_ascii_case("portfolio") => Mode::Portfolio,
        _ => mode,
    };
    let (ops, evaluated) = if mode == Mode::Portfolio {
        let o = crate::portfolio::solve(&task, threads, opts.search_cfg());
        if let Some(w) = o.winner {
            notes.push(format!("portfolio: solved by member `{w}`"));
        }
        (o.ops, o.evaluated)
    } else if mode == Mode::Partition {
        let groups = crate::invariants::synthesize(domain, &task);
        match resolve::solve(&task, threads, opts.search_cfg(), &groups, orbit.as_ref()) {
            Solved::Plan(ops, _) => {
                notes.push("partition: solved by partition-and-resolve".into());
                (Some(ops), 0)
            }
            Solved::Unsolvable { .. } => (None, 0),
        }
    } else {
        // THE PARTITION RUNG (0.30 Lane 6). In auto, before the ladder: one
        // bounded partition-and-resolve attempt under a slice of the wall
        // that is left (`FF_PARTITION_RUNG_FRAC`, 0.5), the ladder after
        // it with the rest. Under `--mode partition` at 60 s the route
        // solved six pathways cells the ladder never reaches on any
        // budget (i17 at 34 s, i19, i21 and their strips twins at 7-29 s)
        // and nothing on trucks, pipesworld, rovers or storage; a key on
        // the task (`lane6/groups.tsv`) does not exist -- every variant
        // decomposes -- so the attempt is a rung with a slice, as LAMA
        // is, and the whole classical board is its measure. Only with a
        // wall armed (the slice must exist), never on a constrained task
        // (`strip_end`: the monitor-compiled goal is not decomposable).
        //
        // MEASURED OUT (docs/roadmap-0.30.md, Lane 6): on the whole
        // propositional board the rung's half-wall cost the first attempt
        // on 26 cells the ladder solves late (first-attempt -26 [-39, -15])
        // against the pathways six it gains -- with the ladder handed its
        // own wall and the cascade's clock fixed. Opt-in only, under
        // `FF_PARTITION_RUNG=1`; the default ladder is 0.29.0's.
        let ehc_first = opts.search != Search::BestFirst;
        let rung_on =
            opts.mode == Mode::Auto && !strip_end && std::env::var("FF_PARTITION_RUNG").is_ok();
        let from_rung = if rung_on {
            let frac = std::env::var("FF_PARTITION_RUNG_FRAC")
                .ok()
                .and_then(|v| v.trim().parse::<f64>().ok())
                .filter(|f| *f > 0.0 && *f < 1.0)
                .unwrap_or(0.5);
            // A floor of ten seconds: on a 3 s wall (tests/ladder_wall.rs,
            // the openstacks shape) the rung's half left the ladder too
            // little, and a partition attempt does nothing useful in a
            // second or two anyway. Short walls are the ladder's.
            match search::wall_remaining_secs() {
                Some(rem) if rem >= 10.0 => {
                    let slice = search::tighten_deadline(rem * (1.0 - frac));
                    if slice.is_some() {
                        let groups = crate::invariants::synthesize(domain, &task);
                        let r = resolve::solve(
                            &task,
                            threads,
                            opts.search_cfg(),
                            &groups,
                            orbit.as_ref(),
                        );
                        drop(slice);
                        match r {
                            Solved::Plan(ops, _) => Some(ops),
                            Solved::Unsolvable { .. } => {
                                // The ladder after the rung is judged
                                // against what it is handed, not the
                                // whole wall (search.rs `LADDER_BASE`).
                                let left = search::wall_remaining_secs();
                                if let Some(left) = left {
                                    search::hand_ladder_wall(left);
                                }
                                if std::env::var("FF_WALL_DEBUG").is_ok() {
                                    eprintln!(
                                        "wall: partition rung handed down (remaining {left:?})"
                                    );
                                }
                                None
                            }
                        }
                    } else {
                        None
                    }
                }
                _ => None,
            }
        } else {
            None
        };
        if let Some(ops) = from_rung {
            notes.push("partition rung: solved by partition-and-resolve".into());
            (Some(ops), 0)
        } else {
            let o = search::plan(&task, threads, opts.search_cfg(), ehc_first, orbit.as_ref());
            if o.ehc_fell_back && o.ops.is_some() {
                notes.push("EHC found no improving state; used weighted best-first".into());
            }
            // The rung that produced the plan, as the ladder narrates it
            // (0.31 Phase 0.5): the matrix reads it from the JSON.
            if let Some(rung) = search::take_solved_by() {
                if o.ops.is_some() {
                    notes.push(format!("rung: solved by {rung}"));
                }
            }
            // The parallel portfolio's line (0.31 Lane A′), solved or not:
            // a sweep row must say the timing-dependent mode ran.
            if let Some(line) = crate::parallel::take_note() {
                notes.push(line);
            }
            (o.ops, o.evaluated)
        }
    };

    match ops {
        Some(mut ops) => {
            // IPC6 `:action-costs`: report the metric's real value and run the
            // anytime cost-improvement sweep (0.9 Phase 2). The first plan
            // above is untouched machinery — only this polish pass is new.
            let mut metric = None;
            let mut sweep_evals = 0;
            if let Some(cf) =
                crate::costs::metric_fluent(problem).and_then(|disp| task.fluent_id(&disp))
            {
                match crate::costs::plan_cost(&task, cf, &ops) {
                    Some(c0) if opts.optimize => {
                        let r = crate::costs::improve(
                            &task,
                            cf,
                            ops,
                            c0,
                            threads,
                            opts.search_cfg(),
                            evaluated,
                            orbit.as_ref(),
                        );
                        ops = r.ops;
                        metric = Some(r.cost);
                        sweep_evals = r.evaluated;
                        if r.improved {
                            notes.push(format!(
                                "anytime cost sweep improved plan cost {} -> {}",
                                c0, r.cost
                            ));
                        }
                        if r.proven {
                            notes.push("plan cost proven optimal".into());
                        }
                    }
                    Some(c0) => {
                        metric = Some(c0);
                        notes.push("cost metric reported, not optimized (--satisfice)".into());
                    }
                    None => notes
                        .push("metric fluent undefined at plan end; metric not reported".into()),
                }
            } else if problem.metric.is_none() && opts.optimize {
                // Metric-FREE problem: plan LENGTH is the quality measure.
                // Iterated-weight anytime (0.9 Phase 3 remainder) — bounded
                // re-searches at decreasing w_h keep the shortest plan;
                // FF_LEN_SWEEP_EVALS=0 restores first-found byte-identically.
                let len0 = ops.len();
                let (better, evals, improved) =
                    crate::costs::improve_length(&task, ops, threads, opts.search_cfg(), evaluated);
                ops = better;
                sweep_evals = evals;
                if improved {
                    notes.push(format!(
                        "iterated-weight sweep shortened plan {} -> {} steps",
                        len0,
                        ops.len()
                    ));
                }
            }
            if strip_end {
                crate::constraints::strip_end(&task, &mut ops);
            }
            let steps = steps_of(&task, &ops, None);
            Ok(Solution {
                solved: true,
                mode,
                plan: Some(Plan {
                    length: steps.len(),
                    steps,
                    metric,
                    makespan: None,
                }),
                statistics: stats(&task, evaluated + sweep_evals, threads),
                notes,
            })
        }
        None => {
            // A budget stop is NOT an unsolvability claim, and the caller
            // must be able to tell them apart without parsing a timing
            // (0.28): the note names the budget and where it bound, exactly
            // as the grounding-side stop does.
            if let Some(why) = crate::search::call_stop_reason() {
                notes.push(format!("search stopped at the declared budget: {why}"));
            }
            Ok(unsolved(mode, stats(&task, evaluated, threads), notes))
        }
    }
}

fn solve_pddl3(
    domain: &crate::types::Domain,
    problem: &crate::types::Problem,
    // The soft-constraint-free pair to find the hard-goal plan on; `None`
    // when the pair has no soft constraints (then `domain`/`problem` IS it).
    seed_pair: Option<&(crate::types::Domain, crate::types::Problem)>,
    opts: &Options,
    threads: usize,
    // The constraint gate compiled: strip the synthetic TRAJ-END step
    // from the reported plan (0.8 END construction).
    strip_end: bool,
) -> Result<Solution, SolveError> {
    // caller opted out of metric optimization -> satisficing plan (hard goals).
    if !opts.optimize {
        let note = "PDDL3 metric not optimized (optimize = false); satisficing plan".to_string();
        return solve_classic(
            domain,
            problem,
            opts,
            threads,
            Mode::Pddl3,
            vec![note],
            strip_end,
        );
    }

    let mut c = pddl3::compile(domain, problem);
    if strip_end {
        // TRAJ-END is a real action to the P3 machinery (it plans before the
        // freeze) but a synthetic step to every reporting surface.
        c.synthetic
            .insert(crate::constraints::END_ACTION.to_string());
    }

    // metric outside the supported class -> satisficing plan over the hard goals
    if let Some(reason) = c.unsupported.clone() {
        let note = format!(
            "PDDL3 metric not optimized ({}); returning a satisficing plan",
            reason
        );
        return solve_classic(
            domain,
            problem,
            opts,
            threads,
            Mode::Pddl3,
            vec![note],
            strip_end,
        );
    }

    // THE HARD GOALS' PLAN FIRST (0.28 Lane I) -- before the compiled task is
    // even grounded, because that grounding is the expensive step and the
    // one that can fail: storage-qualitative i20 compiles to 142k ops and
    // 30 s of grounding on a quiet box, several times that on a busy one,
    // while the plan for its (empty) hard goal is known in milliseconds. A
    // route that grounds first has nothing to return when the wall arrives
    // mid-grounding.
    let (seed_d, seed_p) = seed_pair.map_or((domain, problem), |(d, p)| (d, p));
    let (seed_plan, seed_task) =
        pddl3::hard_goal_plan_with_task(seed_d, seed_p, threads, opts.search_cfg());
    // THE POLISH FIRST (0.29 Lane 1): on the seed's own task, before the
    // compiled grounding; its plan becomes the optimizer's seed, and the seed
    // task is dropped here so the grounding has the memory to itself.
    let mut polish_note: Option<String> = None;
    let seed_plan = match (&seed_plan, &seed_task) {
        (Some(names), Some(st)) => {
            match pddl3::polish_first(domain, problem, names, st, threads, opts.search_cfg()) {
                Some((polished, metric)) => {
                    polish_note = Some(format!(
                        "preference polish before the optimizer: {} steps, metric {metric}",
                        polished.len()
                    ));
                    Some(polished)
                }
                None => seed_plan,
            }
        }
        _ => seed_plan,
    };
    drop(seed_task);
    let seed_task: Option<pddl3::SeedTask> = None;
    // From here on a plan may be in hand, so everything stops a reserve
    // short of the wall (the Lane S rule): the runner kills AT the wall.
    let _ground_wall = seed_plan
        .is_some()
        .then(|| crate::search::reserve_for_report(0))
        .flatten();
    let task = match do_ground(&c.domain, &c.problem, threads)? {
        Grounded::Task(t) => t,
        Grounded::Trivial => return Ok(trivial(Mode::Pddl3, threads)),
        Grounded::Unsolvable(why) => {
            return Ok(unsolved(
                Mode::Pddl3,
                Statistics {
                    threads,
                    ..Default::default()
                },
                vec![format!("unsolvable at grounding: {why}")],
            ));
        }
        Grounded::Budget(why) => {
            // The preference task did not ground inside the wall. With the
            // hard goals' plan in hand that is a SOLVE the optimizer never
            // got to price: a valid plan without a metric beats a metric
            // without a plan.
            if let Some(names) = &seed_plan {
                let steps = strip_end_steps(
                    names
                        .iter()
                        .enumerate()
                        .map(|(index, name)| {
                            let mut it = name.split_whitespace();
                            Step {
                                index,
                                action: it.next().unwrap_or("").to_string(),
                                args: it.map(str::to_string).collect(),
                                time: None,
                                duration: None,
                            }
                        })
                        .collect(),
                    strip_end,
                );
                return Ok(Solution {
                    solved: true,
                    mode: Mode::Pddl3,
                    plan: Some(Plan {
                        length: steps.len(),
                        steps,
                        metric: None,
                        makespan: None,
                    }),
                    statistics: Statistics {
                        threads,
                        ..Default::default()
                    },
                    notes: vec![format!(
                        "PDDL3 metric NOT priced: the preference task did not ground inside \
                         the wall ({why}); this is the hard-goal plan, valid and unoptimized"
                    )],
                });
            }
            return Ok(unsolved(
                Mode::Pddl3,
                Statistics {
                    threads,
                    ..Default::default()
                },
                vec![format!("grounding stopped at the declared budget: {why}")],
            ));
        }
    };

    let cf = task
        .fluent_id(pddl3::COST_DISP)
        .expect("compile() always injects the total-cost fluent");
    let forgos: Vec<(usize, f64)> = c
        .forgos
        .iter()
        .filter_map(|(name, w)| {
            task.op_display
                .iter()
                .position(|d| d == name)
                .map(|oi| (oi, *w))
        })
        .collect();

    // Mutex groups feed the resource-aware guidance (renewable counter resources).
    let stamp = |what: &str| {
        if std::env::var("FF_RES_DEBUG").is_ok() {
            eprintln!(
                "[p3] {what}: {:?} s of wall left",
                crate::search::wall_remaining_secs()
            );
        }
    };
    stamp("compiled task grounded");
    let groups = crate::invariants::synthesize(&c.domain, &task);
    stamp("invariants synthesized");
    // Incumbent zero (0.28 Lane I): a plan for the HARD goals, found where
    // it is cheap to find and lifted into the compiled task, so the
    // optimizer cannot end a run with nothing to report.
    let seed = seed_plan
        .as_deref()
        .and_then(|names| pddl3::lift_seed(&task, names));
    // The optimizer improves a plan that could already be reported, so it
    // stops a reserve short of the wall (the Lane S rule): the runner kills
    // AT the wall, and a metric polished until 60.4 s is a row lost.
    let _report_wall = crate::search::reserve_for_report(task.n_ops);
    // THE POLISH'S SHARE (0.29 Lane 1): where the polish applies, the
    // optimizer gets the wall minus `FF_PREF_POLISH_FRAC` of it, so the
    // improving step is not left the reserve's crumbs. Scoped to the
    // optimizer call; the polish below runs on what was kept back.
    // What the compiled task cost to ground (parse included) is the proxy
    // for what a polish attempt costs; a share that could not hold one is
    // not taken from the optimizer, and the polish is then not started.
    let ground_secs = crate::search::wall_elapsed_secs().unwrap_or(0.0);
    // The share is taken only when the polish can USE it: a plain seed task
    // to search on and a body its fast path can express (lanes-1004/lane1s:
    // on storage the share bought nothing and cost the optimizer its plans).
    let polish_share = (pddl3::polish_applies(domain, problem)
        && seed_task
            .as_ref()
            .is_some_and(|s| pddl3::seed_is_plain(&s.task))
        && pddl3::polish_fast_expressible(domain, problem))
    .then(crate::search::wall_remaining_secs)
    .flatten()
    .map(|rem| rem * pddl3::polish_frac())
    .filter(|share| *share >= pddl3::polish_min_share(ground_secs, seed_task.as_ref()));
    let optimized = {
        let _opt_wall = polish_share.and_then(crate::search::tighten_deadline);
        pddl3::metric_optimize_seeded(
            &task,
            cf,
            &forgos,
            &groups,
            c.folded_metric,
            threads,
            seed.as_deref(),
        )
    };
    match optimized {
        Some(pddl3::SeededResult {
            result: r,
            from_seed,
        }) => {
            let mut notes = Vec::new();
            if let Some(n) = polish_note.take() {
                notes.push(n);
            }
            if from_seed {
                notes.push(
                    "the optimizer found nothing cheaper inside its budget; this is the \
                     hard-goal plan, and the metric is what it happens to violate"
                        .into(),
                );
            }
            if c.warn_other {
                notes.push(
                    "metric has terms beyond is-violated/total-cost; optimized the supported part"
                        .into(),
                );
            }
            if c.maximized {
                notes.push(
                    "maximize metric normalized to minimize; reported metric is the original \
                     (maximized) value"
                        .into(),
                );
            }
            if !r.proven {
                notes.push("search bound hit; metric is best-found, not proven optimal".into());
            }
            let mut steps = strip_end_steps(steps_of(&task, &r.ops, Some(&c.synthetic)), strip_end);
            let mut metric = c.display_metric(r.cost);
            // THE FIRST IMPROVING STEP (0.29 Lane 1): the optimizer's plan is
            // a floor; the polish plans one more preference at a time on
            // top of it, under the same report reserve, and replaces the
            // plan iff the replay-priced metric fell.
            let incumbent: Vec<(String, Vec<String>)> = steps
                .iter()
                .map(|s| (s.action.clone(), s.args.clone()))
                .collect();
            if let Some(p) = pddl3::polish_if_affordable(
                domain,
                problem,
                &incumbent,
                threads,
                opts.search_cfg(),
                ground_secs,
                seed_task.as_ref(),
            ) {
                notes.push(format!(
                    "preference polish: {} more satisfied ({}), metric {} -> {}",
                    p.gained.len(),
                    p.gained.join(", "),
                    metric,
                    p.metric
                ));
                metric = p.metric;
                steps = p
                    .steps
                    .into_iter()
                    .enumerate()
                    .map(|(index, (action, args))| Step {
                        index,
                        action,
                        args,
                        time: None,
                        duration: None,
                    })
                    .collect();
            }
            Ok(Solution {
                solved: true,
                mode: Mode::Pddl3,
                plan: Some(Plan {
                    length: steps.len(),
                    steps,
                    metric: Some(metric),
                    makespan: None,
                }),
                statistics: stats(&task, 0, threads),
                notes,
            })
        }
        None => Ok(unsolved(Mode::Pddl3, stats(&task, 0, threads), Vec::new())),
    }
}
