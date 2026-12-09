//! Symbolic bidirectional uniform-cost search (0.32 Lane V.2).
//!
//! Blind search over SETS of states held as BDDs ([`crate::bdd`]), from
//! the initial state forward and from the goal backward, meeting in the
//! middle (Torralba et al., AIJ 2017). No heuristic: what it has instead
//! is that a set of 10^9 states is sometimes a BDD of 10^4 nodes -- which
//! is the openstacks finding of V.1 turned over (any useful pattern there
//! is the whole problem; a symbolic search holds the whole problem).
//!
//! The encoding is the variable layer's (Lane V.0): a variable of `n`
//! values takes `ceil(log2 n)` bits, each bit a current level and a
//! primed level beside it. An operator's transition relation mentions
//! only the variables it reads or writes, so an image is one relational
//! product and one renaming; relations over the same written variables
//! and of the same cost are merged by disjunction.
//!
//! SOUNDNESS. A variable is a mutex group, and the encoding says "adding
//! one value replaces the other" where STRIPS says nothing: the two agree
//! on every reachable state, and the forward sets hold only reachable
//! states. A backward set may hold states no plan visits; a plan is read
//! only through a state of a forward set, from which every encoded step
//! is a real one. And the plan found is REPLAYED on the task itself
//! before it is returned -- a failed replay is a refusal, never a plan.
//!
//! SCOPE (this build): STRIPS with action costs. Conditional effects,
//! numeric conditions and non-integer costs are refused with the reason,
//! and the caller's A* runs as before.
//!
//! DETERMINISM. The direction is the one whose last step made fewer BDD
//! nodes -- the published rule is the last step's seconds, and nodes
//! made is that without a clock: the same task gives the same plan. A
//! step is allowed the nodes the other direction's last step
//! made (never under 2^18); past that it is UNDONE and counted at its
//! allowance, so one side that blows up (the backward side of openstacks,
//! with no mutex to hold it) cannot spend the search.

use crate::bdd::{Bdd, Renaming, VarSet, FALSE};
use crate::packed::PackedTask;
use crate::vars::Variables;
use std::collections::BTreeMap;

/// What a run returns.
#[derive(Debug, Default)]
pub struct Outcome {
    /// The plan, when one was found and replayed.
    pub ops: Option<Vec<u32>>,
    pub cost: f64,
    /// The search ended: `ops` is optimal, or (with no `ops`) there is no plan.
    pub proven: bool,
    /// Out of scope, or stopped by a budget: the reason.
    pub stopped: Option<String>,
    pub images: usize,
    pub peak_nodes: usize,
    pub layers: (usize, usize),
    pub bits: usize,
    pub relations: usize,
    /// Steps undone for passing their allowance.
    pub undone: usize,
    /// Seconds the ordering pass took.
    pub order_secs: f64,
}

/// Which directions search.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Direction {
    Forward,
    Backward,
    Both,
}

/// Budgets and switches.
pub struct Config {
    pub max_nodes: usize,
    pub direction: Direction,
    /// A merged relation stops growing past this many nodes.
    pub relation_cap: usize,
    /// Place the variables by [`order_of`] (false: as the variable layer
    /// lists them).
    pub reorder: bool,
    /// Join relations across written-variable sets, under `relation_cap`.
    pub merge: bool,
    /// Sound mutex groups of facts beyond the variables' own (the
    /// invariant synthesis's, whole): the backward side keeps no state
    /// that holds two facts of one. Empty: none conjoined.
    pub mutex_groups: Vec<Vec<u32>>,
    /// Asked between images and every 2^16 nodes made; true ends the search.
    pub out_of_time: std::rc::Rc<dyn Fn() -> bool>,
}

#[derive(Clone, Debug)]
enum Eff {
    Set(u32),
    /// The variable falls to `none` if it holds one of these values.
    ClearIf(Vec<u32>),
}

/// An operator on the variables.
#[derive(Clone, Debug)]
struct XOp {
    pre: Vec<(u32, u32)>,
    eff: Vec<(u32, Eff)>,
}

struct Enc {
    base: Vec<u32>,
    nbits: Vec<u32>,
    nvals: Vec<u32>,
    bits: u32,
}

impl Enc {
    /// `order`: the variables from the top of the diagram down.
    fn new(vars: &Variables, order: &[u32]) -> Enc {
        let mut e = Enc {
            base: vec![0; vars.len()],
            nbits: Vec::new(),
            nvals: Vec::new(),
            bits: 0,
        };
        for v in 0..vars.len() {
            let n = vars.states(v).max(2);
            e.nbits.push(32 - (n - 1).leading_zeros());
            e.nvals.push(n);
        }
        for &v in order {
            e.base[v as usize] = e.bits;
            e.bits += e.nbits[v as usize];
        }
        e
    }

    fn lits(&self, v: u32, w: u32, primed: bool, out: &mut Vec<(u32, bool)>) {
        let v = v as usize;
        for j in 0..self.nbits[v] {
            out.push((2 * (self.base[v] + j) + primed as u32, w >> j & 1 == 1));
        }
    }

