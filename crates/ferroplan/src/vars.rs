//! Multi-valued variables over the propositional bitset (0.31 Lane C.0).
//!
//! The abstraction heuristics of Lane C -- pattern databases, and
//! saturated cost partitioning over them -- want a SAS+ view of the task:
//! a finite set of variables, each with a finite domain, a state an
//! assignment. The engine's state is a fact bitset and stays one; what
//! `invariants::synthesize` already finds is the raw material of a SAS+
//! translation's variables -- sound mutex groups, sets of facts of which
//! at most one is true -- though not yet the translation's cover: the
//! synthesis seeds fewer candidates than Helmert's and this selection
//! discards where his trims (0.32 Lane V.0 puts both behind `FF_INV_*`).
//! A [`Variables`] is a DISJOINT COVER of the
//! facts by those groups, largest first, every uncovered fact its own
//! binary variable, and every variable carrying one extra value, `none`,
//! for "no fact of the group is true" (the groups are at-most-one, never
//! exactly-one -- an invariant synthesis that proved exactly-one would
//! drop the value; this one does not try).
//!
//! The cover is read-only machinery: `value(v, bits)` is a handful of bit
//! tests, and nothing here touches the search.

use crate::bitset;
use crate::packed::PackedTask;
use crate::types::Domain;

#[derive(Clone, Debug)]
pub struct Variables {
    /// Per variable, its facts; value `i` is "fact `vars[v][i]` is true",
    /// value `vars[v].len()` is `none`.
    pub vars: Vec<Vec<u32>>,
    /// fact -> its variable.
    pub fact_var: Vec<u32>,
    /// fact -> its value index in its variable.
    pub fact_val: Vec<u32>,
    /// Per variable: EXACTLY one of its facts is true in every reachable
    /// state, so `none` is a value it never takes ([`Self::mark_exact`];
    /// all false until that is asked). A consumer that counts states may
    /// then leave `none` out ([`Self::states`]); `size` and `none` do not
    /// change, so one that does not ask sees nothing.
    pub exact: Vec<bool>,
}

impl Variables {
    /// The cover from the task's mutex groups.
    pub fn from_task(domain: &Domain, task: &PackedTask) -> Variables {
        let groups = crate::invariants::synthesize(domain, task);
        let mut v = Variables::from_groups(task.n_facts, &groups);
        if std::env::var("FF_PDB_EXACT").is_ok_and(|x| x != "0") {
            v.mark_exact(task);
        }
        v
    }

    /// Mark the variables that are exactly-one (0.32 Lane V.1,
    /// `FF_PDB_EXACT=1`). A variable is at-most-one already (its facts are
    /// a mutex group); it is exactly-one when the initial state holds one
    /// of its facts and no operator can leave it empty: every operator
    /// that deletes one of its facts adds one, unconditionally, and no
    /// conditional effect (the shared monitor block included) touches it
    /// at all. Judged on the grounded operators, and conservatively: a
    /// variable this refuses keeps its `none`.
    pub fn mark_exact(&mut self, task: &PackedTask) {
        let mut ok: Vec<bool> = self
            .vars
            .iter()
            .map(|g| {
                g.len() >= 2
                    && g.iter()
                        .filter(|&&f| bitset::test(&task.init_bits, f as usize))
                        .count()
                        == 1
            })
            .collect();
        let mut dels: Vec<u32> = Vec::new();
        for oi in 0..task.n_ops {
            for ce in task.cond_effs(oi) {
                for &f in ce.add.iter().chain(ce.del.iter()) {
                    ok[self.fact_var[f as usize] as usize] = false;
                }
            }
            dels.clear();
            dels.extend(
                task.del
                    .slice(oi)
                    .iter()
                    .map(|&f| self.fact_var[f as usize]),
            );
            dels.sort_unstable();
            dels.dedup();
            for &v in &dels {
                if ok[v as usize]
                    && !task
                        .add
                        .slice(oi)
                        .iter()
                        .any(|&f| self.fact_var[f as usize] == v)
                {
                    ok[v as usize] = false;
                }
            }
        }
        self.exact = ok;
    }

    /// How many values a state-counting consumer gives variable `v`: its
    /// facts, and `none` unless the variable is exactly-one.
    pub fn states(&self, v: usize) -> u32 {
        self.vars[v].len() as u32 + u32::from(!self.exact[v])
    }

    /// The cover from any family of sound groups: a greedy disjoint
    /// selection, largest first (ties by first fact, so the cover is
    /// deterministic), then singletons for what is left.
    pub fn from_groups(n_facts: usize, groups: &[Vec<u32>]) -> Variables {
        Variables::from_groups_with(n_facts, groups, crate::invariants::inv_flag("TRIM"))
    }

    /// [`Self::from_groups`] with the selection named. `trim` (0.32 Lane
    /// V.0, `FF_INV_TRIM`) is Helmert 2009's Fig. 17: a group that shares
    /// facts with a chosen one is not discarded whole, it is cut down to
    /// what is still uncovered and competes again at that size (a subset
    /// of a mutex group is a mutex group). Without it, blocksworld's hand
    /// group `{handempty, holding(*)}` taken first costs every block's
    /// support group `{on(x,*), ontable(x), holding(x)}`.
    pub fn from_groups_with(n_facts: usize, groups: &[Vec<u32>], trim: bool) -> Variables {
        if trim {
            return Variables::trimmed(n_facts, groups);
        }
        let mut order: Vec<&Vec<u32>> = groups.iter().filter(|g| g.len() >= 2).collect();
        order.sort_by_key(|g| (std::cmp::Reverse(g.len()), g.first().copied().unwrap_or(0)));
        let mut covered = vec![false; n_facts];
        let mut vars: Vec<Vec<u32>> = Vec::new();
        for g in order {
            if g.iter().any(|&f| covered[f as usize]) {
                continue;
            }
            let mut facts = g.clone();
            facts.sort_unstable();
            facts.dedup();
            for &f in &facts {
                covered[f as usize] = true;
            }
            vars.push(facts);
        }
        Variables::finish(n_facts, vars, &covered)
    }

