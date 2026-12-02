# Invariants and the variable cover: a code read (no builds, no runs)

Repo read: `/Volumes/Data/Projects/ferroplan-0.31` (paths below are relative to `crates/ferroplan/src/` unless absolute).
Reference: Helmert, AIJ 173 (2009), fetched from ai.dmi.unibas.ch (text extract at
`/private/tmp/claude-501/-Volumes-Data-Projects-ferroplan/0d57fe0a-d7bb-4d44-87f3-475d1bdf7c9b/scratchpad/helmert.txt`), and Fast Downward release-24.06
`translate/{invariant_finder,invariants,fact_groups}.py` (copies in the `fd/` folder beside it).

Tags: **VERIFIED** = I read the code or paper line cited. **INFERRED** = reasoning by hand from those lines; nothing was executed.

Note: `docs/roadmap-0.32.md` is not in `/Volumes/Data/Projects/ferroplan/docs/`; the copy I read is `/Volumes/Data/Projects/ferroplan-0.32/docs/roadmap-0.32.md` (Lane V at lines 173-205).

## Headline

The cover is thin on openstacks because `synthesize` only ever seeds candidates with **exactly one counted position**. Helmert / Fast Downward also seed the candidate with **zero** counted positions (all arguments are parameters). Every per-object variable whose member predicates are all unary, such as `{waiting(o), started(o), shipped(o)}` and `{made(p), not-made(p)}`, is reachable only from that zero-counted seed. Hand-simulating the code on the openstacks STRIPS domain yields exactly one group, `{stacks-avail(*)}`, which matches the 0.31 receipt "1 multi-valued variable of 155". The refinement loop itself already handles these shapes; only the seed is missing.

---

## Q1. What `invariants.rs` implements

- **Lifted synthesis, ground instantiation.** VERIFIED. Candidates are lifted (`Candidate { nparams, members }`, lines 98-102); actions are read from the parsed `Domain` (`domain.actions`, line 49); groups are instantiated over the grounded task's fact names by string parsing (`parse_fact`, lines 81-90; `instantiate`, 332-371).
- **Candidate shape.** VERIFIED. Each member is a predicate with roles per argument: `Some(j)` = parameter j, `None` = counted (lines 93-96). At most one counted position per member (`build_member`, line 291). At most one member per predicate (`has_pred` checks at lines 268 and 316). Up to `MAX_MEMBERS = 5` members (line 33, enforced line 314).
- **Seeds.** VERIFIED. For each predicate of arity >= 1 with at least 2 ground facts, one seed per argument position, that position counted (lines 52-62; `seed_candidate` 129-147 sets `nparams = arity - 1`). Consequences:
  - There is **no zero-counted seed**. For a unary predicate the only seed has `nparams = 0`, meaning "at most one object in the whole task has this property".
  - Nullary predicates are never seeds (line 54-56); they can only join by refinement.
  - Predicates with fewer than 2 ground facts are never seeds (line 58).
  - Seeds are not restricted to predicates that occur in effects (static predicates are seeded too, if the grounder keeps their facts).
- **Verification** (`first_problem`, 224-261). VERIFIED.
  - Too heavy: two add atoms of one action whose parameter bindings are syntactically equal term lists (235-241) leads to Drop.
  - Balanced: an add is balanced only by a delete with a syntactically equal binding whose atom is also a positive conjunct of the precondition with identical terms (243-250, `atom_required` 214-216).
  - Term equality is purely syntactic (`term_eq`, 202-208): same variable name or same constant. No reasoning about two different parameters taking the same object, and no use of `(not (= ?x ?y))`.
- **Refinement** (`propose` 265-276, `refine` 301-328). VERIFIED. On the first unbalanced add, branch over every deleted-and-required atom of a predicate not yet in the candidate, whose arguments bind every parameter of the unbalanced add and leave at most one position counted. Depth-first stack, `REFINE_BUDGET = 600` candidate checks per seed (lines 34, 304-309). No time limit, no global candidate cap, no seen-set.
- **Conditional and quantified effects.** VERIFIED. Any predicate that appears under `when` or `forall` in any action is recorded as `guarded` (179-199), and any candidate containing such a predicate is dropped outright (226-228). Conservative rejection, not analysis.
- **Preconditions.** VERIFIED. Only top-level positive atoms under `And` count (`collect_pre`, 171-177). `Not`, `Or`, `Forall`, `Exists`, `Eq`, numeric `Comp` are all ignored (treated as "not guaranteed").
- **Numeric effects.** VERIFIED. Ignored (`_ => {}` at line 198; `Effect::Num` in `types.rs:116`).
- **Initial state** (`instantiate`). VERIFIED. If any single parameter binding has more than one member true initially, the **whole candidate** is discarded (`return None`, lines 363-365), not just that instance. Instances with zero true facts are kept (at-most-one still holds). Groups of size < 2 are dropped (366).
- **What is not looked at.** VERIFIED by reading `ActionEffects::of` (157-168) and `Domain` (`types.rs:189-215`): `domain.durative_actions`, `domain.monitors` (the shared PDDL3 monitor block), `domain.derived`, and timed initial literals are never consulted. Compiled `(NOT ...)` facts are excluded from all groups (`parse_fact` line 85-87).