    fn state_lits(&self, s: &[u32]) -> Vec<(u32, bool)> {
        let mut out = Vec::with_capacity(self.bits as usize);
        for (v, &w) in s.iter().enumerate() {
            self.lits(v as u32, w, false, &mut out);
        }
        out
    }

    /// A state from one satisfying path: a level the path leaves free is 0.
    fn decode(&self, path: &[(u32, bool)]) -> Vec<u32> {
        let mut bit = vec![false; self.bits as usize];
        for &(l, val) in path {
            if l % 2 == 0 {
                bit[(l / 2) as usize] = val;
            }
        }
        (0..self.base.len())
            .map(|v| {
                (0..self.nbits[v]).fold(0u32, |w, j| {
                    w | (bit[(self.base[v] + j) as usize] as u32) << j
                })
            })
            .collect()
    }
}

/// THE VARIABLE ORDER (Kissmann and Edelkamp's, as Gamer and the symbolic
/// Fast Downward planners use it): two variables an operator reads and
/// writes together want to sit close, so the order minimises the sum,
/// over every such pair, of the squared distance between their places.
/// Swaps of two places that lower the sum are kept, from the order as
/// given. `FF_OPT_SYM_ORDER_RUNS=<n>` adds n-1 runs from shuffles of it
/// and returns the best sum: by hand the shuffles lower the sum and lose
/// the structure the variable layer's own order has (snake 5 in 35 s for
/// 5.8 from the given order alone, and 1.1 with no pass), so one run is
/// the pass. The swaps come from a fixed seed: the same task gives the
/// same order.
fn order_of(n: usize, xops: &[Option<XOp>]) -> Vec<u32> {
    let mut adj: Vec<Vec<u32>> = vec![Vec::new(); n];
    for x in xops.iter().flatten() {
        let w: Vec<u32> = x.eff.iter().map(|e| e.0).collect();
        for (i, &a) in w.iter().enumerate() {
            for &b in x.pre.iter().map(|p| &p.0).chain(&w[i + 1..]) {
                if a != b {
                    adj[a as usize].push(b);
                    adj[b as usize].push(a);
                }
            }
        }
    }
    for a in &mut adj {
        a.sort_unstable();
        a.dedup();
    }
    let ident: Vec<u32> = (0..n as u32).collect();
    if n < 3 {
        return ident;
    }
    let sq = |a: u32, b: u32| {
        let d = a as i64 - b as i64;
        d * d
    };
    // What the pairs of `v` cost with `v` at place `p`, `skip` left out.
    let at = |pos: &[u32], v: usize, p: u32, skip: usize| -> i64 {
        adj[v]
            .iter()
            .filter(|&&m| m as usize != skip)
            .map(|&m| sq(p, pos[m as usize]))
            .sum()
    };
    let total =
        |pos: &[u32]| -> i64 { (0..n).map(|v| at(pos, v, pos[v], usize::MAX)).sum::<i64>() / 2 };
    let mut seed: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut rnd = move |m: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % m as u64) as usize
    };
    let mut best = ident.clone(); // place -> variable
    let mut best_cost = i64::MAX;
    let mut work: u64 = 0;
    let runs = std::env::var("FF_OPT_SYM_ORDER_RUNS")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(1);
    for run in 0..runs {
        let mut ord = ident.clone();
        if run > 0 {
            for i in (1..n).rev() {
                ord.swap(i, rnd(i + 1));
            }
        }
        let mut pos = vec![0u32; n]; // variable -> place
        for (p, &v) in ord.iter().enumerate() {
            pos[v as usize] = p as u32;
        }
        let mut cost = total(&pos);
        for _ in 0..50_000 {
            let (a, b) = (rnd(n), rnd(n));
            if a == b {
                continue;
            }
            let (pa, pb) = (pos[a], pos[b]);
            work += (adj[a].len() + adj[b].len()) as u64;
            let d =
                at(&pos, a, pb, b) - at(&pos, a, pa, b) + at(&pos, b, pa, a) - at(&pos, b, pb, a);
            if d < 0 {
                pos[a] = pb;
                pos[b] = pa;
                cost += d;
            }
        }
        if cost < best_cost {
            best_cost = cost;
            for (v, &p) in pos.iter().enumerate() {
                best[p as usize] = v as u32;
            }
        }
        if work > 200_000_000 {
            break;
        }
    }
    best
}

fn applicable(x: &XOp, s: &[u32]) -> bool {
    x.pre.iter().all(|&(v, w)| s[v as usize] == w)
}

fn apply(x: &XOp, s: &[u32], enc: &Enc) -> Vec<u32> {
    let mut t = s.to_vec();
    for (v, e) in &x.eff {
        let v = *v as usize;
        match e {
            Eff::Set(w) => t[v] = *w,
            Eff::ClearIf(ds) => {
                if ds.contains(&s[v]) {
                    t[v] = enc.nvals[v] - 1;
                }
            }
        }
    }
    t
}

