//! A small BDD package (0.32 Lane V.2), in-house.
//!
//! Priced against a crate first, as the roadmap asks. OxiDD is the one
//! serious Rust candidate (apply-exists, a node capacity that refuses
//! instead of aborting), and it is a concurrent framework with a worker
//! pool of its own; `biodivine-lib-bdd` keeps every function as its own
//! node vector, with no shared table for an image computation to lean on;
//! CUDD is C. This crate has no algorithmic dependency but its own SAT
//! solver, builds for wasm32, and promises the same plan at any worker
//! count -- and what a symbolic planner needs of a BDD package is short:
//!
//! * a shared unique table and a lossy computed cache,
//! * `and`, `or`, `not`, `diff`,
//! * the relational product `and_exists` (conjoin and quantify in one
//!   pass -- the whole cost of an image),
//! * an order-preserving `rename` (primed bits back to unprimed ones),
//! * a node budget that REFUSES (`None`) rather than grows without bound,
//! * a mark-and-sweep `gc` from roots the caller names.
//!
//! No complement edges and no dynamic reordering: the order is static and
//! comes from the variable layer (Lane V.0's cover), which is the point
//! of gating V.2 on it. Level `i` is variable `i`; a smaller level is
//! nearer the root. Node ids are stable across `gc`.

/// The constant false function.
pub const FALSE: u32 = 0;
/// The constant true function.
pub const TRUE: u32 = 1;

const TERMINAL: u32 = u32::MAX;
const FREE: u32 = u32::MAX - 1;
const EMPTY: u32 = u32::MAX;

#[derive(Clone, Copy)]
struct Node {
    var: u32,
    lo: u32,
    hi: u32,
}

#[derive(Clone, Copy)]
struct CacheEntry {
    op: u32,
    a: u32,
    b: u32,
    r: u32,
}

const OP_AND: u32 = 1;
const OP_OR: u32 = 2;
const OP_NOT: u32 = 3;
const OP_DIFF: u32 = 4;
/// Tagged operations (a variable set or a renaming) start here: the tag
/// is added to the op code, so two sets never share a cache line's key.
const OP_TAGGED: u32 = 16;

/// A set of levels to quantify out, made by [`Bdd::varset`].
#[derive(Clone, Debug)]
pub struct VarSet {
    tag: u32,
    member: Vec<bool>,
    /// The deepest member: below it nothing is quantified.
    last: u32,
}

/// A renaming of levels, made by [`Bdd::renaming`]. It must keep the
/// order of the levels in the support of whatever it is applied to.
#[derive(Clone, Debug)]
pub struct Renaming {
    tag: u32,
    map: Vec<u32>,
}

/// The manager: every function is a node id in it.
pub struct Bdd {
    nodes: Vec<Node>,
    free: Vec<u32>,
    table: Vec<u32>,
    live: usize,
    cache: Vec<CacheEntry>,
    max_nodes: usize,
    next_tag: u32,
    /// Nodes ever made: the deterministic measure of work done.
    made: u64,
    /// Asked every 2^16 nodes made; true refuses from then on, so one
    /// long operation cannot run through a wall.
    stop: Option<Box<dyn Fn() -> bool>>,
    stopped: bool,
    /// `made` may not pass this (an allowance for one piece of work).
    limit: u64,
    over_limit: bool,
}

