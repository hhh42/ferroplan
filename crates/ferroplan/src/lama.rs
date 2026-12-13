//! LAMA-style satisficing rung (0.9 roadmap Phase 3): greedy best-first over
//! TWO signals — the FF relaxed-plan heuristic and a path-dependent
//! **landmark count** ([`crate::landmarks`]) — with **preferred-operator**
//! boosting via a dual open list (successors reached by a parent's helpful
//! action sit in a second, favored heap; LAMA's core recipe).
//!
//! Why a separate rung: EHC + plain weighted best-first (the FF lineage) die
//! exactly where the relaxed plan plateaus — long goal-interaction chains
//! (parking, floortile, barman, tidybot). Landmarks not yet achieved on the
//! path keep a progress gradient across those plateaus, and helpful-action
//! boosting keeps the branching factor near the relaxed plan's. This rung
//! runs BOUNDED, after EHC gives up and before the complete weighted
//! fallback, so it can only add coverage — `FF_NO_LAMA=1` removes it, and
//! explicit `--search bfs` never enters it.
//!
//! Determinism: fixed batch sizes popped from each heap, order-preserving
//! parallel h evaluation, serial insertion — the plan is identical at any
//! thread count (same contract as `search_from`).

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use crate::hash::FxHashMap;
use crate::heuristic::{relaxed_helpful, Scratch};
use crate::packed::{PackedTask, State};
use crate::par;

/// Popped per round from the preferred heap (boosted) and the normal heap.
const PREF_BATCH: usize = 192;
const NORM_BATCH: usize = 64;
/// FF-h weight vs landmark-count weight in the (greedy) priority key.
const W_FF: i64 = 2;
const W_LM: i64 = 4;

/// One expansion candidate: (parent idx, op, successor state, visited key,
/// parent's FF h, reached via a helpful op).
type Cand = (usize, usize, State, u128, i32, bool);

/// A type of the type-based queue: (parent's FF h, landmark count, depth).
type Type = (i64, i64, u32);

/// THE TYPE-BASED QUEUE (0.32 Lane S; Xie, Mueller, Holte & Imai, AAAI
/// 2014 -- the exploration half of Scorpion Maidu's slot that 0.31 Lane B
/// did not build). Open entries are bucketed by TYPE -- here (parent's FF
/// h, landmark count, depth) -- and a pop draws a type uniformly, then an
/// entry of it uniformly: a state of a rare type is as likely to be
/// expanded as one of the type the greedy key has piled ten thousand
/// entries into, which is what walks a search off a plateau the heaps
/// keep digging. The draws come from a fixed-seed generator, so the rung
/// stays deterministic. Opt-in: `FF_LAMA_TYPE=1` (16 a round beside the
/// 192 preferred and 64 normal; 64 was the first look's and paid a fifth
/// more evaluations for the same gains) or `=<n>`.
pub(crate) struct TypeQueue {
    slot: FxHashMap<Type, u32>,
    buckets: Vec<(Type, Vec<(u32, u32)>)>,
    rng: u64,
}

impl TypeQueue {
    pub(crate) fn new() -> TypeQueue {
        TypeQueue {
            slot: FxHashMap::default(),
            buckets: Vec::new(),
            rng: 0x9E37_79B9_7F4A_7C15,
        }
    }

    fn below(&mut self, n: usize) -> usize {
        // xorshift64
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        (self.rng % n as u64) as usize
    }

    pub(crate) fn push(&mut self, ty: Type, entry: (u32, u32)) {
        let i = match self.slot.get(&ty) {
            Some(&i) => i as usize,
            None => {
                self.slot.insert(ty, self.buckets.len() as u32);
                self.buckets.push((ty, Vec::new()));
                self.buckets.len() - 1
            }
        };
        self.buckets[i].1.push(entry);
    }

    /// A type uniformly, an entry of it uniformly. No bucket is empty: one
    /// that empties is removed.
    pub(crate) fn pop(&mut self) -> Option<(u32, u32)> {
        if self.buckets.is_empty() {
            return None;
        }
        let b = self.below(self.buckets.len());
        let e = self.below(self.buckets[b].1.len());
        let entry = self.buckets[b].1.swap_remove(e);
        if self.buckets[b].1.is_empty() {
            let (ty, _) = self.buckets.swap_remove(b);
            self.slot.remove(&ty);
            if b < self.buckets.len() {
                let moved = self.buckets[b].0;
                self.slot.insert(moved, b as u32);
            }
        }
        Some(entry)
    }

    pub(crate) fn types(&self) -> usize {
        self.buckets.len()
    }
}