/// The operator on the variables: `Ok(None)` when it can never apply or
/// changes nothing.
fn xop(task: &PackedTask, vars: &Variables, oi: usize) -> Result<Option<XOp>, String> {
    let at = |f: u32| (vars.fact_var[f as usize], vars.fact_val[f as usize]);
    let mut pre: Vec<(u32, u32)> = Vec::new();
    for &f in task.pre_pos.slice(oi) {
        let (v, w) = at(f);
        match pre.iter().find(|p| p.0 == v) {
            Some(p) if p.1 != w => return Ok(None),
            Some(_) => {}
            None => pre.push((v, w)),
        }
    }
    let mut set: Vec<(u32, u32)> = Vec::new();
    for &f in task.add.slice(oi) {
        let (v, w) = at(f);
        match set.iter().find(|p| p.0 == v) {
            Some(p) if p.1 != w => {
                return Err(format!(
                    "op `{}` adds two values of one variable",
                    task.op_display[oi]
                ))
            }
            Some(_) => {}
            None => set.push((v, w)),
        }
    }
    let mut clear: Vec<(u32, Vec<u32>)> = Vec::new();
    for &f in task.del.slice(oi) {
        let (v, w) = at(f);
        if set.iter().any(|p| p.0 == v) {
            continue; // the add writes the variable whatever it held
        }
        match clear.iter_mut().find(|c| c.0 == v) {
            Some(c) => c.1.push(w),
            None => clear.push((v, vec![w])),
        }
    }
    let mut eff: Vec<(u32, Eff)> = Vec::new();
    for (v, w) in set {
        if !pre.contains(&(v, w)) {
            eff.push((v, Eff::Set(w)));
        }
    }
    for (v, ds) in clear {
        let none = vars.vars[v as usize].len() as u32;
        let held = pre.iter().find(|p| p.0 == v).map(|p| p.1);
        if vars.exact[v as usize] && held.map_or(true, |h| ds.contains(&h)) {
            return Err(format!(
                "op `{}` empties a variable marked exactly-one",
                task.op_display[oi]
            ));
        }
        match held {
            Some(h) if ds.contains(&h) => eff.push((v, Eff::Set(none))),
            Some(_) => {}
            None => eff.push((v, Eff::ClearIf(ds))),
        }
    }
    if eff.is_empty() {
        return Ok(None);
    }
    eff.sort_by_key(|e| e.0);
    Ok(Some(XOp { pre, eff }))
}

/// One merged transition relation: operators of one cost writing one set
/// of variables.
struct Tr {
    cost: u64,
    bdd: u32,
    ops: Vec<u32>,
    /// The variables it writes, ascending.
    written: Vec<u32>,
    q_cur: VarSet,
    q_primed: VarSet,
    to_cur: Renaming,
    to_primed: Renaming,
}

#[derive(Default, Clone)]
struct Dir {
    open: BTreeMap<u64, u32>,
    closed: u32,
    layers: Vec<(u64, u32)>,
}

struct Sym<'a> {
    b: Bdd,
    enc: Enc,
    xops: Vec<Option<XOp>>,
    trs: Vec<Tr>,
    f: Dir,
    r: Dir,
    best: u64,
    meet: Option<(Vec<u32>, u64, u64)>,
    images: usize,
    peak: usize,
    /// Nodes the last step of each direction made (forward, backward).
    effort: (u64, u64),
    undone: usize,
    /// Steps undone, by side (backward, forward).
    strikes: [u32; 2],
    /// At-most-one, a diagram a mutex group that spans variables.
    mx: Vec<u32>,
    cfg: &'a Config,
}