Soundness side notes (INFERRED, not the question asked, but they bear on any rewrite):
- `tresolve.rs:185` calls `synthesize(domain, &task)` with the *original* temporal domain while the task was grounded from `c.domain` (line 159). If the original domain's `actions` list is empty (durative only), every candidate is trivially "balanced" and only the init check filters. Groups there feed partitioning only, so the exposure is guidance quality, not plan validity.
- Parameter aliasing: an action with adds `P(?x,..)` and `P(?y,..)` each balanced by its own delete passes the syntactic too-heavy test; if the grounder permits `?x = ?y` and the two balancing deletes coincide, the weight can rise. Helmert's heaviness test exists for exactly this family (paper section 5.2, the "at two locations" example; FD `_operator_too_heavy` with `ensure_inequality`, `invariants.py:346-366`). I did not check whether ferroplan's grounder binds two same-typed parameters to one object.

## Q2. Differences from Helmert 2009 / Fast Downward

| # | Helmert / FD | ferroplan | Enlarges groups on the named domains? |
|---|---|---|---|
| 1 | Initial candidates have **at most one** counted variable, so zero is included: paper section 5.1 ("at most one counted variable and exactly one atom"; candidate (3) `forall x,l at(x,l)`); FD `get_initial_invariants` yields the all-parameters part first (`invariant_finder.py:83-92`). VERIFIED | Exactly one counted position always (`invariants.rs:61-62, 129-147`). VERIFIED | **Yes, decisively, on openstacks (strips and ADL)**: order status and product status. Also barman `{shaked(s), unshaked(s)}`-type pairs, and any domain with unary state flags per object. No change on scanalyzer or parking (hand analysis, Q5). INFERRED |
| 2 | Seeds over modifiable fluent predicates only; no minimum fact count; nullary included (`get_fluents`). VERIFIED | Skips nullary and predicates with < 2 facts (54-59). VERIFIED | Small. Matters once #1 lands (a zero-counted seed has one fact per binding). INFERRED |
| 3 | Init check is **per instance**: an overcrowded instance is dropped, other instances of the same invariant survive (`useful_groups`, `invariant_finder.py:116-142`). VERIFIED | One overcrowded binding kills the whole candidate (363-365). VERIFIED | Plausibly on domains where some objects start in two states (multi-capacity containers, spider piles); not on openstacks/scanalyzer/parking. INFERRED |
| 4 | Conditional and universally quantified effects are analysed: effect conditions join the entailment / satisfiability tests (paper 5.2; `invariants.py:346-366, 381-445`). VERIFIED | Any predicate under `when`/`forall` is unusable (226-228). VERIFIED | **Spider** (`ipc-2018 spider` domain has `when` in deal-card, move-to-card, move-to-tableau: VERIFIED by grep) and other ADL domains. openstacks-ADL has no conditional effects (VERIFIED from its domain file), so it is unaffected by this item. |
| 5 | Too-heavy and balance tests work under unification of operator parameters, using inequality preconditions and negative literals (`ensure_inequality`, `ensure_conjunction_sat`). VERIFIED | Syntactic term equality only. VERIFIED | Not a group-size issue; a soundness-margin issue (see Q1 note). |
| 6 | Same predicate may appear twice in an invariant (paper 5.2 remark, "implementation does support them"). VERIFIED | One member per predicate. VERIFIED | Negligible; Helmert calls these "not very useful". |
| 7 | Limits: candidate cap and time cap as options (`invariant_generation_max_candidates`, `_max_time`; defaults 100000 and 300 s from memory, INFERRED). Breadth-first queue with a seen set. | 600 checks per seed, depth-first, no seen set, no clock. VERIFIED | No effect on these domains (tiny predicate sets). |
| 8 | Derived predicates excluded by construction (seeds are effect predicates). VERIFIED | Derived rules are compiled away before grounding (`types.rs:200-204`), so mostly moot. | None. |
| 9 | Groups with no initially-true atom are not instantiated (FD instantiates from init atoms). VERIFIED | Kept if at most one true (359-368). VERIFIED | ferroplan is *more* generous here; sound for monotonic invariants. |
| 10 | Cover: remove covered atoms from remaining groups, keep remainders of size >= 2 (paper Fig. 17; FD `GroupCoverQueue.pop`, `fact_groups.py:52-59`). VERIFIED | Overlapping group discarded whole (see Q3). VERIFIED | See Q3. |

