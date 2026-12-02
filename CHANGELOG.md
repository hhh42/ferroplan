# Changelog

All notable changes to this project are documented here.

## [Unreleased]

## [0.31.0] - 2026-12-02 — The rungs side by side, and BFWS the winners' way

0.30.0 left the row estimators disagreeing in sign and a ladder nobody had
measured rung by rung. This cycle built that instrument first — every
rung alone with the whole wall, on 936 cells — and it closed the lane the
cycle was named for: the banked ladder already sits at 94 % of its own
rungs' ceiling (662 of an oracle's 706), and a learned slice table reads
−8 held out. What the matrix opened instead is what shipped: the cells
between the ladder and the oracle are reachable only by running rungs
side by side, and a second signal in the LAMA slot and the driver. Two
lanes changed the default; four were recorded negative by their own
bands and stay opt-in.

### Measured

**67% coverage across 32 IPC boards** (5,698/8,444), **685 certified
optima** -- 8,444 of 8,444 instances banked on the fixed engine
(`ff 0.31.0 [41fdc5f16d38]`, 2026-11-16 to 11-29, across one reboot and
one hung run), then 122 rows re-opened by the re-check (107 cells 0.30.0
solved, 6 slow-box, 1 unpriced, 8 still owed) and all 122 re-measured.
Full record:
[`STANDINGS.md`](https://github.com/hhh42/ferroplan/blob/main/STANDINGS.md),
[`docs/roadmap-0.31.md`](https://github.com/hhh42/ferroplan/blob/main/docs/roadmap-0.31.md).

**Rows, against 0.30.0:**

| estimator | 0.30.0 | 0.31.0 | delta | 95 % CI |
|---|---:|---:|---:|---|
| first attempt | 5,404 | 5,421 | +17 | [−25, +59] |
| equal-N | 5,505 | 5,475 | −30 | [−74, +15] |
| per-run | 5,473.1 | 5,535.7 | +62.5 | [+27, +96] |
| clean-only | 196.3 | 240.7 | +44.3 | [+27, +62] |
| banked -- what the boards show | 5,568 | 5,698 | +130 | [+98, +163] |

**The estimators disagree in sign; no row delta is claimed.** The boards
show +130, and the first attempt alone +17 with a band across zero. Two
things sit under that, both on the record. First, the cut was swept
twice: the first sweep (engine 9df84587d93c, 2026-11-07 to 11-16) read
**+198 first attempt [+159, +238]** with every estimator agreeing, and
then two of its rows came back as plans VAL rejects (see Fixed). The
fix re-sweep is the published read; the pre-fix stage is kept in
`benchmarks/air31-9df8/`. Second, the box moved between the two sweeps:
the frozen canary's daily minimum sat at 0.505 s every day from 11-04 to
11-24 and read 0.55–0.76 s after, on a quantised ladder, and only 13 %
of the re-sweep's runs were clean against 24 % of 0.30.0's. A
back-to-back A/B of the pre-fix and fixed engines on 59 lost cells and
60 controls reads the fix's speed cost at a median ratio of **1.004**
(IQR 0.996–1.124, 100 both-solved pairs): the fix costs nothing
measurable, and what the two sweeps disagree by is the box.

Where the boards moved: the six multi-core boards **+58** (ipc2014-mco
t2 / t4 / t8 +7 / +21 / +15, ipc7-mco −1 / +10 / +6), the classical
satisficing boards **+61** (ipc5-prop +17, ipc2018-sat +15, ipc2014-agile
+13, ipc2014-sat +11, ipc67-results +5), complex preferences **+16**,
2014 temporal +5. Down: ipc2023-sat −4, ipc2023-agile −4 and its 300 s
twin −3 (the same cells on each: ricochet-robots 6 / 9 / 10, slitherlink
10, recharging-robots 3), and four opt boards.

Cells both engines banked: **210 gained, 80 lost** after the re-check
(`benchmarks/probes-0.31/cut31/lost-final.rows` names every one). The
losses repeat the two subset reads: workers grinding side by side past
the memory one did alone (woodworking 15 / 16, child-snack 6 / 7,
no-mystery 15 / 16, openstacks 12–14 / 19 / 20 on the mco boards), the
cells Lane B's record gave owners (termes 5, thoughtful 9, sokoban 20,
pipesworld 28 / 45, the 2023 five), and opt cells at the budget edge.

**Proofs, the third measure: −9.** 685 certified optima against 694:
seq-opt 2008-11 −5 (barman 7 / 8, openstacks 12 / 15 / 16), 2018 −2,
2026 numeric-opt −1, 2023 numeric-opt −1, the rest level. The default
optimal A* is 0.30.0's (Lane C.1 is a hatch); the only change on its
path is the complement fix, which the A/B prices at nothing, so these
read as cells at the wall on a loud box -- not claimed either way.

**Points, the second measure: not moved.** Lane E's probe was recorded
negative and the default branch-and-bound is unchanged; IPC quality
against SGPlan5 reads 95.8 / 62.8 / 58.9 (simple / qualitative /
complex) over SGPlan5's 114.7 / 91.8 / 100.3, against 0.30.0's 96.4 /
62.4 / 54.1 -- complex up with its 16 new rows.

### The slice table — out, and what the matrix found

The cycle's headline lane was a ladder that learns its slices (Fast
Downward Stone Soup's allocator over a per-rung matrix). The matrix ran
36.7 h — 1,008 cells × 5 rungs, 936 carrying every rung — and the table
it learned reads **505 held out against 513, −8**: the kill clause, the
hand-set fractions stay (`FF_LADDER_TABLE` loads a table, opt-in). The
finding is in the rows, not the table: one rung with the whole wall
solves 266 / 362 / 547 / 503 / 555 (EHC / novelty-light / LAMA / driver /
best-first), the banked ladder **662**, any rung inside the wall **706**.
The fastest rung varies within 72 of the 78 domain variants, so nothing
keyed on the domain generalises — a 48-feature rung predictor reads 536
leave-one-family-out, under the best constant rung — and every "give
rung X more of the wall" lane is priced at zero by measurement. The 44
cells between the ladder and the oracle are what the portfolio below was
built to reach.

### Changed

- **`--threads N ≥ 2` runs the ladder's rungs side by side** (0.31
  Lane A′, `parallel.rs`): the ladder as one worker exactly as it runs
  alone, and N−1 of its rungs beside it with the whole wall each —
  novelty-first LAMA, the driver with R refresh and forgetting, EHC,
  best-first, novelty-light, the front end, plain LAMA, in the order of
  their marginal cover on the Phase 0.5 matrix (the ladder 662 of 936
  cells; with novelty-first LAMA beside it 712, plus the refreshing
  driver 747, plus EHC 750; the eight rungs' oracle 759). The first plan
  wins and the rest are cancelled through the per-call budget's flag.
  Measured on the six mco boards' 1,680 cells against the banked 0.30.0
  rows (`probes-0.31/par/par-mco-read.txt`): **+79 net** (100 gained, 21
  lost; ipc2014-mco t2 / t4 / t8 +12 / +25 / +18, ipc7-mco +5 / +12 / +7),
  led by transport 55 and parking 22; the arm is the Lane B ladder plus
  the portfolio, so the two are not separated there. Its prices: plans
  are longer (length sums +8 % on the cells both solve — the first plan
  wins, often a driver's) and the median solve slower (3.9 s against
  2.6 s), and the losses are workers grinding side by side past the
  memory one did alone (woodworking 15/16, child-snack 6/7, 4–6 GiB) or
  the budget edge. Timing-dependent by construction, so it is scoped to
  what was measured: only an EXPLICIT thread count of two or more
  (`--threads N`, `Options::threads`) arms it — auto threads (`0`, the
  library's and the CLI's default) keep the batch-split ladder and its
  identical-plans-at-any-worker-count contract, as does every `Session`
  think. A spent wall is refused on entry. `FF_PARALLEL_RUNGS=0` is the
  hatch; `FF_PARALLEL_RUNGS=1` arms it under auto threads. The notes say
  it ran and which member won.

- **The ladder runs BFWS the winners' way by default** (0.31 Lane B): its
  LAMA slot is novelty-first LAMA — BFWS(f6)'s key, novelty relative to
  the ⟨landmark count, parent-h⟩ partition ahead of the weighted
  ⟨h_FF, lm⟩ key — and its driver recomputes R on every goal-count
  improvement and forgets its novelty tables there (Lipovetzky & Geffner
  2017; Scorpion Maidu 2023). Measured as one subset sweep of the six
  satisficing boards' 1,970 cells against the banked 0.30.0 rows,
  `probes-0.31/laneb/laneb-ladder.log`: **+54 net** (76 gained, 22 lost;
  ipc5-prop +20, ipc2018-sat +19, ipc2014-agile +9, ipc2014-sat +7,
  ipc67-results +3, ipc2023-sat −4), the gains led by parking 15,
  caldera and caldera-split 11, data-network 6, rovers / storage /
  pathways / trucks; the median on the 1,412 cells both solve 5.1 s
  against 4.6 s, plan lengths level. The 22 lost cells are named in the
  roadmap: eight sit at the baseline's budget edge; the solo receipts
  give the rest one owner each — novelty-first LAMA grinds woodworking
  15/16 and termes 5 to the wall where plain LAMA solves them in 2–18 s,
  the refreshing driver reaches the wall on thoughtful 9, sokoban 20 and
  pipesworld 28/45 where the plain driver solves them in 17–33 s, and
  child-snack 7 solves under every arm solo (a packed-box loss). Hatches
  back to 0.30: `FF_LAMA_NOV=0`,
  `FF_NOV_REFRESH=0`, `FF_NOV_FORGET=0`; the plain driver stays reachable
  as `FF_RUNG_ONLY=driver`.

### Added

- **Pattern databases under saturated cost partitioning, opt-in**
  (`FF_OPT_PDB=ipdb`; 0.31 Lane C.1, `pdb.rs`): iPDB hill-climbing (Haslum
  et al. 2007) from one singleton pattern per goal variable over the
  mutex-group variable cover, each step growing the pattern whose
  extension raises h on the most sampled states; the patterns combined
  by saturated cost partitioning (Seipp & Helmert 2018) in several orders,
  kept only when an order raises the max on a sample (Seipp, Keller &
  Helmert 2020), max()ed with LM-cut in the optimal A*. `FF_OPT_PDB=1`
  keeps the single goal pattern. The build is bounded by a per-pattern
  cap (`FF_OPT_PDB_CAP`, 2^16), a collection cap (`FF_OPT_PDB_TOTAL`,
  2^22) and a quarter of the remaining wall, and the notes carry its
  receipt. Two fixes to the projection on the way: it now sees the shared
  monitor block's conditional effects (`cond_effs`, not `cond`), and its
  edges carry the op, costed exactly in f64. Solo: elevator-opt 12 proven
  in 0.36 s against 1.49 s, sokoban-opt 15 in 29 s against 48 s. Measured
  on the four classical proof boards' 1,186 cells against the banked
  0.30.0 rows (roadmap Lane C.1; 16 cells owed when the box rebooted):
  **+14 net** (23 gained, 9 lost; 2008-11 +12, 2018 +2, 2014 and 2023
  level) against a declared band of +40–80, the gains woodworking,
  elevator and sokoban, the losses the budget edge plus scanalyzer and
  parking; the build's median 0.95 s but its top decile at the 15 s
  quarter-wall cap. A recorded negative at the band: the hatch stays
  opt-in and the default optimal A* is byte-identical to 0.30.0.
- **A red-black heuristic, opt-in** (`FF_RB=1` in LAMA's evaluation,
  `FF_RUNG_ONLY=rb` as a greedy rung; 0.31 Lane D, `redblack.rs`): h^FF's
  relaxed plan repaired in layer order with real semantics for a
  "black" set of invertible variables whose causal graph is acyclic —
  every unmet black precondition and goal gets the shortest path in its
  domain transition graph (Katz, Hoffmann & Domshlak 2013; Domshlak,
  Hoffmann & Katz 2015; Mercury, IPC 2014). Painting by prevail count,
  capped at `FF_RB_MAX_BLACK` (8); numeric fluents are never black, so
  the consumption charge stays where it is. Read on the matrix sample:
  367 of 936 cells against LAMA's 547, no cell the eight rungs miss, at
  the same wall per solve — so it stays a hatch, not a rung.
- **Restarting weighted A* over the compiled preference task, opt-in**
  (`FF_PREF_RWA=1`, or a schedule `FF_PREF_RWA=5,3,2,1.5,1`; 0.31 Lane E's
  probe, `pddl3.rs`): the branch-and-bound's default sweep returns on its
  first improving plan and the next sweep restarts from the root one step
  lower on the weight schedule (Richter, Thayer & Ruml 2010) — where the
  loop today drains the stale open list after an improvement and re-arms
  its stall ladder at the default weight. The stall ladder and the final
  escalation are untouched; unset, `0` or empty is byte-identical. Both
  loops now narrate each sweep under `FF_RES_DEBUG` (`[bnb/…]`: ordering,
  weight, bound, outcome, evals, budget spent). Measured on the ten worst
  IPC-5 preference cells (roadmap Lane E): one of ten moved, nine level,
  with and without the pre-optimizer polish — the branch-and-bound never
  gets the wall on those cells (grounding and the polish spend it) and
  returns the hard-goal plan's metric when it does; a recorded negative,
  the hatch stays opt-in.
- **The optimal path's notes carry an orbit receipt** (`orbits: N
  orbit(s), members [...], group ~10^k` or `orbits: none`; 0.31 C.s): what
  symmetry the optimal A* dedup'd under, countable from the rows — it was
  narrated only under `FF_ORBIT_DEBUG` before. Counted over the 1,097
  banked-unsolved optimal cells (roadmap C.s): 873 carry no usable object
  symmetry, 107 a group under a thousand, 30 a group of a thousand or
  more (child-snack 16, caldera-split 8), 87 did not ground inside the
  3 s probe — the orbit search already runs on the cells that have one,
  so the symmetry lane stays closed this cycle.

### Fixed

- **A delete and an add of one fact leave it true, and its `(not p)`
  complement false.** The negative-precondition compile mirrored
  Metric-FF's blind toggles, so an action that both adds and deletes `p`
  left `p` and `(not p)` true together; tidybot 12 on ipc7-mco t4 / t8
  came back from the novelty rungs as a 58-step plan VAL rejects (the
  first cut31 sweep's two val-false rows; 0.30.0 had none). Same-scope
  pairs are resolved in the grounder, an operator's effect against a
  firing conditional one in `PackedTask::apply`. This is PDDL's
  add-wins semantics and drops Metric-FF fidelity on purpose (the
  `adl.rs` pin is now `complement_fact_semantics_are_pddl_add_wins`;
  fixture `tests/add_del_complement.rs`).
- **The grounder's wall holds** through the MCV path's survivor sort,
  the post-trip splice and the monitor block's DNF: folding 5 257 s →
  74–80 s under a 60 s wall, organic-synthesis 6 1,362 s → 109 s,
  storage-complex 19 past 240 s → 79 s. What is left is a grounding far
  past the box's memory -- 0.32's.
- Harness: `crucible compare`'s estimators no longer count a
  VAL-rejected plan as a solve, and `promote-air31.sh` takes the cycle's
  own crucible and tells a parity check that did not run from a
  mismatch.

### The instrument (Phase 0)

- **One rung, the whole wall** (`FF_RUNG_ONLY=<rung>`, `crucible sweep
  --env K=V --name <subset>`): the engine runs a single rung and returns
  its verdict, never the next rung's; the env is part of a board's
  identity, so a rung's rows land on their own board row and the real
  board is never touched. A candidate rung is now judged in 2–10 h on the
  sample by its unique solves, not in a 36 h sweep.
- **The canary can be pinned to a fixed binary** (`[referee]
  canary_engine`), so the box's per-width line carries across engines
  instead of being re-learned by each. One inconsistency found at the
  cut and owed: the pin labels its history by content hash, the engine
  rows by raw blake3, so a pin does not find its own history without
  help.
- **The hold, by day**: while the operator is at the keyboard a solo row
  the predecessor failed waits instead of being demoted to an E-core and
  re-run; it lifts the moment the box idles (`hold_failed_by_day = false`
  restores 0.30).
- Classic text mode (`ff` without `--json`) arms the wall at entry, before
  grounding and the partition-first attempt (owed from 0.30).
- The grounder's bytes-per-op receipt (`FF_GROUND_DEBUG=1`): caldera 3–6
  ground at 0.6–1.0 MB resident per op against 6.4 KB on the one cheap
  cell; the wall it did not hold there is fixed (see Fixed).

### Owed to 0.32

The grounder: the fat per-op field (a heap profile of caldera 3 first)
and groundings far past the box's memory. The portfolio's memory — workers side by
side past the line one worker holds alone. The five ipc2023 cells
novelty-first LAMA and the refreshing driver lose. One hash scheme for
the canary pin and the engine rows; a canary that drifts on a quantised
ladder (0.505 s → 0.55–0.76 s from 11-25); a sweep that exits when its
log write fails instead of spinning. The optimal half: iPDB under SCP
came in at +14 against a band of +40–80, with its build at the
quarter-wall cap in the top decile. The preference candidate generator,
still.

## [0.30.0] - 2026-10-29 — Memory, and two defects the rung exposed

0.29.0 moved rows and points together and left two things on the record:
the memory-capped tail of the classical boards (45 cells mem-capped, most
of them the LAMA and novelty rungs' node stores) and a pathways probe
whose six unsolved cells partition mode solved in seconds. This cycle
declared the same two measures before any lane ran — rows by the
first-attempt estimator against 0.29.0, points by the IPC quality score
on the preference boards — and a third, memory, read as `max_rss` on the
same rows. Six lanes ran; three were recorded negative by their own kill
clauses, and one of those found two defects in partition mode on the way
out.

### Measured

**66% coverage across 32 IPC boards** (5,568/8,444), **694 certified
optima** -- 8,444 of 8,444 instances banked in ten passes, then 21 rows
re-opened by the re-check and re-measured (all banked). Full record:
[`STANDINGS.md`](https://github.com/hhh42/ferroplan/blob/main/STANDINGS.md),
[`docs/roadmap-0.30.md`](https://github.com/hhh42/ferroplan/blob/main/docs/roadmap-0.30.md).

**Rows, against 0.29.0, on the estimator declared before the sweep:**

| estimator | 0.29.0 | 0.30.0 | delta | 95 % CI |
|---|---:|---:|---:|---|
| **first attempt** (the claim) | 5,476 | 5,404 | **-72** | [-98, -48] |
| equal-N | 5,528 | 5,459 | -69 | [-94, -45] |
| per-run | 5,495.8 | 5,473.1 | -22.7 | [-39, -7] |
| clean-only | 546.3 | 544.7 | -1.7 | [-8, +4] |
| banked -- what the boards show | 5,555 | 5,568 | +13 | [+3, +24] |

**The estimators disagree in sign, so no delta is claimed.** The declared
estimator reads -72 and it is recorded as read. The sweep ran on a
heat-soaked fanless Air: 24 % of 0.30.0's runs were clean against 34 % of
0.29.0's, and on clean runs alone the two engines are level (-1.7
[-8, +4]); the boards' banked figure moves +13. Cells both engines banked:
**21 gained, 8 lost** -- caldera-sat i4, parking-agile i10, counters i12
and markettrader i5 (2023 numeric), elevator-temporal i12, tetris
multi-core i15, storage-complex-pref i16 / i18; ten more cells the first
read lost solved again on the re-check. One defect the first cut read found
is fixed before this sweep: novelty-light now keeps its states in a flat
arena (88 bytes a node against 229), so a tripped light rung no longer
leaves LAMA gigabytes of freed-but-resident nodes (woodworking i15 / i16,
lost on five boards, solve again at 13-16 s).

**Memory, the third measure (Lane 5, the lazy frontier).** The LAMA and
novelty rungs' open lists held a full state per entry; they now hold a
key, a parent and an operator, and regenerate the state on pop (128-bit
keys: 64-bit FxHash collided on rovers' quantised fluents). On the
180-cell memory subset: mem-cap verdicts 45 → 24, mean RSS down 20–50 %;
rows −1 [−6, +3] (child-snack i6 gained; caldera i3/i4 lost until the
memory wall learned not to refuse a rung entered above its line). A
memory win, rows flat — the engine change is kept.

**Points (Lane 1b, flat):** on the lane's read simple 97.3 → 97.3,
qualitative 64.6 → 64.3, complex 54.5 → 54.1; on the cut's boards 96.4 /
62.4 / 54.1 against SGPlan5's 115 / 92 / 100. The anytime polish
(the pass over the held preferences repeats from the plan it improved
while the share has wall left) buys nothing on the boards: the first
pass already prices every candidate the search can see. The candidate
search is the limit; it stays, pinned, for 0.31.

**Numeric (Lane 2b): +10 on the 2026 numeric board, −1 on 2023 numeric
(a 55 s coin), metric-time +0** — first +6 [−2, +14], banked +9 [+3, +15].
The consumption charge now prefers the achiever that does not overshoot
an equality goal; a "transfer" reading of a move-like effect cost −32 on
sugar / hydropower / markettrader and was withdrawn by bisection.

### The partition rung — out, and what it found

Under `--mode partition` the pathways propositional cells i17/i19/i21 and
their strips twins solve in 7–34 s; the classical ladder never reaches
them on any budget. A rung that tries the partition first on half the
wall gained those six on the propositional board and cost 26 first
attempts on the cells the ladder solves in the second half of its wall
(first-attempt −26 [−39, −15], banked −9 [−18, +0]) — the kill clause,
three board reads in a row. The rung stays in the engine opt-in
(`FF_PARTITION_RUNG=1`). The reads found two defects in partition mode,
both fixed and kept: **the merge cascade had no clock** — after its
budget expired, `resolve::solve` went on merging (99 merges at 0.7 s on
openstacks i30's hundred groups, to the process wall) — and **a ladder
entered after a bounded attempt judged its rungs against the whole wall**
(the 0.22 affordability gate read 49 % and skipped novelty-light, LAMA and
novelty the moment EHC's quarter was spent); it is now judged against the
wall it is handed.

### The instrument (Phase 0)

- The crucible's calibration gate waits for a clean line (foreign CPU
  under 25 %) before measuring the canary, stamps every canary reading
  with the foreign load beside it, and excludes stamped-foreign readings
  from the baseline — the 0.29 record's "thermal" verdicts on an idle
  night were calibration under a daytime indexer.
- `crucible engine` prints a content hash beside the blake3: a rebuild
  from the same source differs by 47 bytes of Mach-O `LC_UUID` and code
  signature, and the record now says when two engines are the same code.
- Folding is a grounding that never finishes (6.1 GB, 68 s past a 60 s
  wall), not a grounder defect; 0.29's probe used the wrong path. The
  grounding class (folding, caldera, organic-synthesis, storage-complex
  i19/i20, ~50 rows) is named for 0.31.

### Owed to 0.31

Classic text mode (`ff` without `--json`) runs its partition-first attempt
before the wall is armed; the boards and every probe use `--json`. A rung
that pays for itself must cost less than half the wall. The preference
candidate generator. The grounding class.

---

Older releases: [`CHANGELOG-ARCHIVE.md`](CHANGELOG-ARCHIVE.md) (32 earlier releases, 0.1.0–0.29.0).