impl Sym<'_> {
    fn tr_bdd(&mut self, x: &XOp) -> Option<u32> {
        let mut lits = Vec::new();
        for &(v, w) in &x.pre {
            self.enc.lits(v, w, false, &mut lits);
        }
        for (v, e) in &x.eff {
            if let Eff::Set(w) = e {
                self.enc.lits(*v, *w, true, &mut lits);
            }
        }
        let mut t = self.b.cube(&lits)?;
        for (v, e) in &x.eff {
            if let Eff::ClearIf(ds) = e {
                let n = self.enc.nvals[*v as usize];
                let mut u = FALSE;
                for w in 0..n {
                    let to = if ds.contains(&w) { n - 1 } else { w };
                    let mut l = Vec::new();
                    self.enc.lits(*v, w, false, &mut l);
                    self.enc.lits(*v, to, true, &mut l);
                    let c = self.b.cube(&l)?;
                    u = self.b.or(u, c)?;
                }
                t = self.b.and(t, u)?;
            }
        }
        Some(t)
    }

    fn image(&mut self, s: u32, ti: usize) -> Option<u32> {
        self.images += 1;
        let tr = &self.trs[ti];
        let x = self.b.and_exists(s, tr.bdd, &tr.q_cur)?;
        self.b.rename(x, &tr.to_cur)
    }

    fn preimage(&mut self, s: u32, ti: usize) -> Option<u32> {
        self.images += 1;
        let tr = &self.trs[ti];
        let p = self.b.rename(s, &tr.to_primed)?;
        self.b.and_exists(p, tr.bdd, &tr.q_primed)
    }

    /// A backward set is cut to the states no mutex group forbids: a
    /// state holding two facts of one is reached from no initial state,
    /// so no plan passes through it.
    fn step_set(&mut self, s: u32, ti: usize, forward: bool) -> Option<u32> {
        if forward {
            return self.image(s, ti);
        }
        let mut p = self.preimage(s, ti)?;
        for k in 0..self.mx.len() {
            if p == FALSE {
                break;
            }
            p = self.b.and(p, self.mx[k])?;
        }
        Some(p)
    }

    /// A relation over `written`, with what its images quantify and
    /// rename.
    fn tr_of(&mut self, cost: u64, written: Vec<u32>, bdd: u32, ops: Vec<u32>) -> Tr {
        let mut cur_levels = Vec::new();
        let mut pairs_home = Vec::new();
        let mut pairs_away = Vec::new();
        for &v in &written {
            for j in 0..self.enc.nbits[v as usize] {
                let l = 2 * (self.enc.base[v as usize] + j);
                cur_levels.push(l);
                pairs_home.push((l + 1, l));
                pairs_away.push((l, l + 1));
            }
        }
        let primed_levels: Vec<u32> = cur_levels.iter().map(|l| l + 1).collect();
        Tr {
            cost,
            bdd,
            ops,
            written,
            q_cur: self.b.varset(&cur_levels),
            q_primed: self.b.varset(&primed_levels),
            to_cur: self.b.renaming(&pairs_home),
            to_primed: self.b.renaming(&pairs_away),
        }
    }

    /// `bdd` over `from`, as a relation over the wider `to`: the
    /// variables it does not write keep their value.
    fn widen(&mut self, mut bdd: u32, from: &[u32], to: &[u32]) -> Option<u32> {
        for &v in to {
            if from.contains(&v) {
                continue;
            }
            for j in 0..self.enc.nbits[v as usize] {
                let l = 2 * (self.enc.base[v as usize] + j);
                let both = self.b.cube(&[(l, true), (l + 1, true)])?;
                let neither = self.b.cube(&[(l, false), (l + 1, false)])?;
                let same = self.b.or(both, neither)?;
                bdd = self.b.and(bdd, same)?;
            }
        }
        Some(bdd)
    }

    /// MERGING ACROSS WRITTEN VARIABLES (the published disjunctive
    /// partitioning: fewer, larger relations, each under the cap).
    /// Neighbours of one cost are joined pairwise, the narrower widened
    /// with frame conditions, round after round until no pair fits: an
    /// image is then one product where it was many. A pair that does not
    /// fit is refused at a few times the cap and not tried again. `None`
    /// is a real stop (the wall or the node budget), never a pair that
    /// did not fit.
    fn merge_relations(&mut self) -> Option<()> {
        let cap = self.cfg.relation_cap;
        let mut refused: std::collections::BTreeSet<(u32, u32)> = Default::default();
        loop {
            let old = std::mem::take(&mut self.trs);
            let mut merged_any = false;
            let mut it = old.into_iter().peekable();
            while let Some(a) = it.next() {
                let fits = it.peek().is_some_and(|b| {
                    b.cost == a.cost
                        && !refused.contains(&(a.bdd, b.bdd))
                        && self.b.size(a.bdd) + self.b.size(b.bdd) <= cap
                });
                if !fits {
                    self.trs.push(a);
                    continue;
                }
                let b = it.next().expect("peeked");
                let mut written = a.written.clone();
                written.extend(&b.written);
                written.sort_unstable();
                written.dedup();
                self.b.allow(Some(8 * cap as u64 + (1 << 16)));
                let joined = (|| {
                    let x = self.widen(a.bdd, &a.written, &written)?;
                    let y = self.widen(b.bdd, &b.written, &written)?;
                    self.b.or(x, y)
                })();
                let over = self.b.over_allowance();
                self.b.allow(None);
                match joined {
                    Some(j) if self.b.size(j) <= cap => {
                        let mut ops = a.ops;
                        ops.extend(b.ops);
                        let tr = self.tr_of(a.cost, written, j, ops);
                        self.trs.push(tr);
                        merged_any = true;
                    }
                    None if !over => {
                        self.trs.push(a);
                        self.trs.push(b);
                        self.trs.extend(it);
                        return None;
                    }
                    _ => {
                        refused.insert((a.bdd, b.bdd));
                        self.trs.push(a);
                        self.trs.push(b);
                    }
                }
            }
            if !merged_any {
                return Some(());
            }
            if self.b.live() * 2 > self.b.max_nodes() {
                let roots = self.roots();
                self.b.gc(roots);
                refused.clear(); // node ids move
            }
        }
    }

    /// At most one fact of `group` holds, as a diagram; `None` in the
    /// outer option when the group lies inside one variable (the
    /// encoding says it already).
    fn at_most_one(&mut self, vars: &Variables, group: &[u32]) -> Option<Option<u32>> {
        let mut by_var: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
        for &f in group {
            let v = vars.fact_var[f as usize];
            by_var.entry(v).or_default().push(vars.fact_val[f as usize]);
        }
        if by_var.len() < 2 {
            return Some(None);
        }
        let mut parts: Vec<(u32, Vec<u32>)> = by_var.into_iter().collect();
        parts.sort_by_key(|p| std::cmp::Reverse(self.enc.base[p.0 as usize]));
        let (mut none, mut amo) = (crate::bdd::TRUE, crate::bdd::TRUE);
        for (v, mut vals) in parts {
            vals.sort_unstable();
            vals.dedup();
            let mut holds = FALSE;
            for w in vals {
                let mut l = Vec::new();
                self.enc.lits(v, w, false, &mut l);
                let c = self.b.cube(&l)?;
                holds = self.b.or(holds, c)?;
            }
            let free = self.b.not(holds)?;
            let a = self.b.and(free, amo)?;
            let o = self.b.and(holds, none)?;
            amo = self.b.or(a, o)?;
            none = self.b.and(free, none)?;
        }
        Some(Some(amo))
    }

    /// A newly generated set of one direction against everything the
    /// other has generated: a cheaper meeting replaces the best.
    fn meet_check(&mut self, set: u32, g: u64, forward: bool) -> Option<()> {
        let other = if forward { &self.r } else { &self.f };
        let mut seen: Vec<(u64, u32)> = other.layers.clone();
        seen.extend(other.open.iter().map(|(k, v)| (*k, *v)));
        for (go, l) in seen {
            if g.saturating_add(go) >= self.best {
                continue;
            }
            let x = self.b.and(set, l)?;
            if x != FALSE {
                let path = self.b.pick(x, |_| false)?;
                let m = self.enc.decode(&path);
                self.best = g + go;
                self.meet = Some(if forward { (m, g, go) } else { (m, go, g) });
            }
        }
        Some(())
    }

    /// Expand the cheapest open set of one direction.
    fn step(&mut self, forward: bool) -> Option<()> {
        let d = if forward { &mut self.f } else { &mut self.r };
        let (&g, &s) = d.open.iter().next()?;
        d.open.remove(&g);
        let closed = d.closed;
        let mut frontier = self.b.diff(s, closed)?;
        if frontier == FALSE {
            return Some(());
        }
        // The zero-cost closure, a sublayer a step, so that a plan can be
        // read back through layers of strictly falling index.
        let mut total = FALSE;
        loop {
            let d = if forward { &mut self.f } else { &mut self.r };
            d.layers.push((g, frontier));
            let closed = d.closed;
            let closed = self.b.or(closed, frontier)?;
            if forward {
                self.f.closed = closed;
            } else {
                self.r.closed = closed;
            }
            total = self.b.or(total, frontier)?;
            let mut z = FALSE;
            for ti in 0..self.trs.len() {
                if self.trs[ti].cost != 0 {
                    continue;
                }
                let i = self.step_set(frontier, ti, forward)?;
                z = self.b.or(z, i)?;
            }
            z = self.b.diff(z, closed)?;
            if z == FALSE {
                break;
            }
            self.meet_check(z, g, forward)?;
            frontier = z;
            if (self.cfg.out_of_time)() {
                return None;
            }
        }
        // The costed steps, a bucket a cost.
        let mut by_cost: BTreeMap<u64, u32> = BTreeMap::new();
        for ti in 0..self.trs.len() {
            let c = self.trs[ti].cost;
            if c == 0 {
                continue;
            }
            let i = self.step_set(total, ti, forward)?;
            if i == FALSE {
                continue;
            }
            let e = by_cost.entry(c).or_insert(FALSE);
            *e = self.b.or(*e, i)?;
            if (self.cfg.out_of_time)() {
                return None;
            }
        }
        for (c, set) in by_cost {
            let closed = if forward {
                self.f.closed
            } else {
                self.r.closed
            };
            let set = self.b.diff(set, closed)?;
            if set == FALSE {
                continue;
            }
            self.meet_check(set, g + c, forward)?;
            let d = if forward { &mut self.f } else { &mut self.r };
            let e = d.open.entry(g + c).or_insert(FALSE);
            let old = *e;
            let merged = self.b.or(old, set)?;
            let d = if forward { &mut self.f } else { &mut self.r };
            d.open.insert(g + c, merged);
        }
        self.peak = self.peak.max(self.b.live());
        Some(())
    }

    fn roots(&self) -> Vec<u32> {
        let mut r: Vec<u32> = self.trs.iter().map(|t| t.bdd).collect();
        r.extend(&self.mx);
        for d in [&self.f, &self.r] {
            r.push(d.closed);
            r.extend(d.open.values());
            r.extend(d.layers.iter().map(|l| l.1));
        }
        r
    }

    /// The operators from `m` (at distance `g` in this direction) to the
    /// direction's root, in walking order.
    fn walk(&mut self, forward: bool, mut m: Vec<u32>, mut g: u64) -> Option<Vec<u32>> {
        let layers: Vec<(u64, u32)> = if forward {
            self.f.layers.clone()
        } else {
            self.r.layers.clone()
        };
        let mut bound = layers.len();
        {
            let lits = self.enc.state_lits(&m);
            let cube = self.b.cube(&lits)?;
            for (i, &(gi, l)) in layers.iter().enumerate() {
                if gi == g && self.b.and(cube, l)? != FALSE {
                    bound = i;
                    break;
                }
            }
        }
        let mut out = Vec::new();
        while bound > 0 {
            let lits = self.enc.state_lits(&m);
            let cube = self.b.cube(&lits)?;
            let mut found = None;
            'find: for ti in 0..self.trs.len() {
                let c = self.trs[ti].cost;
                if c > g {
                    continue;
                }
                // Walking the forward layers back is a preimage; walking
                // the backward layers toward the goal is an image.
                let set = self.step_set(cube, ti, !forward)?;
                if set == FALSE {
                    continue;
                }
                for (j, &(gj, l)) in layers.iter().enumerate().take(bound) {
                    if gj + c != g {
                        continue;
                    }
                    let p = self.b.and(set, l)?;
                    if p != FALSE {
                        found = Some((ti, j, p));
                        break 'find;
                    }
                }
            }
            let (ti, j, p) = found?;
            let path = self.b.pick(p, |_| false)?;
            let n = self.enc.decode(&path);
            let op = self.trs[ti].ops.iter().copied().find(|&o| {
                let x = self.xops[o as usize].as_ref().expect("an op of a relation");
                if forward {
                    applicable(x, &n) && apply(x, &n, &self.enc) == m
                } else {
                    applicable(x, &m) && apply(x, &m, &self.enc) == n
                }
            })?;
            out.push(op);
            g -= self.trs[ti].cost;
            m = n;
            bound = j;
        }
        Some(out)
    }
}