    /// The trimming selection: always the largest REMAINDER next (ties by
    /// its first fact). A heap of (size, first fact, group) with lazy
    /// re-pricing -- a popped group whose remainder shrank goes back in at
    /// its new size.
    fn trimmed(n_facts: usize, groups: &[Vec<u32>]) -> Variables {
        use std::cmp::Reverse;
        use std::collections::BinaryHeap;
        let mut rest: Vec<Vec<u32>> = groups
            .iter()
            .filter(|g| g.len() >= 2)
            .map(|g| {
                let mut g = g.clone();
                g.sort_unstable();
                g.dedup();
                g
            })
            .collect();
        let mut heap: BinaryHeap<(usize, Reverse<u32>, Reverse<usize>)> = rest
            .iter()
            .enumerate()
            .filter(|(_, g)| g.len() >= 2)
            .map(|(i, g)| (g.len(), Reverse(g[0]), Reverse(i)))
            .collect();
        let mut covered = vec![false; n_facts];
        let mut vars: Vec<Vec<u32>> = Vec::new();
        while let Some((size, _, Reverse(i))) = heap.pop() {
            rest[i].retain(|&f| !covered[f as usize]);
            let g = &rest[i];
            if g.len() < 2 {
                continue;
            }
            if g.len() < size {
                heap.push((g.len(), Reverse(g[0]), Reverse(i)));
                continue;
            }
            for &f in g {
                covered[f as usize] = true;
            }
            vars.push(std::mem::take(&mut rest[i]));
        }
        Variables::finish(n_facts, vars, &covered)
    }

    /// Singletons for what the groups left, and the fact indexes.
    fn finish(n_facts: usize, mut vars: Vec<Vec<u32>>, covered: &[bool]) -> Variables {
        for (f, &c) in covered.iter().enumerate() {
            if !c {
                vars.push(vec![f as u32]);
            }
        }
        let mut fact_var = vec![u32::MAX; n_facts];
        let mut fact_val = vec![u32::MAX; n_facts];
        for (v, facts) in vars.iter().enumerate() {
            for (i, &f) in facts.iter().enumerate() {
                fact_var[f as usize] = v as u32;
                fact_val[f as usize] = i as u32;
            }
        }
        let exact = vec![false; vars.len()];
        Variables {
            vars,
            fact_var,
            fact_val,
            exact,
        }
    }

    pub fn len(&self) -> usize {
        self.vars.len()
    }

    pub fn is_empty(&self) -> bool {
        self.vars.is_empty()
    }

    /// Domain size of variable `v`: its facts plus `none`.
    pub fn size(&self, v: usize) -> u32 {
        self.vars[v].len() as u32 + 1
    }

    /// The `none` value of variable `v`.
    pub fn none(&self, v: usize) -> u32 {
        self.vars[v].len() as u32
    }

    /// The value of variable `v` in a state: the index of its true fact,
    /// or `none`.
    pub fn value(&self, v: usize, bits: &[u64]) -> u32 {
        for (i, &f) in self.vars[v].iter().enumerate() {
            if bitset::test(bits, f as usize) {
                return i as u32;
            }
        }
        self.none(v)
    }

    /// How many variables are multi-valued (a group of two or more facts).
    pub fn multi_valued(&self) -> usize {
        self.vars.iter().filter(|v| v.len() >= 2).count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_disjoint_cover_with_singletons() {
        // facts 0..6; groups {0,1,2}, {2,3} (overlaps 2, loses to the
        // larger), {4,5}.
        let v = Variables::from_groups(7, &[vec![2, 3], vec![0, 1, 2], vec![4, 5]]);
        assert_eq!(v.vars, vec![vec![0, 1, 2], vec![4, 5], vec![3], vec![6]]);
        assert_eq!(v.fact_var[2], 0);
        assert_eq!(v.fact_val[2], 2);
        assert_eq!(v.fact_var[3], 2);
        assert_eq!(v.size(0), 4);
        assert_eq!(v.none(0), 3);
        assert_eq!(v.multi_valued(), 2);
        let mut bits = vec![0u64; 1];
        assert_eq!(v.value(0, &bits), 3);
        bitset::set(&mut bits, 1);
        assert_eq!(v.value(0, &bits), 1);
        bitset::set(&mut bits, 6);
        assert_eq!(v.value(3, &bits), 0);
        assert_eq!(v.value(2, &bits), 1);
    }

    #[test]
    fn trimming_keeps_what_an_overlap_leaves() {
        // The hand group {0,1,2,3} first; each support group {h, a, b}
        // overlaps it at one fact and survives as its other two.
        let groups = [vec![0, 1, 2, 3], vec![1, 4, 5], vec![2, 6, 7], vec![3, 8]];
        let skip = Variables::from_groups_with(10, &groups, false);
        assert_eq!(skip.multi_valued(), 1);
        let trim = Variables::from_groups_with(10, &groups, true);
        assert_eq!(
            trim.vars,
            vec![vec![0, 1, 2, 3], vec![4, 5], vec![6, 7], vec![8], vec![9]]
        );
        // Every fact in exactly one variable.
        let mut seen = [0; 10];
        for v in &trim.vars {
            for &f in v {
                seen[f as usize] += 1;
            }
        }
        assert!(seen.iter().all(|&n| n == 1));
    }
}