struct Node {
    state: State,
    father: usize,
    op: usize,
    /// Landmarks accepted on the path to this node (bitset over the
    /// landmark LIST index, not fact ids).
    accepted: Vec<u64>,
}

fn accept_into(accepted: &mut [u64], lms: &[u32], state: &State) {
    for (i, &f) in lms.iter().enumerate() {
        if accepted[i >> 6] & (1 << (i & 63)) == 0 && crate::bitset::test(&state.bits, f as usize) {
            accepted[i >> 6] |= 1 << (i & 63);
        }
    }
}

fn unaccepted(accepted: &[u64], n: usize) -> i64 {
    n as i64 - accepted.iter().map(|w| w.count_ones() as i64).sum::<i64>()
}

/// Bounded landmark/preferred greedy search toward the task goal. Returns the
/// plan ops and states evaluated, or None (dead end, cap, or node cap).
///
/// `slice` (0.22 Phase 5A a1): the rung's armed wall deadline — (start
/// clock, seconds) — checked at the batch boundary, where the wall is
/// actually spent (each batch's h evaluations dominate). The ladder
/// passes `FF_LAMA_WALL_FRAC` (default 0.25) of the REMAINING wall;
/// the portfolio and the partition cascade pass `None` (their budget
/// discipline is their own). `None` ⇒ unchecked ⇒ byte-identical.
pub fn search(
    task: &PackedTask,
    threads: usize,
    max_eval: usize,
    forbidden: &[bool],
    slice: Option<(crate::clock::Clock, f64)>,
) -> Option<(Vec<usize>, usize)> {
    search_cfg(task, threads, max_eval, forbidden, slice, false)
}

/// [`search`] with the NOVELTY-FIRST key (0.31 Lane B) chosen by the
/// caller: `novelty = true` is BFWS(f6)'s shape -- a 3-level novelty
/// measure relative to the ⟨landmark count, parent h⟩ pair leads the key,
/// the ⟨W_FF·h + W_LM·lm⟩ currency breaks ties, the dual heaps and the
/// deferred evaluation stay (Lipovetzky & Geffner 2017: pushing a novelty
/// preference in front of ⟨hL, hff⟩ took 99 → 149 of 280 on IPC-2014;
/// Scorpion Maidu's winning configuration is LAMA's queues plus one such
/// queue, with FORGETTING). `false` is the 0.30 rung, byte-identical.
pub fn search_cfg(
    task: &PackedTask,
    threads: usize,
    max_eval: usize,
    forbidden: &[bool],
    slice: Option<(crate::clock::Clock, f64)>,
    novelty: bool,
) -> Option<(Vec<usize>, usize)> {
    let init = task.initial();
    // Length-anytime on the whole-task rung only (subgoal probes return on
    // first goal — a cascade merge wants speed, not polish). Opt-in; see
    // SearchCfg::len_anytime for the measured default-off verdict.
    let len_anytime = std::env::var("FF_LEN_ANYTIME").is_ok();
    search_subgoal_inner(
        task,
        &init,
        &task.goal_pos,
        &task.goal_num,
        threads,
        max_eval,
        forbidden,
        len_anytime,
        slice,
        novelty,
        type_batch_env(),
    )
}

/// `FF_LAMA_TYPE`: the type-based queue's pops a round (0, off, unless
/// set; `1` is 16).
fn type_batch_env() -> usize {
    std::env::var("FF_LAMA_TYPE")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .map_or(0, |n| if n == 1 { 16 } else { n })
}

/// [`search`] with the TYPE-BASED QUEUE (`TypeQueue`) popping
/// `type_batch` entries a round -- the matrix hatch's `lamatype` rung
/// (0.32 Lane S), whatever `FF_LAMA_TYPE` says.
pub fn search_typed(
    task: &PackedTask,
    threads: usize,
    max_eval: usize,
    forbidden: &[bool],
    slice: Option<(crate::clock::Clock, f64)>,
    type_batch: usize,
) -> Option<(Vec<usize>, usize)> {
    search_typed_cfg(task, threads, max_eval, forbidden, slice, type_batch, false)
}

/// [`search_typed`] with the key chosen: `novelty = true` puts the queue
/// beside the NOVELTY-FIRST key ([`search_cfg`]'s), the form the ladder's
/// LAMA slot runs -- the ladder's own typed rung (0.32 Lane S).
pub fn search_typed_cfg(
    task: &PackedTask,
    threads: usize,
    max_eval: usize,
    forbidden: &[bool],
    slice: Option<(crate::clock::Clock, f64)>,
    type_batch: usize,
    novelty: bool,
) -> Option<(Vec<usize>, usize)> {
    let init = task.initial();
    let len_anytime = std::env::var("FF_LEN_ANYTIME").is_ok();
    search_subgoal_inner(
        task,
        &init,
        &task.goal_pos,
        &task.goal_num,
        threads,
        max_eval,
        forbidden,
        len_anytime,
        slice,
        novelty,
        type_batch,
    )
}