/// Does the task fit this build's scope? `Err` is the reason it does not.
pub fn in_scope(task: &PackedTask, cf: Option<usize>, costs: &[f64]) -> Result<(), String> {
    if !task.goal_num.is_empty() {
        return Err("a numeric goal".into());
    }
    for oi in 0..task.n_ops {
        if task.n_cond_effs(oi) != 0 {
            return Err(format!(
                "op `{}` has a conditional effect",
                task.op_display[oi]
            ));
        }
        if !task.pre_num.slice(oi).is_empty() {
            return Err(format!(
                "op `{}` has a numeric condition",
                task.op_display[oi]
            ));
        }
        if task
            .num_eff
            .slice(oi)
            .iter()
            .any(|ne| Some(ne.target as usize) != cf)
        {
            return Err(format!(
                "op `{}` writes a fluent that is not the cost",
                task.op_display[oi]
            ));
        }
        let c = costs[oi];
        if !(c >= 0.0 && c.is_finite() && (c - c.round()).abs() < 1e-9) {
            return Err(format!(
                "op `{}` has cost {c}, not a non-negative integer",
                task.op_display[oi]
            ));
        }
    }
    Ok(())
}

/// The search. `costs` is per operator ([`crate::optimal::op_costs`]).
pub fn solve(
    task: &PackedTask,
    vars: &Variables,
    cf: Option<usize>,
    costs: &[f64],
    cfg: &Config,
) -> Outcome {
    let mut out = Outcome::default();
    if let Err(why) = in_scope(task, cf, costs) {
        out.stopped = Some(format!("out of scope: {why}"));
        return out;
    }
    let mut xops: Vec<Option<XOp>> = Vec::with_capacity(task.n_ops);
    for oi in 0..task.n_ops {
        match xop(task, vars, oi) {
            Ok(x) => xops.push(x),
            Err(why) => {
                out.stopped = Some(format!("out of scope: {why}"));
                return out;
            }
        }
    }
    let t_order = crate::clock::Clock::now();
    let order = if cfg.reorder {
        order_of(vars.len(), &xops)
    } else {
        (0..vars.len() as u32).collect()
    };
    out.order_secs = t_order.elapsed_secs();
    let enc = Enc::new(vars, &order);
    out.bits = enc.bits as usize;
    let mut sym = Sym {
        b: Bdd::new(cfg.max_nodes),
        enc,
        xops,
        trs: Vec::new(),
        f: Dir::default(),
        r: Dir::default(),
        best: u64::MAX,
        meet: None,
        images: 0,
        peak: 0,
        effort: (0, 0),
        undone: 0,
        strikes: [0; 2],
        mx: Vec::new(),
        cfg,
    };
    {
        let stop = cfg.out_of_time.clone();
        sym.b.set_stop(Box::new(move || stop()));
    }
    let full = |sym: &Sym, what: &str| {
        if sym.b.stopped() || (sym.cfg.out_of_time)() {
            format!("wall reached {what}")
        } else {
            format!("node budget ({} nodes) reached {what}", sym.b.max_nodes())
        }
    };

    // The relations: operators grouped by cost and written variables.
    let mut groups: BTreeMap<(u64, Vec<u32>), Vec<u32>> = BTreeMap::new();
    for (oi, x) in sym.xops.iter().enumerate() {
        if let Some(x) = x {
            let written: Vec<u32> = x.eff.iter().map(|e| e.0).collect();
            groups
                .entry((costs[oi].round() as u64, written))
                .or_default()
                .push(oi as u32);
        }
    }
    for ((cost, written), ops) in groups {
        let mut acc = FALSE;
        let mut acc_ops: Vec<u32> = Vec::new();
        let n = ops.len();
        for (k, &oi) in ops.iter().enumerate() {
            let x = sym.xops[oi as usize].clone().expect("grouped");
            let Some(t) = sym.tr_bdd(&x) else {
                out.stopped = Some(full(&sym, "building the relations"));
                return out;
            };
            let Some(u) = sym.b.or(acc, t) else {
                out.stopped = Some(full(&sym, "building the relations"));
                return out;
            };
            acc = u;
            acc_ops.push(oi);
            let last = k + 1 == n;
            if last || (acc_ops.len() % 8 == 0 && sym.b.size(acc) > cfg.relation_cap) {
                let tr = sym.tr_of(cost, written.clone(), acc, std::mem::take(&mut acc_ops));
                sym.trs.push(tr);
                acc = FALSE;
            }
        }
    }
    if cfg.merge && sym.merge_relations().is_none() {
        out.stopped = Some(full(&sym, "merging the relations"));
        return out;
    }
    out.relations = sym.trs.len();

    // The initial state, and the goal over the valid codes.
    let s0 = task.initial();
    let init: Vec<u32> = (0..vars.len())
        .map(|v| vars.value(v, &s0.bits).min(sym.enc.nvals[v] - 1))
        .collect();
    let build = (|| {
        let lits = sym.enc.state_lits(&init);
        let i = sym.b.cube(&lits)?;
        let mut gl = Vec::new();
        let mut seen: Vec<(u32, u32)> = Vec::new();
        for &f in &task.goal_pos {
            let (v, w) = (vars.fact_var[f as usize], vars.fact_val[f as usize]);
            if seen.iter().any(|p| p.0 == v && p.1 != w) {
                return Some((i, FALSE)); // two values of one variable
            }
            seen.push((v, w));
            sym.enc.lits(v, w, false, &mut gl);
        }
        let mut g = sym.b.cube(&gl)?;
        for v in 0..vars.len() {
            let n = sym.enc.nvals[v];
            if n.is_power_of_two() {
                continue;
            }
            let mut u = FALSE;
            for w in 0..n {
                let mut l = Vec::new();
                sym.enc.lits(v as u32, w, false, &mut l);
                let c = sym.b.cube(&l)?;
                u = sym.b.or(u, c)?;
            }
            g = sym.b.and(g, u)?;
        }
        // The mutex groups are a help, not a need: they are built inside
        // an allowance of nodes, and the groups past it are left out
        // (sokoban 27 spent a 15 s slice here and searched nothing).
        sym.b.allow(Some(1 << 21));
        for group in &cfg.mutex_groups {
            let add = (|| {
                let Some(m) = sym.at_most_one(vars, group)? else {
                    return Some(None);
                };
                if sym.mx.contains(&m) {
                    return Some(None);
                }
                Some(Some((m, sym.b.and(g, m)?)))
            })();
            match add {
                Some(Some((m, gm))) => {
                    sym.mx.push(m);
                    g = gm;
                }
                Some(None) => {}
                None if sym.b.over_allowance() => break,
                None => {
                    sym.b.allow(None);
                    return None;
                }
            }
        }
        sym.b.allow(None);
        Some((i, g))
    })();
    let Some((init_bdd, goal_bdd)) = build else {
        out.stopped = Some(full(&sym, "building the goal"));
        return out;
    };
    sym.f.open.insert(0, init_bdd);
    sym.r.open.insert(0, goal_bdd);
    if sym.b.and(init_bdd, goal_bdd).is_some_and(|x| x != FALSE) {
        sym.best = 0;
        sym.meet = Some((init.clone(), 0, 0));
    }

    // The search. `FF_SYM_DEBUG=1`: a line a step on stderr.
    let debug = std::env::var("FF_SYM_DEBUG").is_ok();
    let mut given_up: Option<bool> = None;
    let mut streak = [0u32; 2];
    // (The loop ends by itself when one side has seen all it can reach.)
    while let (Some(&lf), Some(&lr)) = (sym.f.open.keys().next(), sym.r.open.keys().next()) {
        if lf.saturating_add(lr) >= sym.best {
            break;
        }
        if (cfg.out_of_time)() {
            out.stopped = Some(full(&sym, "in the search"));
            break;
        }
        if sym.b.live() * 2 > sym.b.max_nodes() {
            let roots = sym.roots();
            sym.b.gc(roots);
        }
        // A side undone twice running, with no step of its own kept
        // between, is given up: the search goes on from the other alone.
        let direction = match (cfg.direction, given_up) {
            (Direction::Both, Some(true)) => Direction::Backward,
            (Direction::Both, Some(false)) => Direction::Forward,
            (d, _) => d,
        };
        let forward = match direction {
            Direction::Forward => true,
            Direction::Backward => false,
            Direction::Both => sym.effort.0 <= sym.effort.1,
        };
        let before = sym.b.made();
        let allowance = (direction == Direction::Both).then(|| {
            let other = if forward { sym.effort.1 } else { sym.effort.0 };
            other.max(1 << 18)
        });
        let saved = allowance.map(|_| {
            (
                if forward {
                    sym.f.clone()
                } else {
                    sym.r.clone()
                },
                sym.best,
                sym.meet.clone(),
            )
        });
        sym.b.allow(allowance);
        let t_step = crate::clock::Clock::now();
        let stepped = sym.step(forward);
        if debug {
            eprintln!(
                "sym: {} made {} of {:?} in {:.3}s{} live {}",
                if forward { "fw" } else { "bw" },
                sym.b.made() - before,
                allowance,
                t_step.elapsed_secs(),
                if stepped.is_none() { " REFUSED" } else { "" },
                sym.b.live()
            );
        }
        let over = sym.b.over_allowance();
        sym.b.allow(None);
        let mut made = sym.b.made() - before;
        if let (None, true, Some((dir, best, meet))) = (stepped, over, saved) {
            // Undone: the direction as it was. (A meeting the half-step
            // found is real, but is dropped with it: the step will be
            // taken again or the other side will find it.)
            if forward {
                sym.f = dir;
            } else {
                sym.r = dir;
            }
            sym.best = best;
            sym.meet = meet;
            sym.undone += 1;
            // Each undone step of a side doubles what the other must
            // spend before the side is tried again: the retries of a
            // side that keeps blowing up thin out instead of recurring
            // at every doubling of the other's step.
            let k = &mut sym.strikes[forward as usize];
            *k = (*k + 1).min(16);
            made = allowance.unwrap_or(made).saturating_mul(1 << *k);
            streak[forward as usize] += 1;
            if streak[forward as usize] >= 2 {
                given_up = Some(forward);
            }
        } else if stepped.is_some() {
            streak[forward as usize] = 0;
        }
        if forward {
            sym.effort.0 = made;
        } else {
            sym.effort.1 = made;
        }
        if stepped.is_none() && over {
            continue;
        }
        if stepped.is_none() {
            // One retry on a clean table: the step's own garbage may
            // have been the whole overrun. The open set it popped is
            // gone from `open` only if the pop happened, so put the
            // search back by re-running from the roots is not possible:
            // a budget hit mid-step is a stop.
            out.stopped = Some(full(&sym, "in the search"));
            break;
        }
        // Stepping a direction that the switch froze would never end.
        if direction == Direction::Forward && sym.f.open.is_empty() {
            break;
        }
        if direction == Direction::Backward && sym.r.open.is_empty() {
            break;
        }
    }
    out.images = sym.images;
    out.undone = sym.undone;
    out.peak_nodes = sym.peak.max(sym.b.live());
    out.layers = (sym.f.layers.len(), sym.r.layers.len());
    if out.stopped.is_some() {
        return out;
    }
    let Some((m, gf, gr)) = sym.meet.clone() else {
        out.proven = true; // no meeting and a side exhausted: no plan
        return out;
    };

    // The plan: back to the start, on to the goal, and replayed.
    let roots = sym.roots();
    sym.b.gc(roots);
    let (Some(mut head), Some(tail)) = (sym.walk(true, m.clone(), gf), sym.walk(false, m, gr))
    else {
        out.stopped = Some("the plan could not be read back from the layers".into());
        return out;
    };
    head.reverse();
    head.extend(tail);
    let mut s = task.initial();
    let mut total = 0.0;
    for &o in &head {
        if !task.op_applicable(o as usize, &s) {
            out.stopped = Some(format!(
                "the plan failed its replay at `{}`",
                task.op_display[o as usize]
            ));
            return out;
        }
        s = task.apply(o as usize, &s);
        total += costs[o as usize];
    }
    if !task.goal_met(&s) || (total - sym.best as f64).abs() > 1e-6 {
        out.stopped = Some(format!(
            "the plan failed its replay (cost {total} against {}, goal {})",
            sym.best,
            task.goal_met(&s)
        ));
        return out;
    }
    out.cost = total;
    out.ops = Some(head);
    out.proven = true;
    out
}