#[inline]
fn mix(a: u32, b: u32, c: u32) -> usize {
    let mut h = (a as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    h ^= (b as u64).wrapping_mul(0xC2B2_AE3D_27D4_EB4F);
    h = h.rotate_left(29);
    h ^= (c as u64).wrapping_mul(0x1656_67B1_9E37_79F9);
    h ^= h >> 32;
    h = h.wrapping_mul(0xD6E8_FEB8_6659_FD93);
    (h ^ (h >> 29)) as usize
}

impl Bdd {
    /// A manager that refuses to hold more than `max_nodes` live nodes.
    pub fn new(max_nodes: usize) -> Bdd {
        let t = Node {
            var: TERMINAL,
            lo: 0,
            hi: 0,
        };
        Bdd {
            nodes: vec![t, t],
            free: Vec::new(),
            table: vec![EMPTY; 1 << 12],
            live: 2,
            cache: vec![
                CacheEntry {
                    op: 0,
                    a: 0,
                    b: 0,
                    r: 0
                };
                1 << 14
            ],
            max_nodes: max_nodes.max(16),
            next_tag: 0,
            made: 0,
            stop: None,
            stopped: false,
            limit: u64::MAX,
            over_limit: false,
        }
    }

    /// A stop asked every 2^16 nodes made: once it answers true every
    /// operation that needs a new node refuses.
    pub fn set_stop(&mut self, stop: Box<dyn Fn() -> bool>) {
        self.stop = Some(stop);
    }

    /// Allow `nodes` more nodes to be made (`None`: no allowance); past
    /// it every operation that needs a new node refuses, and
    /// [`Bdd::over_allowance`] says that this was why.
    pub fn allow(&mut self, nodes: Option<u64>) {
        self.limit = nodes.map_or(u64::MAX, |n| self.made.saturating_add(n));
        self.over_limit = false;
    }

    /// Did the last refusal come from the allowance?
    pub fn over_allowance(&self) -> bool {
        self.over_limit
    }

    /// Did the stop fire (as against the node budget)?
    pub fn stopped(&self) -> bool {
        self.stopped
    }

    /// Nodes ever made.
    pub fn made(&self) -> u64 {
        self.made
    }

    /// Live nodes (the two terminals included).
    pub fn live(&self) -> usize {
        self.live
    }

    /// The node budget.
    pub fn max_nodes(&self) -> usize {
        self.max_nodes
    }

    #[inline]
    fn level(&self, f: u32) -> u32 {
        self.nodes[f as usize].var
    }

    #[inline]
    fn cofactors(&self, f: u32, top: u32) -> (u32, u32) {
        let n = self.nodes[f as usize];
        if n.var == top {
            (n.lo, n.hi)
        } else {
            (f, f)
        }
    }

    fn grow_table(&mut self) {
        let cap = self.table.len() * 2;
        let mut t = vec![EMPTY; cap];
        for (i, n) in self.nodes.iter().enumerate().skip(2) {
            if n.var >= FREE {
                continue;
            }
            let mut h = mix(n.var, n.lo, n.hi) & (cap - 1);
            while t[h] != EMPTY {
                h = (h + 1) & (cap - 1);
            }
            t[h] = i as u32;
        }
        self.table = t;
        // The cache follows the table: a quarter of its slots stays a fair
        // hit rate without owning the memory.
        if self.cache.len() < cap {
            self.cache = vec![
                CacheEntry {
                    op: 0,
                    a: 0,
                    b: 0,
                    r: 0
                };
                cap
            ];
        }
    }

    /// The node `(var, lo, hi)`, reduced and shared. `None` at the budget.
    fn mk(&mut self, var: u32, lo: u32, hi: u32) -> Option<u32> {
        if lo == hi {
            return Some(lo);
        }
        let mask = self.table.len() - 1;
        let mut h = mix(var, lo, hi) & mask;
        loop {
            let id = self.table[h];
            if id == EMPTY {
                break;
            }
            let n = self.nodes[id as usize];
            if n.var == var && n.lo == lo && n.hi == hi {
                return Some(id);
            }
            h = (h + 1) & mask;
        }
        if self.live >= self.max_nodes || self.stopped {
            return None;
        }
        if self.made >= self.limit {
            self.over_limit = true;
            return None;
        }
        self.made += 1;
        if self.made & 0xFFFF == 0 && self.stop.as_ref().is_some_and(|f| f()) {
            self.stopped = true;
            return None;
        }
        let node = Node { var, lo, hi };
        let id = if let Some(id) = self.free.pop() {
            self.nodes[id as usize] = node;
            id
        } else {
            self.nodes.push(node);
            (self.nodes.len() - 1) as u32
        };
        self.table[h] = id;
        self.live += 1;
        if self.live * 2 > self.table.len() {
            self.grow_table();
        }
        Some(id)
    }

    #[inline]
    fn cached(&self, op: u32, a: u32, b: u32) -> Option<u32> {
        let e = self.cache[mix(op, a, b) & (self.cache.len() - 1)];
        (e.op == op && e.a == a && e.b == b).then_some(e.r)
    }

    #[inline]
    fn remember(&mut self, op: u32, a: u32, b: u32, r: u32) {
        let i = mix(op, a, b) & (self.cache.len() - 1);
        self.cache[i] = CacheEntry { op, a, b, r };
    }

    /// The function "level `var` is true".
    pub fn var(&mut self, var: u32) -> Option<u32> {
        self.mk(var, FALSE, TRUE)
    }

    /// The conjunction of literals `(level, value)`.
    pub fn cube(&mut self, lits: &[(u32, bool)]) -> Option<u32> {
        let mut l: Vec<(u32, bool)> = lits.to_vec();
        l.sort_unstable();
        l.dedup();
        let mut f = TRUE;
        for w in l.windows(2) {
            if w[0].0 == w[1].0 {
                return Some(FALSE); // a level both true and false
            }
        }
        for &(v, val) in l.iter().rev() {
            f = if val {
                self.mk(v, FALSE, f)?
            } else {
                self.mk(v, f, FALSE)?
            };
        }
        Some(f)
    }

    pub fn and(&mut self, a: u32, b: u32) -> Option<u32> {
        if a == b || b == TRUE {
            return Some(a);
        }
        if a == TRUE {
            return Some(b);
        }
        if a == FALSE || b == FALSE {
            return Some(FALSE);
        }
        let (a, b) = if a < b { (a, b) } else { (b, a) };
        if let Some(r) = self.cached(OP_AND, a, b) {
            return Some(r);
        }
        let top = self.level(a).min(self.level(b));
        let (a0, a1) = self.cofactors(a, top);
        let (b0, b1) = self.cofactors(b, top);
        let lo = self.and(a0, b0)?;
        let hi = self.and(a1, b1)?;
        let r = self.mk(top, lo, hi)?;
        self.remember(OP_AND, a, b, r);
        Some(r)
    }

    pub fn or(&mut self, a: u32, b: u32) -> Option<u32> {
        if a == b || b == FALSE {
            return Some(a);
        }
        if a == FALSE {
            return Some(b);
        }
        if a == TRUE || b == TRUE {
            return Some(TRUE);
        }
        let (a, b) = if a < b { (a, b) } else { (b, a) };
        if let Some(r) = self.cached(OP_OR, a, b) {
            return Some(r);
        }
        let top = self.level(a).min(self.level(b));
        let (a0, a1) = self.cofactors(a, top);
        let (b0, b1) = self.cofactors(b, top);
        let lo = self.or(a0, b0)?;
        let hi = self.or(a1, b1)?;
        let r = self.mk(top, lo, hi)?;
        self.remember(OP_OR, a, b, r);
        Some(r)
    }

    pub fn not(&mut self, a: u32) -> Option<u32> {
        if a <= TRUE {
            return Some(1 - a);
        }
        if let Some(r) = self.cached(OP_NOT, a, 0) {
            return Some(r);
        }
        let n = self.nodes[a as usize];
        let lo = self.not(n.lo)?;
        let hi = self.not(n.hi)?;
        let r = self.mk(n.var, lo, hi)?;
        self.remember(OP_NOT, a, 0, r);
        Some(r)
    }

    /// `a` and not `b`.
    pub fn diff(&mut self, a: u32, b: u32) -> Option<u32> {
        if a == FALSE || b == TRUE || a == b {
            return Some(FALSE);
        }
        if b == FALSE {
            return Some(a);
        }
        if a == TRUE {
            return self.not(b);
        }
        if let Some(r) = self.cached(OP_DIFF, a, b) {
            return Some(r);
        }
        let top = self.level(a).min(self.level(b));
        let (a0, a1) = self.cofactors(a, top);
        let (b0, b1) = self.cofactors(b, top);
        let lo = self.diff(a0, b0)?;
        let hi = self.diff(a1, b1)?;
        let r = self.mk(top, lo, hi)?;
        self.remember(OP_DIFF, a, b, r);
        Some(r)
    }

    /// A set of levels for [`Bdd::and_exists`].
    pub fn varset(&mut self, levels: &[u32]) -> VarSet {
        let n = levels.iter().map(|&l| l as usize + 1).max().unwrap_or(0);
        let mut member = vec![false; n];
        for &l in levels {
            member[l as usize] = true;
        }
        self.next_tag += 1;
        VarSet {
            tag: self.next_tag,
            member,
            last: levels.iter().copied().max().unwrap_or(0),
        }
    }

    /// A renaming `from -> to` for [`Bdd::rename`]; other levels stay.
    pub fn renaming(&mut self, pairs: &[(u32, u32)]) -> Renaming {
        let n = pairs
            .iter()
            .map(|&(f, _)| f as usize + 1)
            .max()
            .unwrap_or(0);
        let mut map: Vec<u32> = (0..n as u32).collect();
        for &(f, t) in pairs {
            map[f as usize] = t;
        }
        self.next_tag += 1;
        Renaming {
            tag: self.next_tag,
            map,
        }
    }

    /// The relational product: exists `vars` . `a` and `b`, in one pass.
    pub fn and_exists(&mut self, a: u32, b: u32, vars: &VarSet) -> Option<u32> {
        if a == FALSE || b == FALSE {
            return Some(FALSE);
        }
        if a == TRUE && b == TRUE {
            return Some(TRUE);
        }
        let top = self.level(a).min(self.level(b));
        if top > vars.last {
            // Nothing left to quantify below here.
            return self.and(a, b);
        }
        let (a, b) = if a < b { (a, b) } else { (b, a) };
        let op = OP_TAGGED + vars.tag;
        if let Some(r) = self.cached(op, a, b) {
            return Some(r);
        }
        let (a0, a1) = self.cofactors(a, top);
        let (b0, b1) = self.cofactors(b, top);
        let r = if vars.member.get(top as usize).copied().unwrap_or(false) {
            let lo = self.and_exists(a0, b0, vars)?;
            if lo == TRUE {
                TRUE
            } else {
                let hi = self.and_exists(a1, b1, vars)?;
                self.or(lo, hi)?
            }
        } else {
            let lo = self.and_exists(a0, b0, vars)?;
            let hi = self.and_exists(a1, b1, vars)?;
            self.mk(top, lo, hi)?
        };
        self.remember(op, a, b, r);
        Some(r)
    }

    /// `f` with its levels renamed. The renaming must keep the order of
    /// the levels `f` depends on (debug-asserted): a primed bit moving
    /// onto its quantified-out unprimed neighbour does.
    pub fn rename(&mut self, f: u32, ren: &Renaming) -> Option<u32> {
        if f <= TRUE {
            return Some(f);
        }
        let op = OP_TAGGED + ren.tag;
        if let Some(r) = self.cached(op, f, 0) {
            return Some(r);
        }
        let n = self.nodes[f as usize];
        let lo = self.rename(n.lo, ren)?;
        let hi = self.rename(n.hi, ren)?;
        let to = ren.map.get(n.var as usize).copied().unwrap_or(n.var);
        debug_assert!(
            (lo <= TRUE || self.level(lo) > to) && (hi <= TRUE || self.level(hi) > to),
            "a renaming that does not keep the order"
        );
        let r = self.mk(to, lo, hi)?;
        self.remember(op, f, 0, r);
        Some(r)
    }

    /// Does `f` hold under the assignment `value(level)`?
    pub fn eval(&self, mut f: u32, value: impl Fn(u32) -> bool) -> bool {
        while f > TRUE {
            let n = self.nodes[f as usize];
            f = if value(n.var) { n.hi } else { n.lo };
        }
        f == TRUE
    }

    /// One satisfying path of `f` as `(level, value)` literals (levels
    /// not on the path are free), preferring `prefer(level)` where both
    /// branches can be satisfied. `None` when `f` is false.
    pub fn pick(&self, mut f: u32, prefer: impl Fn(u32) -> bool) -> Option<Vec<(u32, bool)>> {
        if f == FALSE {
            return None;
        }
        let mut out = Vec::new();
        while f > TRUE {
            let n = self.nodes[f as usize];
            let want = prefer(n.var);
            let (first, second) = if want { (n.hi, n.lo) } else { (n.lo, n.hi) };
            if first != FALSE {
                out.push((n.var, want));
                f = first;
            } else {
                out.push((n.var, !want));
                f = second;
            }
        }
        Some(out)
    }

    /// Nodes of `f` (terminals not counted).
    pub fn size(&self, f: u32) -> usize {
        let mut seen = std::collections::HashSet::new();
        let mut stack = vec![f];
        while let Some(x) = stack.pop() {
            if x > TRUE && seen.insert(x) {
                let n = self.nodes[x as usize];
                stack.push(n.lo);
                stack.push(n.hi);
            }
        }
        seen.len()
    }

    /// Free every node not reachable from `roots`. Ids of the nodes that
    /// stay do not change; the computed cache is dropped.
    pub fn gc(&mut self, roots: impl IntoIterator<Item = u32>) {
        let mut mark = vec![false; self.nodes.len()];
        mark[0] = true;
        mark[1] = true;
        let mut stack: Vec<u32> = roots.into_iter().collect();
        while let Some(x) = stack.pop() {
            if !mark[x as usize] {
                mark[x as usize] = true;
                let n = self.nodes[x as usize];
                stack.push(n.lo);
                stack.push(n.hi);
            }
        }
        self.free.clear();
        self.live = 2;
        for i in 2..self.nodes.len() {
            if mark[i] && self.nodes[i].var < FREE {
                self.live += 1;
            } else {
                self.nodes[i].var = FREE;
                self.free.push(i as u32);
            }
        }
        // The table again from the survivors, at a size that fits them.
        let mut cap = 1usize << 12;
        while cap < self.live * 4 {
            cap *= 2;
        }
        let cap = cap.min(self.table.len().max(1 << 12));
        let mut t = vec![EMPTY; cap];
        for (i, n) in self.nodes.iter().enumerate().skip(2) {
            if n.var >= FREE {
                continue;
            }
            let mut h = mix(n.var, n.lo, n.hi) & (cap - 1);
            while t[h] != EMPTY {
                h = (h + 1) & (cap - 1);
            }
            t[h] = i as u32;
        }
        self.table = t;
        for e in self.cache.iter_mut() {
            e.op = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const N: u32 = 6;

    /// The truth table of `f` over `N` levels, one bit an assignment.
    fn table(b: &Bdd, f: u32) -> u64 {
        let mut t = 0u64;
        for m in 0..(1u64 << N) {
            if b.eval(f, |l| m >> l & 1 == 1) {
                t |= 1 << m;
            }
        }
        t
    }

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
    }

    /// A random function, with its truth table built beside it.
    fn random(b: &mut Bdd, rng: &mut Rng, depth: u32) -> (u32, u64) {
        if depth == 0 || rng.next() % 5 == 0 {
            let v = (rng.next() % N as u64) as u32;
            let f = b.var(v).unwrap();
            let mut t = 0u64;
            for m in 0..(1u64 << N) {
                if m >> v & 1 == 1 {
                    t |= 1 << m;
                }
            }
            return (f, t);
        }
        let (x, tx) = random(b, rng, depth - 1);
        let (y, ty) = random(b, rng, depth - 1);
        match rng.next() % 4 {
            0 => (b.and(x, y).unwrap(), tx & ty),
            1 => (b.or(x, y).unwrap(), tx | ty),
            2 => (b.diff(x, y).unwrap(), tx & !ty),
            _ => (b.not(x).unwrap(), !tx),
        }
    }

    #[test]
    fn the_connectives_agree_with_truth_tables() {
        let mut b = Bdd::new(1 << 20);
        let mut rng = Rng(0x0BDD_0032);
        for _ in 0..300 {
            let (f, t) = random(&mut b, &mut rng, 5);
            assert_eq!(table(&b, f), t);
        }
    }

    #[test]
    fn equal_functions_are_one_node() {
        let mut b = Bdd::new(1 << 16);
        let (x, y, z) = (b.var(0).unwrap(), b.var(1).unwrap(), b.var(2).unwrap());
        let xy = b.and(x, y).unwrap();
        let l = b.or(xy, z).unwrap();
        let xz = b.or(x, z).unwrap();
        let yz = b.or(y, z).unwrap();
        let r = b.and(xz, yz).unwrap();
        assert_eq!(l, r);
        let nn = b.not(l).unwrap();
        assert_eq!(b.not(nn).unwrap(), l);
    }

    #[test]
    fn the_relational_product_is_conjoin_then_quantify() {
        let mut b = Bdd::new(1 << 20);
        let mut rng = Rng(0xA11D_E715);
        for round in 0..200 {
            let (f, tf) = random(&mut b, &mut rng, 4);
            let (g, tg) = random(&mut b, &mut rng, 4);
            let qmask = rng.next() % (1 << N);
            let levels: Vec<u32> = (0..N).filter(|l| qmask >> l & 1 == 1).collect();
            let vs = b.varset(&levels);
            let r = b.and_exists(f, g, &vs).unwrap();
            // Brute force: an assignment holds if some change of the
            // quantified levels satisfies both.
            let both = tf & tg;
            let mut want = 0u64;
            for m in 0..(1u64 << N) {
                let mut any = false;
                let mut sub = qmask;
                loop {
                    let m2 = (m & !qmask) | sub;
                    if both >> m2 & 1 == 1 {
                        any = true;
                        break;
                    }
                    if sub == 0 {
                        break;
                    }
                    sub = (sub - 1) & qmask;
                }
                if any {
                    want |= 1 << m;
                }
            }
            assert_eq!(table(&b, r), want, "round {round}");
        }
    }

    #[test]
    fn a_renaming_moves_primed_bits_home() {
        // Levels 1, 3, 5 are the primed twins of 0, 2, 4.
        let mut b = Bdd::new(1 << 16);
        let (p0, p1, p2) = (b.var(1).unwrap(), b.var(3).unwrap(), b.var(5).unwrap());
        let a = b.and(p0, p1).unwrap();
        let np2 = b.not(p2).unwrap();
        let f = b.or(a, np2).unwrap();
        let ren = b.renaming(&[(1, 0), (3, 2), (5, 4)]);
        let g = b.rename(f, &ren).unwrap();
        let (x0, x1, x2) = (b.var(0).unwrap(), b.var(2).unwrap(), b.var(4).unwrap());
        let a = b.and(x0, x1).unwrap();
        let nx2 = b.not(x2).unwrap();
        assert_eq!(g, b.or(a, nx2).unwrap());
    }

    #[test]
    fn cubes_pick_and_eval() {
        let mut b = Bdd::new(1 << 16);
        let c = b.cube(&[(4, true), (1, false), (2, true)]).unwrap();
        assert!(b.eval(c, |l| l == 4 || l == 2));
        assert!(!b.eval(c, |l| l == 4 || l == 2 || l == 1));
        let p = b.pick(c, |_| false).unwrap();
        assert_eq!(p, vec![(1, false), (2, true), (4, true)]);
        assert_eq!(b.cube(&[(3, true), (3, false)]).unwrap(), FALSE);
        assert!(b.pick(FALSE, |_| true).is_none());
        assert_eq!(b.size(c), 3);
    }

    #[test]
    fn the_budget_refuses_and_gc_gives_it_back() {
        let mut b = Bdd::new(64);
        // A parity function is linear, a few of them with garbage are not.
        let mut keep = b.var(0).unwrap();
        let mut refused = false;
        for round in 0..200u32 {
            let v = b.var(round % 12);
            let Some(v) = v else {
                refused = true;
                break;
            };
            let Some(a) = b.diff(keep, v) else {
                refused = true;
                break;
            };
            let Some(c) = b.diff(v, keep) else {
                refused = true;
                break;
            };
            let Some(x) = b.or(a, c) else {
                refused = true;
                break;
            };
            keep = x;
        }
        assert!(refused, "64 nodes should not hold 200 rounds of garbage");
        let before = table(&b, keep);
        b.gc([keep]);
        assert!(b.live() < 64);
        assert_eq!(table(&b, keep), before, "gc changed a root");
        // And there is room to work again.
        let v = b.var(13).unwrap();
        assert!(b.and(keep, v).is_some());
    }
}