/// [`search`] generalized over a start state and subgoal — the form the
/// partition cascade (`resolve::solve`) needs: landmarks are recomputed for
/// exactly this (start, subgoal) pair, so the count stays a sound
/// remaining-necessary-work signal for the piece being solved.
#[allow(clippy::too_many_arguments)]
pub fn search_subgoal(
    task: &PackedTask,
    start: &State,
    goal_pos: &[u32],
    goal_num: &[crate::types::NumPre],
    threads: usize,
    max_eval: usize,
    forbidden: &[bool],
    len_anytime: bool,
    slice: Option<(crate::clock::Clock, f64)>,
) -> Option<(Vec<usize>, usize)> {
    search_subgoal_inner(
        task,
        start,
        goal_pos,
        goal_num,
        threads,
        max_eval,
        forbidden,
        len_anytime,
        slice,
        false,
        type_batch_env(),
    )
}

#[allow(clippy::too_many_arguments)]
fn search_subgoal_inner(
    task: &PackedTask,
    start: &State,
    goal_pos: &[u32],
    goal_num: &[crate::types::NumPre],
    threads: usize,
    max_eval: usize,
    forbidden: &[bool],
    len_anytime: bool,
    slice: Option<(crate::clock::Clock, f64)>,
    novelty: bool,
    type_batch: usize,
) -> Option<(Vec<usize>, usize)> {
    let lms = crate::landmarks::landmarks_for(task, start, goal_pos);
    // THE RED-BLACK h (0.31 Lane D, `FF_RB=1`, `redblack.rs`): when the
    // solve installed an instance with a non-empty black set, this rung's
    // FF term is the repaired relaxed plan's length instead of h^FF's; the
    // helpful set (the preferred heap) stays h^FF's, as in Mercury. Read
    // here, on the calling thread -- the instance is thread-local and the
    // evaluation below runs on workers. Uninstalled, `None`, and the
    // rung is byte-identical.
    let rb = crate::redblack::current().filter(|r| !r.black.is_empty());
    // NOVELTY FIRST (0.31 Lane B): the atom tables per ⟨lm, parent-h⟩ cell
    // (width 1 over every fact), the pair tables over the driver's R list
    // (width 2, `novelty::PairTables`), and forgetting on progress unless
    // `FF_LAMA_NOV_FORGET=0`. Off, none of this allocates.
    let r_facts: Vec<u32> = if novelty {
        crate::novelty::r_partition_facts(task, start, goal_pos, goal_num, 256)
    } else {
        Vec::new()
    };
    let mut seen = crate::novelty::Seen::new(if novelty { start.bits.len() } else { 0 }, false);
    let mut pairs = crate::novelty::PairTables::new(novelty && r_facts.len() >= 2);
    pairs.add_version(r_facts.len());
    let forget = novelty && std::env::var("FF_LAMA_NOV_FORGET").map_or(true, |v| v.trim() != "0");
    let (mut r_true, mut r_new) = (Vec::<u16>::new(), Vec::<u16>::new());
    let nov_cell = |lm: i64, ph: i32| -> (u16, u16) {
        (
            lm.clamp(0, u16::MAX as i64) as u16,
            (ph.max(0) as i64).min(u16::MAX as i64) as u16,
        )
    };
    let mut forgets = 0usize;
    let lm_words = lms.len().div_ceil(64);
    let node_cap = crate::search::node_cap_for(task);
    // The MEASURED memory wall for a bounded rung (0.30 Lane 5): the
    // modelled cap above under-charges this rung's nodes (`accepted` per
    // generated successor), and city-car i6 reached the runner's 6 GB at
    // 20 s here. One kernel read per batch; a trip hands down like any
    // exhausted budget.
    let mem_wall = crate::mem::MemWall::arm_rung();

    let init = start.clone();
    let mut accepted0 = vec![0u64; lm_words];
    accept_into(&mut accepted0, &lms, &init);
    if novelty {
        let cell = nov_cell(unaccepted(&accepted0, lms.len()), 0);
        seen.novel_and_mark(cell, &init.bits, &[]);
        crate::novelty::r_true_new(&r_facts, &init, None, &mut r_true, &mut r_new);
        pairs.mark(cell, 0, &r_true, &r_new);
    }
    let mut nodes = vec![Node {
        state: init.clone(),
        father: usize::MAX,
        op: usize::MAX,
        accepted: accepted0,
    }];
    if task.goal_met_with(&init, goal_pos, goal_num) {
        return Some((Vec::new(), 0));
    }

    // THE LAZY FRONTIER (0.30 Lane 5, after the novelty driver's): `nodes`
    // holds the POPPED states only. An open entry is (key, father, op) on
    // a heap -- on both heaps when the op was helpful, so the normal
    // queue's completeness is untouched -- and its state is regenerated
    // from the father's when it is popped. `keys` maps a state-key hash to
    // the closed index of that state, or `OPEN` while it is only on a
    // heap: a hash seen at generation is a duplicate (the eager shape
    // compared stored states exactly, 0.20 Phase 4), and a hash already
    // closed at pop time is the other heap's copy of the same entry (the
    // eager `expanded` flag). On city-car i6 this rung held the process's
    // peak -- 3.2 GB at 10 s, 3.4 GB when its slice ended at 13 s -- in
    // generated successors it never evaluated.
    const OPEN: u32 = u32::MAX;
    let mut pref_heap: BinaryHeap<Reverse<(i64, u32, u32)>> = BinaryHeap::new();
    let mut norm_heap: BinaryHeap<Reverse<(i64, u32, u32)>> = BinaryHeap::new();
    // The root is already closed at 0: `op == u32::MAX` marks it.
    norm_heap.push(Reverse((0, 0, u32::MAX)));
    let mut keys: FxHashMap<u128, u32> = FxHashMap::default();
    keys.insert(task.state_key_hash128(&init, None), 0);
    // The type-based queue and the depths its types read (both empty and
    // untouched unless `type_batch` asks).
    let mut types = TypeQueue::new();
    let mut depth: Vec<u32> = if type_batch > 0 { vec![0] } else { Vec::new() };
    let mut type_pops = 0usize;
    let mut evaluated = 0usize;
    // Instrument (0.30 Lane 5): generation-time drops by hash whose CLOSED
    // twin is not the same state -- a false duplicate. The open side has no
    // state to compare; this counts the half that can be checked.
    let mut false_drops = 0usize;

    /// Take up to `n` entries off `heap` into `popped`, regenerating each
    /// open entry's state and closing it; an entry whose state the other
    /// heap already closed is skipped, as the eager `expanded` flag skipped
    /// it. Counts attempts, as the eager loop did.
    #[allow(clippy::too_many_arguments)]
    fn pop_lazy(
        next: &mut dyn FnMut() -> Option<(u32, u32)>,
        n: usize,
        task: &PackedTask,
        lms: &[u32],
        nodes: &mut Vec<Node>,
        depth: &mut Vec<u32>,
        keys: &mut FxHashMap<u128, u32>,
        popped: &mut Vec<usize>,
    ) {
        for _ in 0..n {
            let Some((father, op)) = next() else {
                break;
            };
            if op == u32::MAX {
                popped.push(father as usize);
                continue;
            }
            let f = father as usize;
            let ns = task.apply(op as usize, &nodes[f].state);
            let k = task.state_key_hash128(&ns, None);
            match keys.get_mut(&k) {
                Some(slot) if *slot == OPEN => {
                    let mut accepted = nodes[f].accepted.clone();
                    accept_into(&mut accepted, lms, &ns);
                    *slot = nodes.len() as u32;
                    if !depth.is_empty() {
                        depth.push(depth[f] + 1);
                    }
                    nodes.push(Node {
                        state: ns,
                        father: f,
                        op: op as usize,
                        accepted,
                    });
                    popped.push(nodes.len() - 1);
                }
                _ => continue,
            }
        }
    }
    // Length-anytime incumbent (see search.rs SearchCfg::len_anytime): keep
    // draining the same dual open lists for a strictly shorter plan until the
    // drain ceiling (evals-at-first-incumbent × 2).
    let mut best_plan: Option<Vec<usize>> = None;
    let mut best_len = usize::MAX;
    let mut eval_ceiling = max_eval;
    // The slice is PROGRESS-CONDITIONAL (0.22 Phase 5A a1): the EHC
    // precedent pairs its slice with a progress exit ("no improving
    // state"), and a flat deadline here trades named receipts against
    // each other — hiking-2014 i6's board solve is 43 s of STEADY
    // landmark progress inside LAMA (no fraction of a 60 s wall covers
    // it), while tetris i4's board loss is 400k evals of NO progress
    // eating the clock. The ladder's hard wall checkpoint still
    // backstops the extensions.
    //
    // The ARRIVAL test (0.24 Phase 6, OPT-IN `FF_LAMA_EXT_ARRIVAL=1`;
    // the default stays 0.22's recency rule — the honest negative,
    // receipts below): the 0.22 shape extends whenever SOME improvement
    // landed within the last half-tranche — and a running minimum in a
    // fresh search improves almost every batch, so a descending-but-
    // never-arriving h reads as perpetual progress ("progress 0.00 s
    // ago", nurikabe i12: the slice ate the wall to remaining 0.0 and
    // the novelty slot was SKIPPED). The 0.24 sitting measured both
    // named shapes solo and the whole drop-TREND family died on the
    // receipts: nurikabe drips STEADILY (window key-drops 128 → 34 →
    // 26 → … , six recency extensions to wall zero, never arriving)
    // while spider p01 COLLAPSES (268 → 74 → 58 → 46) and then
    // CONVERTS — any trend rule that keeps the canary keeps the
    // wall-eater more. The one local discriminator is ARRIVAL — extend
    // only while the demonstrated pace can still reach key zero inside
    // the remaining wall (the heap's own W_FF·h + W_LM·lm currency,
    // EXT_OPTIMISM slack) — and under it nurikabe hands down at ~23 s
    // with the ladder's wall intact (the 0.23 casualty class re-opened)
    // and hiking i6 still solves in-slice. But spider p01's conversion
    // NEEDS the wall-eating shape: it arrives on a cliff after ~5
    // windows of drip, demanding optimism ≥ 5.4 at its window four,
    // while nurikabe re-extends at ≥ 5.67 one window earlier — the
    // constants CROSS, no factor separates them to conversion, and the
    // roadmap's canary ("the fix must discriminate, not amputate")
    // outranks the fix. So: DEFAULT recency (byte-identical to 0.22,
    // spider keeps its solve), arrival behind the flag with fixtures
    // on both sides, and the swap's true price (a freed ladder on the
    // nurikabe class vs the spider class's conversions) is a
    // board-scale question only a sweep A/B can answer.
    let mut deadline = slice.map(|(_, s)| s);
    let tranche = slice.map_or(0.0, |(_, s)| s);
    let (mut best_ph, mut best_hlm) = (i64::MAX, i64::MAX);
    let mut last_improve_s = 0.0f64;
    let mut improved = false;
    let arrival = std::env::var("FF_LAMA_EXT_ARRIVAL").is_ok();
    // Window baselines form at each signal's FIRST finite value (not at
    // slice start — i64::MAX is not a drop), then advance per extension.
    let (mut win_ph, mut win_lm) = (i64::MAX, i64::MAX);
    // The key level over whichever signals are finite (the snapshot and
    // the running best share finiteness by construction — the snapshot
    // fills the moment a signal turns finite).
    let key_of = |ph: i64, lm: i64| -> Option<i64> {
        match (ph != i64::MAX, lm != i64::MAX) {
            (true, true) => Some(W_FF * ph + W_LM * lm),
            (true, false) => Some(W_FF * ph),
            (false, true) => Some(W_LM * lm),
            (false, false) => None,
        }
    };

    loop {
        // Deterministic mixed batch: boosted share from the preferred heap,
        // the rest from the normal one.
        let mut popped: Vec<usize> = Vec::with_capacity(PREF_BATCH + NORM_BATCH);
        pop_lazy(
            &mut || pref_heap.pop().map(|Reverse((_, f, o))| (f, o)),
            PREF_BATCH,
            task,
            &lms,
            &mut nodes,
            &mut depth,
            &mut keys,
            &mut popped,
        );
        pop_lazy(
            &mut || norm_heap.pop().map(|Reverse((_, f, o))| (f, o)),
            NORM_BATCH,
            task,
            &lms,
            &mut nodes,
            &mut depth,
            &mut keys,
            &mut popped,
        );
        if type_batch > 0 {
            let before = popped.len();
            pop_lazy(
                &mut || types.pop(),
                type_batch,
                task,
                &lms,
                &mut nodes,
                &mut depth,
                &mut keys,
                &mut popped,
            );
            type_pops += popped.len() - before;
        }
        if popped.is_empty() {
            // both open lists exhausted (with an incumbent: it is final)
            return best_plan.map(|p| (p, evaluated));
        }

        for &ni in &popped {
            if task.goal_met_with(&nodes[ni].state, goal_pos, goal_num) {
                if !len_anytime {
                    return Some((reconstruct(&nodes, ni), evaluated));
                }
                let plan = reconstruct(&nodes, ni);
                if plan.len() < best_len {
                    best_len = plan.len();
                    best_plan = Some(plan);
                    if eval_ceiling == max_eval {
                        eval_ceiling = evaluated
                            .saturating_mul(2)
                            .max(evaluated + 10_000)
                            .min(max_eval);
                    }
                }
            }
        }

        // PARALLEL: FF h + helpful set per popped node (the only evaluations).
        let hs: Vec<Option<(i32, Vec<u32>)>> = par::par_map_with(
            &popped,
            threads,
            || Scratch::new(task),
            |sc, &ni| {
                let s = &nodes[ni].state;
                match rb.as_deref() {
                    Some(rb) => rb.h(task, sc, s, goal_pos, goal_num),
                    None => relaxed_helpful(task, sc, &s.bits, &s.fv, &s.fdef, goal_pos, goal_num),
                }
            },
        );
        evaluated += popped.len();
        // The node cap counts what is HELD: the closed states and the open
        // entries on the normal heap (every open entry is there), as the
        // eager shape's `nodes.len()` did.
        if evaluated > max_eval
            || evaluated > eval_ceiling
            || nodes.len() + norm_heap.len() > node_cap
        {
            // budget spent: the incumbent (if any), else hand off to the fallback
            if std::env::var("FF_RES_DEBUG").is_ok() {
                eprintln!(
                    "[lama] capped: {evaluated} evals (max {max_eval}), {} nodes ({} closed, cap {node_cap}; {false_drops} hash-only drops against a different closed state; novelty {novelty}, {forgets} forgets, {type_pops} of {} type(s) drawn)",
                    nodes.len() + norm_heap.len(),
                    nodes.len(),
                    types.types()
                );
            }
            return best_plan.map(|p| (p, evaluated));
        }
        if mem_wall.hit() {
            if std::env::var("FF_WALL_DEBUG").is_ok() {
                eprintln!(
                    "wall: LAMA MEMORY checkpoint at {evaluated} evals, {} nodes ({} closed), handing down the ladder",
                    nodes.len() + norm_heap.len(),
                    nodes.len()
                );
            }
            return best_plan.map(|p| (p, evaluated));
        }
        // The wall slice (0.22 Phase 5A a1) + the hard checkpoint (Phase 2
        // lever 1), both at the batch boundary where the h evaluations
        // spend the wall. A trip hands down like any exhausted budget —
        // the incumbent (if any) is still a plan, never discarded.
        if let Some((t0, _)) = &slice {
            let now = t0.elapsed_secs();
            if improved {
                last_improve_s = now;
                improved = false;
            }
            // Baselines form at the first finite reading of each signal
            // (see the tracker docs above) so window one measures a real
            // drop, not a descent from i64::MAX.
            if win_ph == i64::MAX {
                win_ph = best_ph;
            }
            if win_lm == i64::MAX {
                win_lm = best_hlm;
            }
            if let Some(d) = deadline.as_mut() {
                if now > *d {
                    let key_now = key_of(best_ph, best_hlm);
                    let key_drop = match (key_of(win_ph, win_lm), key_now) {
                        (Some(prev), Some(cur)) => Some(prev - cur),
                        _ => None,
                    };
                    // Half-tranches the process wall can still afford —
                    // the arrival horizon the demonstrated pace must fit.
                    let affordable = (crate::search::wall_remaining_secs().unwrap_or(f64::INFINITY)
                        / (0.5 * tranche).max(1e-9))
                    .min(1e6) as i64;
                    let extend = if arrival {
                        extend_window(key_now, key_drop, affordable)
                    } else {
                        // The 0.22 recency rule — the standing default.
                        now - last_improve_s < 0.5 * tranche
                    };
                    let rule = if arrival { "arrival" } else { "recency" };
                    if extend {
                        // Still earning: another half-tranche instead of
                        // handing down, and the window advances.
                        *d = now + 0.5 * tranche;
                        (win_ph, win_lm) = (best_ph, best_hlm);
                        if std::env::var("FF_WALL_DEBUG").is_ok() {
                            eprintln!(
                                "wall: LAMA slice extended to {:.2}s ({rule}; key {key_now:?} drop {key_drop:?} affordable {affordable})",
                                *d
                            );
                        }
                    } else {
                        if std::env::var("FF_WALL_DEBUG").is_ok() {
                            eprintln!(
                                "wall: LAMA slice exhausted ({rule} refused: key {key_now:?} \
                                 drop {key_drop:?} affordable {affordable}; {evaluated} evals in \
                                 {now:.2}s; {false_drops} hash-only drops against a different \
                                 closed state), handing down the ladder"
                            );
                        }
                        return best_plan.map(|p| (p, evaluated));
                    }
                }
            }
        }
        if crate::search::wall_hard_expired() {
            if std::env::var("FF_RES_DEBUG").is_ok() {
                eprintln!(
                    "[lama] wall: {evaluated} evals, {} nodes ({} closed); {false_drops} hash-only drops against a different closed state",
                    nodes.len() + norm_heap.len(),
                    nodes.len()
                );
            }
            return best_plan.map(|p| (p, evaluated));
        }

        // PARALLEL: expand live nodes; preferred = successor via a helpful op.
        let chunks: Vec<Vec<Cand>> = {
            let live: Vec<(usize, i32, &Vec<u32>)> = popped
                .iter()
                .zip(hs.iter())
                .filter_map(|(&ni, h)| h.as_ref().map(|(h, help)| (ni, *h, help)))
                .collect();
            par::par_map(&live, threads, |&(ni, ph, helpful)| {
                let st = &nodes[ni].state;
                let mut v = Vec::new();
                let mut cands = Vec::new();
                task.applicable_ops(st, &mut cands);
                for &oi in &cands {
                    let oi = oi as usize;
                    if forbidden.get(oi).copied().unwrap_or(false) {
                        continue;
                    }
                    {
                        let ns = task.apply(oi, st);
                        let k = task.state_key_hash128(&ns, None);
                        let pref = helpful.contains(&(oi as u32));
                        v.push((ni, oi, ns, k, ph, pref));
                    }
                }
                v
            })
        };

        // SERIAL: dedup + insert (deterministic).
        for chunk in chunks {
            for (pi, oi, s, k, ph, pref) in chunk {
                if let Some(&slot) = keys.get(&k) {
                    if slot != OPEN && !task.state_key_eq(&nodes[slot as usize].state, &s, None) {
                        false_drops += 1;
                    }
                    continue;
                }
                keys.insert(k, OPEN);
                {
                    // Transient: the successor's accepted set prices its
                    // key; the vector is rebuilt from the father's if the
                    // entry is popped.
                    let mut accepted = nodes[pi].accepted.clone();
                    accept_into(&mut accepted, &lms, &s);
                    // Landmark count is EXACT for the successor (cheap bit
                    // math); the FF term is deferred from the parent.
                    let h_lm = unaccepted(&accepted, lms.len());
                    // The slice's convergence signal (see the tracker
                    // docs at the loop head).
                    let mut progress = false;
                    if h_lm < best_hlm {
                        best_hlm = h_lm;
                        improved = true;
                        progress = true;
                    }
                    if (ph as i64) < best_ph {
                        best_ph = ph as i64;
                        improved = true;
                        progress = true;
                    }
                    let mut key = W_FF * ph as i64 + W_LM * h_lm;
                    if novelty {
                        // Progress by a signal orthogonal to novelty: under
                        // forgetting every table is cleared first, so the
                        // state that made it is novel against what follows.
                        if forget && progress {
                            seen.forget();
                            pairs.forget();
                            forgets += 1;
                        }
                        let cell = nov_cell(h_lm, ph);
                        let novel1 = seen.novel_and_mark(cell, &s.bits, &[]);
                        if pairs.on() {
                            crate::novelty::r_true_new(
                                &r_facts,
                                &s,
                                Some(&nodes[pi].state.bits),
                                &mut r_true,
                                &mut r_new,
                            );
                        }
                        let novel2 = pairs.mark(cell, 0, &r_true, &r_new);
                        let rank: i64 = if novel1 {
                            0
                        } else if novel2 {
                            1
                        } else {
                            2
                        };
                        key += rank * crate::novelty::W_NOVEL;
                    }
                    norm_heap.push(Reverse((key, pi as u32, oi as u32)));
                    if type_batch > 0 {
                        types.push((ph as i64, h_lm, depth[pi] + 1), (pi as u32, oi as u32));
                    }
                    if pref {
                        pref_heap.push(Reverse((key, pi as u32, oi as u32)));
                    }
                }
            }
        }
    }
}