## Q3. How the cover is chosen

`vars.rs:44-79` (`Variables::from_groups`). VERIFIED.

- Groups of size >= 2 sorted by size descending, ties by first fact id (line 46).
- A group is taken only if **none** of its facts is already covered; otherwise it is skipped entirely (lines 50-52). It is not trimmed.
- Every uncovered fact becomes its own one-fact variable (61-65).
- Every variable has an extra `none` value (`size` = facts + 1, lines 90-97), including one-fact variables (so they are binary) and including groups that are in fact exactly-one.
- Compiled `(NOT p)` facts are ordinary uncovered facts, so `p` and `(NOT p)` become **two separate binary variables** (`ground.rs:2452-2461` creates them; `invariants.rs:85-87` hides them from synthesis). VERIFIED.
- The same selection is duplicated in the receipt printer `api.rs:831-850` (without the tie-break).

Is there a selection-only win?
- **Trimming instead of skipping** (Fig. 17) is a strict improvement and about ten lines. INFERRED impact: it matters when the first-picked group cuts across a family. Blocksworld is the clean example: if the hand group `{handempty, holding(*)}` sorts first on the tie-break, every block-support group `{on(x,*), ontable(x), holding(x)}` overlaps it at `holding(x)` and is discarded whole, leaving one multi-valued variable; with trimming they survive as `{on(x,*), ontable(x)}`. All three group families there have size n+1, so the outcome today depends on fact numbering.
- On **openstacks it cannot help**: by hand (Q5) synthesis emits a single group, so there is nothing to select among. On scanalyzer and parking the current rule already lands on the FD cover (Q5). So roadmap V.0(a), "a greedy maximum-coverage selection over its groups", is not where the openstacks number moves.
- **Pairing `p` with `(NOT p)`** is a selection-layer win independent of synthesis: one variable instead of two, with no `none`. Caveat VERIFIED at `ground.rs:2483-2488`: an op that both adds and deletes `p` can leave `p` and `(NOT p)` both true ("add-wins"), so the pairing must be skipped for any `p` touched that way.

## Q4. Other mutex knowledge the cover ignores

- **h2 / pairwise mutexes: none exist.** VERIFIED by grep over `crates/ferroplan/src` for `h2`, `h^2`, `mutex`: every hit is either the invariant groups being consumed (`sat.rs:345-352` turns groups into pairwise clauses, `partition.rs`, `selection.rs`, `pddl3.rs`, `resource.rs`) or temporal epsilon-separation of "mutex happenings" (`temporal.rs:5144+`, `tresolve.rs:24`), which is about concurrent actions, not fact mutexes.
- **Complementary facts** `(NOT p)`: exactly-one pairs known to the grounder, unused (Q3). VERIFIED.
- **`resource.rs`** detects count chains *from* the groups (line 48); it adds no new mutexes. VERIFIED.
- **`orbits.rs`**: called beside `synthesize` in `planner.rs:190-192`; I found no mutex output from it (grep for `mutex` in the file returns nothing). VERIFIED by grep only; I did not read its 1631 lines.
- **Typing-derived exactly-one facts**: nothing of the kind found. INFERRED from the grep.
- **Exactly-one knowledge**: `vars.rs:12-14` states outright that the synthesis "does not try" to prove exactly-one. VERIFIED.

## Q5. Hand analysis (reasoning, not measurement)

### openstacks, STRIPS (`/Volumes/Data/Projects/ferroplan/benchmarks/ipc/costs/openstacks08/p01-domain.pddl`)

Predicates: `includes/2`, `next-count/2` (static), `waiting/1`, `started/1`, `shipped/1`, `made/1`, `not-made/1`, `stacks-avail/1`. Actions `make-product-pN` and `ship-order-oN` are per-instance with constants.