fn reconstruct(nodes: &[Node], mut ni: usize) -> Vec<usize> {
    let mut ops = Vec::new();
    while nodes[ni].father != usize::MAX {
        ops.push(nodes[ni].op);
        ni = nodes[ni].father;
    }
    ops.reverse();
    ops
}

/// The arrival test's optimism factor: descent accelerates near the
/// goal, so the demonstrated pace under-forecasts. Priced on the two
/// measured window-two shapes — spider p01 (key 584, drop 58,
/// affordable 4) demands ≥ 2.52 to keep that extension; nurikabe i12
/// (key 496, drop 20, affordable 4) tolerates anything < 6.2 before
/// the wall-eater extends again. 4 separates the early windows with
/// margin both ways — but the LATER windows cross (spider's fourth
/// needs ≥ 5.4 while nurikabe's third re-extends at ≥ 5.67), which is
/// exactly why the arrival rule is opt-in rather than the default:
/// no constant carries spider all the way to its conversion without
/// re-feeding the wall-eater.
const EXT_OPTIMISM: i64 = 4;

/// The 5A extension verdict (0.24 Phase 6, the ARRIVAL test): extend
/// only while the pace this window demonstrated can still reach key
/// zero inside the wall that remains — `key_now ≤ EXT_OPTIMISM ·
/// key_drop · affordable_windows`. A stalled or regressing window
/// (`key_drop ≤ 0`) never extends, whatever the wall; a drip against a
/// key an order of magnitude above its pace hands down with the wall
/// still worth spending (nurikabe i12's measured shape); a collapsing
/// drop over a commensurate key keeps earning (spider p01's measured
/// shape — the do-not-give-back canary). `key_now = None` (no finite
/// signal after a full window) refuses.
fn extend_window(key_now: Option<i64>, key_drop: Option<i64>, affordable_windows: i64) -> bool {
    match (key_now, key_drop) {
        (Some(k), Some(d)) if d > 0 => {
            k <= d
                .saturating_mul(affordable_windows.max(0))
                .saturating_mul(EXT_OPTIMISM)
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::{extend_window, TypeQueue};

    /// The RED shape, pinned at the MEASURED numbers (nurikabe i12's
    /// window two: key 496, drop 20, affordable 4): the drip cannot
    /// arrive and hands down with the wall still worth spending; the
    /// recency rule extended it six times to remaining 0.0 and the
    /// novelty slot was SKIPPED (the 0.23 docket receipt, reproduced
    /// solo during this build).
    #[test]
    fn drip_that_cannot_arrive_hands_down() {
        assert!(
            !extend_window(Some(496), Some(20), 4),
            "nurikabe's window-two shape is a wall-eater and must refuse"
        );
        assert!(
            !extend_window(Some(100), Some(0), 50),
            "stall never extends"
        );
        assert!(
            !extend_window(Some(100), Some(-8), 50),
            "regression never extends"
        );
        assert!(
            !extend_window(None, None, 50),
            "no finite signal, no verdict"
        );
        assert!(
            !extend_window(Some(100), Some(30), 0),
            "no affordable window left: the extension would not even fit"
        );
    }

    /// The GREEN side, pinned at the MEASURED numbers (spider p01's
    /// window two: key 584, drop 58, affordable 4): a collapsing drop
    /// over a commensurate key still fits its arrival and keeps the
    /// extension the conversion rides on.
    #[test]
    fn pace_that_fits_keeps_extending() {
        assert!(
            extend_window(Some(584), Some(58), 4),
            "spider's window-two shape must keep its extension"
        );
        assert!(
            extend_window(Some(100), Some(20), 3),
            "a drip that fits the horizon is convergence, not churn"
        );
        assert!(
            extend_window(Some(0), Some(1), 1),
            "key zero is arrival by definition"
        );
    }

    /// THE TYPE QUEUE'S FIXTURE (0.32 Lane S): a type holding one entry
    /// beside a type holding ten thousand is drawn as often as the other,
    /// so the lone entry is out within a handful of pops, not after ten
    /// thousand -- the property the queue exists for.
    #[test]
    fn a_rare_type_is_drawn_as_often_as_a_crowded_one() {
        let mut q = TypeQueue::new();
        for i in 0..10_000u32 {
            q.push((5, 5, 1), (0, i));
        }
        q.push((9, 9, 9), (1, 0));
        assert_eq!(q.types(), 2);
        let at = (1..=64)
            .find(|_| q.pop() == Some((1, 0)))
            .expect("the lone entry of its type within 64 pops");
        assert!(at <= 64);
        assert_eq!(q.types(), 1, "an emptied type is gone");
    }

    /// Every entry comes out exactly once, whatever the order, and the
    /// same order twice (the generator is seeded, not timed).
    #[test]
    fn the_type_queue_loses_nothing_and_repeats_itself() {
        let run = || {
            let mut q = TypeQueue::new();
            for i in 0..500u32 {
                q.push(((i % 7) as i64, (i % 3) as i64, i % 5), (i, i));
            }
            let mut out = Vec::new();
            while let Some(e) = q.pop() {
                out.push(e);
            }
            assert_eq!(q.types(), 0);
            out
        };
        let (a, b) = (run(), run());
        assert_eq!(a, b);
        let mut sorted = a.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), 500);
    }
}