What this code does, seed by seed (all INFERRED from the lines cited in Q1):
- `stacks-avail`, counted: nparams 0. Every action that adds `stacks-avail(x)` deletes a required `stacks-avail(y)`. Balanced; one true initially. **Group `{stacks-avail(n0..nk)}`.**
- `waiting`, counted: never added, so balanced; all orders waiting initially, so rejected at init.
- `started`, counted: `start-order` unbalanced; refinement offers `waiting(*)` (then init-rejected) or `stacks-avail(*)` (too heavy: two adds, empty binding).
- `shipped`, counted: grows to `{shipped(*), started(*), waiting(*)}` over all orders; init-rejected.
- `made`, counted: grows to `{made(*), not-made(*)}` over all products; init-rejected.
- `not-made`, counted: init-rejected.

Result: **one group**. That is the "1 multi-valued variable of 155" receipt (roadmap-0.31.md:706), reproduced from the code alone.

What Helmert finds in addition, via zero-counted seeds:
- `forall o: shipped(o)` is unbalanced in `ship-order-oN` (adds `shipped(oN)`, deletes required `started(oN)`), refined to `{shipped(o), started(o)}`, then `start-order` adds `started(?o)` deleting required `waiting(?o)`, giving `{waiting(o), started(o), shipped(o)}` per order.
- `forall p: made(p)` refined by `make-product-pN` to `{made(p), not-made(p)}` per product.

The existing `propose`/`build_member` already do exactly these steps once given the seed: `build_member` accepts a member with zero counted positions (`counted > 1` is the only rejection, line 291), and `term_eq` matches `Const`-`Const`, so the per-instance constant actions are fine. INFERRED.

Expected cover after the seed fix on p01 (5 orders, 5 products, 6 counts): 11 variables, all multi-valued (1 x 6, 5 x 3, 5 x 2), no singletons among fluent facts.

### openstacks, ADL (`.ipc-corpus/ipc-2008/domains/openstacks-sequential-optimal-adl/domain.pddl`)

No `not-made`; `make-product` has precondition `(not (made ?p))` and effect `(made ?p)`; quantified `forall/imply` preconditions; no conditional effects. Today: only `stacks-avail`. With the seed fix: order variables as above (the `forall` preconditions are ignored, which costs nothing here). `made(p)` stays binary under Helmert too; in ferroplan it is currently *two* variables, `(made p)` and `(NOT (made p))`, unless paired. INFERRED.

### scanalyzer (`ipc/costs/scanalyzer08/domain.pddl`)

Only fluents: `on(car, segment)`, `analyzed(car)`. Both one-counted seeds on `on` are balanced by the rotate/analyze cycles, so today's code already emits `{on(c,*)}` per car and `{on(*,s)}` per segment. Every per-segment group intersects every per-car group, so whichever family wins the first tie-break is taken whole and the other dropped, which is the same cover FD produces. `analyzed(c)` is binary under Helmert as well (adding `on(c,*)` to it makes analyze too heavy). INFERRED.

So **scanalyzer's cover should already be full** (one variable per car, domain = segments). The 0.31 text says scanalyzer patterns had sizes 1-2 and "no candidate improves"; that is consistent with a good cover and a climb that fails for other reasons (sampling, the improvement threshold, goal variables `analyzed(c)` being binary). The 0.32 roadmap's "openstacks / scanalyzer shape (1 variable of 155)" appears to transfer the openstacks number onto scanalyzer.

### barman, parking (same corpus dir)

- parking: `{at-curb-num(c,*), behind-car(c,*)}` per car, `{curb-clear(k), at-curb-num(*,k)}` per curb, `{car-clear(c), behind-car(*,c)}` per car are all reachable with one-counted seeds. Greedy takes the per-car location family; the rest reduce to singletons under either selection rule. Matches FD. INFERRED.
- barman: hand, container-location and shaker-level groups are reachable today; `{shaked(s), unshaked(s)}` needs the zero-counted seed but its balance is broken by `pour-shot-to-clean-shaker` adding `unshaked` unless further refined, so the gain is uncertain. The 0.31 receipt (patterns [13,12] after 45 steps) already shows a workable cover there. INFERRED.

### A caution about expectations

Even with a full cover, openstacks is a domain where only `open-new-stack` has cost, so small PDBs see little. A correct cover is necessary for iPDB there; it may not be sufficient to reach the band. INFERRED from the domain file and general knowledge of the domain, not from this repo.

---

## Ranked candidate fixes

1. **Add the zero-counted seed.**
   - What: in `synthesize`, for every predicate (any arity, including nullary, and without the `< 2 facts` filter) also seed a candidate where every position is a parameter (`nparams = arity`). Restrict seeds to predicates that occur in some add effect.
   - Where: `invariants.rs:52-69` and `seed_candidate` (129-147).
   - Size: 15-25 lines plus two fixtures (openstacks order status; a door open/closed pair). Half a day.
   - Helps: openstacks strips and ADL (all variants on every board), any domain with per-object unary state flags; possibly barman.
   - Confidence: high that the groups appear (hand simulation reproduces today's receipt and the refinement path is already there); medium-low that iPDB then reaches its band on openstacks.

2. **Trim overlapping groups instead of skipping them (Helmert Fig. 17).**
   - What: after taking the largest group, remove its facts from every remaining group, drop remainders below size 2, re-pick the largest.
   - Where: `vars.rs:44-65`; mirror in `api.rs:831-850` or have the receipt call `Variables::from_groups`.
   - Size: 20-30 lines, one fixture. Half a day.
   - Helps: blocksworld-shaped domains where group families tie on size; removes dependence on fact numbering. No change on openstacks, scanalyzer, parking.
   - Confidence: high it is never worse (trimmed subsets of sound groups are sound); medium on how many board cells it changes.

3. **Pair `p` with its compiled `(NOT p)` as one exactly-one variable.**
   - What: build two-fact groups from the grounder's `neg_fact` map for every `p` not already in a larger group, skipping any `p` that some op both adds and deletes; no `none` value for these.
   - Where: needs the map exposed from `ground.rs:2452-2461` (or re-derived from fact names) and consumed in `vars.rs::from_groups`.
   - Size: 40-60 lines. One day.
   - Helps: every negative-precondition domain (openstacks-ADL `made`, spider, ADL boards); halves the binary-variable count there.
   - Confidence: medium. Sound given the add-and-delete exclusion; the benefit is fewer, tighter variables rather than larger ones.

4. **Per-instance init check.**
   - What: in `instantiate`, drop only the overcrowded binding, not the candidate.
   - Where: `invariants.rs:357-370` (replace `return None` with `continue`).
   - Size: 3 lines plus a fixture. An hour.
   - Helps: domains where a few objects start "in two places". None of the five named domains by hand.
   - Confidence: high on soundness (each instance is its own invariant, as in FD `useful_groups`); low on board impact.

5. **Drop `none` where exactly-one is provable.**
   - What: mark a group exactly-one when it has exactly one true fact initially and every action deleting a member also adds a member with the same binding; give such variables no `none` value.
   - Where: a second verdict in `invariants.rs::first_problem`, a flag carried into `vars.rs` (`size`, `none`, `value`), and `pdb.rs` wherever `none` is assumed.
   - Size: 80-120 lines. Two days.
   - Helps: PDB size under the 2^16 pattern cap everywhere (3^k instead of 4^k on openstacks orders).
   - Confidence: medium; touches the PDB indexing, so more fixture work.

6. **Analyse conditional effects instead of rejecting.**
   - What: treat a `when` effect's condition as extra precondition for its own adds/deletes, with Helmert's entailment test; keep rejecting `forall` effects at first.
   - Where: `invariants.rs::collect_eff` and `first_problem`.
   - Size: 150-250 lines. Three to five days, with soundness fixtures.
   - Helps: spider and other conditional-effect domains.
   - Confidence: low-medium; this is the part of the paper with the most subtlety, and red-black already excludes cond-touched variables (`redblack.rs` pass 1).

Suggested order for V.0: 1, 2 and 4 together (one small change set, measured by the existing `FF_VARS_DEBUG` receipt), then 3, then decide on 5 and 6 from the receipt.

## Where the code contradicts the roadmap's framing

- `vars.rs:7-9` and roadmap-0.31 line 65 say the groups are "exactly what a SAS+ translation would give". They are not: the zero-counted candidate family is absent.
- roadmap-0.32 V.0(b) expects the gap to be "the Helmert 2009 refinements the 0.8 build stopped short of". Refinement is implemented and close to the paper; the gap is in the **initial candidates**, plus the cover's skip-instead-of-trim.
- roadmap-0.32 V.0(a) proposes a better selection over existing groups; on openstacks there is one group, so selection cannot move it.
- "openstacks / scanalyzer shape (1 variable of 155)": the figure is openstacks'; by hand scanalyzer already has a per-car cover, so its iPDB loss is probably not a cover problem and may not respond to Lane V at all.
- `docs/invariants-measurement.md` reports "coverage" as the union of all groups (blocks 100%), not the disjoint cover; those numbers overstate what `vars.rs` delivers.
