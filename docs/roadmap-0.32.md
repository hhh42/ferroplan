# ferroplan 0.32 roadmap — the groundwork: a grounder that keeps its wall, a variable layer, then the parked pools

Scoped 2026-11-14 (brought up to the published 0.31.0 on 2026-12-02), while the `cut31` sweep on `ff 0.31.0 [9df84587d93c]`
is still running (3,072 of 8,444 owed at the 11-13 relaunch, the third
after a reboot). The operator's brief, 11-13/14: *"Let's do the
groundwork, but let's do the new satisficing rungs, constraints, and
preferences after that too … thinker can be a sidetrack. We want to do
everything else first."* So this is a long cycle in two halves — the
groundwork the 0.31 record says every later lane stands on, then the
three pools 0.31 parked — ordered so the cut can be taken after any
lane lands. All 0.32 work lives on `engine-0.32` in its own worktree
(`/Volumes/Data/Projects/ferroplan-0.32`, created when Phase 0 opens);
every completed phase pushes to `main` as well as the branch
(`CLAUDE.md`).

The discipline is 0.31's, unchanged: fixtures first; a measured win or a
recorded negative; every claim through the crucible; the comparative
estimator declared before the sweep runs; a candidate rung judged on the
Phase 0.5 matrix by its **unique** solves before it is given a sweep;
sweeps at night, no cargo on the box while one runs; the hot-timeout
bank's one-sided bias stated beside every number read under it.

**Baseline for `compare`:** the banked, published 0.31.0 engine
`ff 0.31.0 [41fdc5f16d38]` (engine id 40; 5,698/8,444, 685 certified
optima, simple / qualitative / complex points 95.8 / 62.8 / 58.9). Never
a rebuild. The sweep this file was scoped under (`9df84587d93c`) became
the pre-fix read: it banked two plans VAL rejects, the defect was fixed
and the cut re-swept (`docs/roadmap-0.31.md`, THE CUT).

---

## The finding this cycle is built on

Four cuts: 0.28 +190, 0.29 +118, 0.30 flat, and 0.31 — whose lanes read
as one win and four negatives. The win: rungs run **side by side** under
an explicit `--threads N ≥ 2` (+79 net on the six mco boards, 100 gained
/ 21 lost), with the Lane B ladder (novelty-first LAMA, the refreshing
driver) as the default beneath it. The negatives: the slice table (−8
held out), iPDB under SCP (+14 net on four proof boards against a band
of +40–80), the red-black rung (0 unique solves against the eight), RWA*
on the preference optimizer (1 cell of 10).

Read together, the four negatives say the same thing from four sides —
**the next rows are not in the search loops; they are in what the loops
are handed:**

| 0.31 record | what it measured | what it names |
|---|---|---|
| Lane A matrix | the ladder at 662 of 936; the eight rungs' oracle 759; 0 cells the ladder solves that no rung does | the rung set, not its slices, is the ceiling |
| Lane C.1 | iPDB patterns stay singletons — "no candidate improves" after 0 steps; openstacks' cover has 1 multi-valued variable of 155 | the **variable cover** (`invariants.rs`), not the climb |
| Lane D | the propositional painting buys no row the ladder lacks | the paper's semantics need black **variables**, numeric ones included |
| Lane E | trucks-simple 14 grounds in 12.2 s of 60, the polish takes 12 more, the B&B gets 269 evaluations | the **grounder** and the wall's split, not the weight schedule |
| Phase 0.6 | caldera 0.58–1.01 MB resident per op; the grounder ran past the armed wall (folding 5 257 s under a 60 s limit; fixed in 0.31.0, 74–80 s — what is left is memory) | a fat field in `ground` |

And one finding about the instrument itself: a full cut sweep is 60+
hours of wall, the cut31 sweep has been killed three times by a reboot
(11-09, 11-10, 11-11) and sat dead ~30 h and ~48 h before anyone looked,
and a pinned canary cannot find its own history (content hash against
raw blake3). A cycle that is measured twice is paced by the measurement.

---

## The declared measures (pre-registered, before any lane runs)

1. **Rows**: first attempt against first attempt over the 8,444,
   `crucible compare --a <0.31.0 banked> --b <cut32 hash>`; equal-N
   beside it; banked coverage as the standing number, never as a delta;
   no delta claimed where the estimators disagree in sign.
2. **Proofs**: the certified-optimum count across the opt boards (685 on
   the published 0.31.0 standings; 694 on 0.30.0's) — Lane V is judged on it.
3. **Points**: the IPC quality score on the three preference boards,
   pairwise against SGPlan5's `; MetricValue` (never best-of-field: the
   MIPS-XXL headers, 0.31 Lane E's caution) — Lane P is judged on it.

Receipts that are not claims: Lane G's **seconds to the first
expansion** and **resident bytes per op** per cell; Lane V's **cover**
(variables, largest domain, facts left as singletons) and **build
seconds** per opt cell; Phase 0's **hours per cut sweep** and **hours
dead** (the instrument's own number).

---

## Phase 0 — the instrument, and what the cut owed (blocking)

0.1 **The cut31 record closed. DONE 2026-12-02:** 0.31.0 published
   (77c4af5 + 9bed4ff, tag `v0.31.0`), after a second full sweep on the
   fixed engine. No row delta claimed (banked +130 [+98, +163], first
   +17 [−25, +59], equal-N −30): the box slowed between the cut's two
   sweeps. The crates.io token dates from 2026-09-29: it is renewed
   before 0.32's cut. `publish.sh` now builds the maturin wheel the
   pre-flight lists (0.31.0's was built by hand after the publish).
0.2 **A sweep that survives the box** (deploy). **Built 2026-11-14, while
   the sweep ran (no cargo: a shell wrapper and a plist).** Corrected on
   reading the tree: the supervisor is not new work — 0.28 shipped
   `crucible resident` and `deploy/com.ferroplan.crucible.plist`, and the
   agent was INSTALLED the whole time. It was pointed at
   `/Users/harold/ferroplan-r2` and a cut27 backfill, the repo moved to a
   USB volume, and it had been dying at spawn (`EX_CONFIG`) since — so
   cut31 ran as a hand-typed `nohup`, exactly the thing the 0.28 plist's
   own header says not to do. The reshaped agent runs
   `deploy/sweep-agent.sh` (installed to `~/.crucible/bin/`, on the
   internal disk): it waits for the volume, stands down when a sweep on
   the set is already running, idles on a finished set, rotates
   `<set>-sweep.log` to `.runN.log`, forwards SIGTERM, and gives up after
   five instant failures. What it sweeps is `~/.crucible/agent.conf`
   (REPO / CRUCIBLE / SET / VERSION), so the plist never changes between
   cuts; `touch ~/.crucible/agent.off` idles it. Receipts: the wrapper's
   seven paths against a fake sweep (no conf, off, five fast failures then
   give-up, clean run with rotation, finished set, already running,
   missing volume), and the live load — bootstrapped beside pid 56730 it
   logged "already running — standing down" and exited 0, which is also
   the receipt that a launchd job can read the USB volume. **Two limits,
   stated:** a LaunchAgent runs after LOGIN, and FileVault is on, so a
   reboot nobody logs in after is still a dead sweep ("until somebody
   notices" becomes "until somebody logs in"); and the relaunch path
   itself has not yet been exercised by a real reboot. **The reboots'
   cause, one of three found:** 2026-11-11 14:36 was macOS 27.2.1
   installing itself (`AutomaticallyInstallMacOSUpdates = 1`); 11-09 and
   11-10 are not in the update history and left no panic report.
   **Still owed:** a heartbeat the next session reads instead of a pid;
   the crucible refusing a second sweep on a set by itself (today only
   the wrapper's `pgrep` stands between two sweeps and the same rows).
   **Measure:** hours dead per cut → minutes after login.
0.3 **One hash scheme** (crucible): the canary pin labels history by the
   Mach-O content hash (`repo::content_hash`) while engine rows and the
   unpinned canary use the raw blake3 (`sweep.rs` ~2013 against
   `repo.rs` `Engine::probe`). One scheme for both; the 519 rows copied
   by hand on 11-08 migrated, not re-copied. Fixture: pin a binary that
   has history, the gate adopts its line on the first calibration.
   **DONE 2026-12-02.** Everything but the pin already used the raw
   blake3 (`Engine::short_hash`: engine rows, the unpinned label); the
   pin now does too (`sweep::pin_hash`; fixture
   `the_canary_pin_and_the_engine_row_share_one_hash`). The box's
   database migrated in place (backup `crucible.db.bak-20261202-prehash`):
   the 519 hand-copied duplicates under the content-hash label deleted,
   the 2,117 readings taken under the pin relabelled — 2,636 rows under
   `…@49280cb92c9e`.
0.4 **The calibration gate under standing load.** The first calibration
   refuses foreign load ≥ 25 % and the operator's Docker stack alone
   runs 30–56 %: the gate never opened on its own in 11.5 h. Either a
   declared standing-load floor (the canary's line is learned *with* the
   named offender, and the rows say so) or the pin from 0.3 making the
   first wait unnecessary. Decide on the receipt, not here.
   **DONE 2026-12-02: the declared floor.** `[referee]
   standing_load_pcpu` (`monitor::calibration_gate_at`; the line is never
   below the 25 % clean line; fixture
   `a_declared_standing_load_opens_the_gate_beside_it`). This box
   declares 60. The pin alone does not make the first wait unnecessary
   after 0.7(b), which starts a new canary history.
0.5 **A night-sized read.** The matrix (936 cells, one night per rung)
   judges a rung; nothing that size judges a *non-rung* change — a
   grounder, a heuristic build, a polish split. Extend
   `matrix-sample.py` to the opt, numeric, temporal and preference
   boards (≤ 12 a domain, the same spread), named `night32`, with its
   held-out agreement against the full cut31 rows published before
   anything is read on it (the estimator's own receipt: how often the
   sample's sign matched the 8,444's on 0.29 → 0.30 → 0.31).
   **DONE 2026-12-03: `night32`, 635 rows → 954 cells on all 32 boards,
   9.7 child-hours by 0.31.0's own walls.** Not the even spread: an
   even ≤ 3 a variant spends most of its cells on instances every engine
   solves or none does. `matrix-sample.py --night` picks each variant's
   cells from its **frontier band** — from the last instance every band
   engine solved on every board on its first attempt to the first none
   ever banked, one wider each side (band engines: the four swept before
   the read, here 0.28 / 0.29 / 0.30 / 0.31). ≤ 12 a domain is 4,625
   cells and 41 h; ≤ 3 from the band is the night.
   **Its receipt** (`night-agreement.py`,
   `probes-0.32/night32/agreement.txt`; each sample built without the
   engine it is read on): the sample's sign matched the full 8,444's on
   **15 of 16** reads over eight transitions and both estimators (the
   even ≤ 3 spread: 13 of 16). The one miss is 0.29 → 0.30p banked, a
   full delta of **+5**. What it can and cannot call: every full delta
   of |27| or more was signed right by the sample and by 98–100 % of 300
   random in-band resamples, except 0.30 → 0.31 first-attempt (+17 full,
   +1 sample, 40 % of resamples) — the delta 0.31's own interval already
   refused to sign. Under |20| the sample is a coin (32–76 %). So:
   `night32` signs a change the full sweep would put at about ±30 cells
   or more, and says nothing about a smaller one. The preference boards
   are thin in it (8–13 cells each: their bands are narrow because their
   cells are solved and differ in metric); Lane P reads its own cells.
0.7 **What the cut31 re-sweep owed the instrument** (added 2026-12-02).
   (a) **A sweep that cannot write its log exits.** Pid 46667 hung ~22 h
   on 11-25: its stdout on the USB volume was revoked (drop + remount)
   and two threads spun ~20 h of system time on the failing writes while
   launchd saw a live process (`probes-0.31/cut31/hang-46667.txt`). A
   failed log / stdout write is fatal and non-zero, so KeepAlive
   restarts it; the agent gets a stale-log watchdog beside it. (b) **The
   canary's ladder.** The frozen canary's daily minimum read 0.505 s
   every day 11-04 → 11-24, then 0.55–0.76 s, and single readings sit on
   0.51 + k·0.25 s — a quantised delay (a poll or pause interval in the
   harness, or the scheduler), not a smooth slowdown. It cost 0.31 its
   row claim. Find the 0.25 s: read the canary's run path for a poll at
   that grain first; a receipt, then a fix or a named external cause.
   (c) A sweep told nothing about passes stopped "after 1 pass(es)" once
   (12-01 13:26) — read why.
   **ALL THREE READ AND FIXED 2026-12-02.**
   (a) `say!` exits 74 when stdout refuses a line (receipt: a headless
   sweep into a closed pipe exits 74); a heartbeat thread writes
   `~/.crucible/db/heartbeat` (`<epoch> <pid> <set>`) every 30 s and
   exits the same way when stdout, the working directory or the repo is
   gone for three beats (`out::ground_fault`); the agent's watchdog kills
   a sweep whose heartbeat goes stale for 10 min (receipt: a fake hung
   sweep killed, agent exit 137). The heartbeat is also Phase 0.2's
   "what the next session reads instead of a pid".
   (b) **The 0.25 s is the supervisor's own tick.** `exec::run` looked
   for the child's exit once per 250 ms `TICK`, so every wall the
   crucible measured was rounded UP to the next tick. The pinned
   canary's solo readings on file: 0.51–0.52 s 456, 0.76–0.78 s 1,096,
   1.01–1.02 s 61, 1.27 s 33, 1.52 s 22 — nothing between. Run directly
   with the harness's `--threads 1`, the same binary on the same instance
   takes 0.27–0.42 s (median 0.30 of 15, 2026-12-02). A reading of 0.51
   therefore covers any true time from 0.26 to 0.50 s and 0.76 any from
   0.51 to 0.75: the step on 11-25 (0.505 → 0.76 s, 1.5× against a 1.15×
   line, rows refused and re-run, the re-sweep 13 % clean) is a drift
   across a tick edge whose real size the canary could not see — anything
   from 2 % to 2×. **The canary's resolution was half its own reading.**
   This also re-reads 0.27's "five 0.52 s readings against the box's
   ordinary 0.77 s". Fixed: a
   `wait4(WNOHANG)` every 2 ms inside the tick (fixture
   `the_wall_is_not_rounded_up_to_the_tick`: a 0.3 s child reads 300–420
   ms). The canary label gains `+r2`, so tick-rounded history is never
   mixed with fine readings; the first sweep calibrates afresh (0.4's
   floor is what lets it). Owed a read, not blocking: whether 0.31's
   "no delta claimable" survives — the rows are banked and the claim
   stays as published, but the *size* of the slowdown recorded as its
   reason is unknown; `night32`'s first read on the fixed instrument is
   where to look.
   (c) "stopped" is the interrupt path: the sweep was sent SIGTERM (three
   times on 12-01, sender not identified; the USB volume also dropped
   17:23–18:50 that day). It keeps its rows and exits 0, which under the
   agent's protocol means "do not restart". The agent now restarts a
   sweep that exits 0 with rows owed unless launchd asked for the stop or
   `agent.off` is set (receipt: owed → exit 75, complete → exit 0).
   Also found here: rustc 1.100 moved test binaries
   (`build/<pkg>/<hash>/out/`), and four crucible tests that located
   `fakeff` two directories up failed; they search upward now.
0.6 **The grounder honours the wall** (engine; the defect, not the lane).
   **Landed in 0.31.0** (4d09ee4: the walled survivor sort, the splice
   skipped on a trip, the monitor block's DNF under the wall; folding 5
   257 s → 74–80 s under a 60 s wall — the rest is memory far past the
   box, Lane G's). What stays here is the fixture below at its 2 s
   shape, if 0.31's tests do not already pin it.
   `ground` polls `CallBudget` at the grain the search rungs do; a spent
   wall during grounding returns the typed `Capped`, never a late
   result. Fixture: folding 5's shape under a 2 s wall returns inside
   2.5 s. This lands before Lane G reads anything, so Lane G's receipts
   are not the defect's.

---

## Lane G (groundwork) — the grounder

**Claim:** the grounder's memory per op and its seconds before the first
expansion are a row cost on three pools at once — the grounding class
(~50 rows: folding, caldera, organic-synthesis, storage-complex), the
preference boards (a fifth of the wall on trucks), and every rung that
starts late. **Order:** (1) the heap profile 0.31 owed — caldera 3 under
a heap profiler, the bytes named by field (the suspect: per-op `CondEff`
rows, each with its own vectors); (2) the fat field packed (the
`packed.rs` SoA/CSR shape the ops already have, extended to conditional
effects) — byte-identical plans, the hatch is the old layout behind a
knob for one cycle; (3) grounding *seconds*: the trucks-simple 14 / 23,408
ops / 12.2 s receipt profiled the same way; (4) only then the question
landscape-2026 ranked third — lazy or partial grounding inside the
current architecture — and only on a receipt that names cells (2) and
(3) cannot reach.

**(1) DONE 2026-12-03: the profile, and it names the field.** Not a heap
profiler (dhat ran a 4 s grounding past 10 minutes and was dropped): a
walk over what Phase B's candidate ops own, by field, under
`FF_GROUND_DEBUG=1` (`ground raw:`). Caldera 3: **2,098,705 candidate
ops, 10.2M conditional-effect rows, 8.4 GB owned in 235M allocations —
for a task of 8,497 ops.** By field (caldera 1, the same shape at a
seventh the size): positive-precondition atoms 44 %, the conditional
rows' vectors 17 %, their condition atoms 14 %, their add/del atoms
13 %. Every atom was its own `(String, Vec<String>)`. So the suspect was
half right: the conditional rows are 45 %, and the other half is the
plain preconditions; and the count behind both is candidates the
reachability pass then throws away (247 candidates a surviving op).

**(2) DONE 2026-12-03: the fat field packed.** A candidate op's atoms
are `u32` indexes into its enumeration's atom table, `pos | neg | add |
del` in one vector, and its conditional rows one literal stream and a
24-byte row each (`RawOp`, `CondRows`, `AtomIntern` in `ground.rs`).
Caldera 1's candidates: 1,177 MB in 32.9M allocations → 149 MB in 1.06M;
peak resident 2.55 → 1.34 GB, 5.7 → 3.5 s. Phase C still interns by
walking the ops in order, so nothing downstream moves: **856 of 856
corpus cells that ground inside 10 s ground to the same fingerprint as
the pre-change build** (`benchmarks/ground-diff.py`, the first three
instances of every variant; four more cells grounded in one build and
ran out of wall in the other, none grounded to two different tasks).
The hatch is not a knob: keeping the string layout alive behind one
means two copies of Phase B and Phase C. It is the differential — the
oracle is the previous commit's binary, and the fingerprint is what
"byte-identical" is held to. What is left of the peak is Phase C's own
copies (`MidOp`, then `FinalOp`: every candidate again, twice, with
string atoms and six vectors a conditional row) — step (2b), below.

**Found on the way: the grounder was not a function.** The differential
needs an oracle that agrees with itself, and the old build did not: the
complementary `(NOT (p))` facts were numbered by walking a std
`HashSet`, a fresh random order every process. One binary grounded
caldera 1 into three differently-numbered tasks in three runs. Every
search tie-break that falls back on fact-id order inherited the draw, on
every domain with a negative precondition — a source of run-to-run
difference under every first-attempt-versus-re-check comparison the cuts
have published, of unknown size. Fixed (sorted order; fixture
`ground_det.rs`, which fails on the old grounder); the size is a
question for `night32`, not a claim.

**The first receipt on the class** (`probes-0.32/ground/route-probe.log`,
the pre-change build, both enumeration routes at the board wall): the
reached-restricted **fixpoint** enumeration the engine has had since
0.12 grounds caldera 3 / 4 / 5 / 6 in 0.9–2.9 s where the plain route
takes 44–60 s (and loses two of the four), and organic-synthesis 6 in
0.3 s where the plain route ran 249 s under a 60 s wall. It is switched
off below a 1e13 typed product because it changes fact-id order on
instances the boards already solve (0.22). So step (4)'s question —
partial grounding inside the architecture — is not whether, it is the
gate: `route-audit.py` grounds the whole corpus under both routes to
say where the two agree, and what a gate would cut on. Folding is a
different animal: neither route finishes enumerating instance 2 in 60 s.

**(4) BUILT 2026-12-03, JUDGED 12-04 (below): GAINS 21, LOSES 3, HELD ON THE BRANCH: the overflow route.** The audit
was stopped at 222 instances (a 7 h run) once it had said what a gate
needs: on a dense domain the fixpoint route was the slow one
(openstacks 29: 0.8 s plain, 13.7 s by rounds), it grounded
pathways-metric-time's ops twice, and half the instances it grounds the
same size it numbers differently. Three changes, each pinned:
- **The rounds are semi-naive.** A round re-enumerated every action
  against everything reached; from round two an action is enumerated
  once per gating literal, that literal joined against the last round's
  new atoms only (they sit in the join set again under a marked
  predicate name), unless most of what is reached is new. The op stream
  is the full rounds', in order — 858 of 858 corpus cells that both
  ground inside 20 s on the forced route have one fingerprint, and
  thirteen more now ground where full rounds ran out (openstacks-2014,
  folding 1 and 2). Openstacks 29: 10.5 → 1.1 s. `FF_NO_SEMINAIVE=1`.
- **An op is emitted once.** The emitted-binding check read the binding
  as "the display minus its first word", which is not the binding when
  the action's name has a space in it.
- **The route.** The plain enumeration runs first, as always, under a
  candidate meter (`FF_FIXPOINT_CANDIDATES`, 250,000). Under it nothing
  moves, byte for byte (`ground_route.rs`; `ground-diff.py` against the
  packed build). Over it the enumeration is abandoned and the fixpoint
  one grounds the task: caldera 1 4.2 → 1.3 s, caldera 3 38 → 1.9 s,
  caldera 4 and 6 unsolved → solved in 2.4 and 5.9 s, organic-synthesis
  optimal 1 and 2 ground at all. `FF_NO_FIXPOINT_OVERFLOW=1`.
  Two things tried and dropped: a "take it only if it is four times
  smaller" test (it compared against a truncated count, and sent caldera
  7 — 99,745 real ops, 2 s by rounds — back to a plain enumeration that
  never finishes), and re-sorting the route's ops into the plain
  enumeration's order (caldera 4: 2.4 s in round order, 24.9 s re-sorted;
  caldera 6: 5.9 s against 56.6 s — round order is the order the ops
  became reachable in, and search likes it).

**What it costs, and why it is not judged yet.** A re-routed task has
the same ops and a different fact numbering and op order, so search on
it is a different search. `route-census.txt` names every instance the route touches (389 of the 5,304 non-temporal instances; none came back as dense).
It is not only the grounding class: tetris, thoughtful,
elevator, snake, agricola, tidybot, labyrinth and folding pass 250,000
candidates too, and the boards solve many of them today. `route-ab.py`
solves exactly those instances with the route on and off at the board
wall. **The route stays on in the branch and goes to `main` only on
that read**; if it loses cells on the solved domains the meter rises
or the route narrows to the tasks the plain enumeration cannot finish.

**The read (2026-12-04, `route-ab.txt`, 389 instances, 60 s, one
thread):** gained 21, lost 4, solved by both 130 (their wall 3,761 s on
against 4,287 s off), by neither 234.

- *Gained:* caldera 13 (optimal 14, 15, 16, 19, 20; satisficing 4-8, 10,
  11; split 12), organic-synthesis 6 (plain does not finish grounding in
  73-294 s; the route solves each in under a second), snake optimal 17,
  thoughtful agile 6. Both-solved wall: caldera optimal 18 s against
  216 s over nine cells, tetris a quarter faster on every variant.
- *Lost:* labyrinth agile 10, satisficing 10, optimal 17, and thoughtful
  multi-core 2. The thoughtful pair (one gained at 56.7 s, one lost at
  51.8 s) is the wall's edge and reads as nothing. **Labyrinth is a real
  loss with a known cause:** every one of its candidates is a real op
  (instance 10: 614,773 of 614,773), so the route saves nothing and pays
  twice -- the plain prefix to the meter (~7 s), then a reached-restricted
  enumeration that costs 32 s where the plain one costs 19 s. Per round
  (`FF_GROUND_DEBUG` now prints them): two full rounds re-walk what is
  already emitted (3.3 s + 12.1 s), then incremental rounds find a
  binding once per gating literal that gained an atom (10.3 s for 185k
  new ops). Grounding alone: 40 s on, 19 s off.

**Verdict by the rule above: the route does not go to `main` as built.**
(From the Lane V.0 commit on it is in `main` but OFF by default --
`FF_FIXPOINT_OVERFLOW=1` turns it on -- so the branch can fast-forward
again; a task grounds as it did before the route existed unless asked.)
It stays switchable. What would let it through is not a higher
meter (caldera 3 has 2.1M candidates and labyrinth 10 has 614k: any
meter that spares labyrinth wastes half of caldera's wall on the
prefix) and not a kept-ops abort (labyrinth passes 250k kept ops only
in round 5, 15 s in; aborting there costs more than finishing). It is
the per-binding cost: a sample of the labyrinth run puts the time in
SipHash over the `String`-keyed binding map, malloc/free and memcmp --
the string-keyed enumeration both routes share. *Recorded negative:*
moving the atom sets to the Fx hasher changed nothing (34 s / 20 s, same
fingerprints) and was reverted; the hashing is the binding map's, not
the atom sets'. So the route's judgment waits on the next item --
integer binding enumeration -- and then on a true semi-naive round
(earlier literals over the OLD atoms, so a binding is found once);
after that, the worst a non-selective task pays is the plain prefix,
and the A/B is re-read on labyrinth before anything moves.

*Second recorded negative (12-04):* the binding map itself on the Fx
hasher (`FxHashMap<Sym, Sym>` through `to_dnf` / `ground_effect` /
`for_each_binding`): labyrinth 10's plain grounding in three alternating
pairs read 23.8 / 34.8 / 40.3 s of CPU on the old build against 22.5 /
33.2 / 34.0 s on the new -- at most ~5 %, inside a box that was not
quiet (load 7-26). Reverted. The sample's SipHash line is a tenth of
the time; malloc/free, memmove and memcmp are four tenths, and those
are the `String` atoms `to_dnf` and `ground_effect` build per binding.
No hasher swap reaches that: the item is the rewrite it was always
named as (parameters and objects as integers through the DNF and the
effect grounding, atoms interned at the leaf), and its receipt should
be allocations per op (`FF_GROUND_DEBUG`'s walk), which a loaded box
cannot move.

*Third recorded negative (12-04):* the true semi-naive round (in the
pass that marks literal i, the gating literals before it read only the
atoms reached BEFORE the last round, so a binding is found by one pass).
Built behind a hatch: labyrinth 10 grounds to the same fingerprint and
the incremental rounds cost the same (15.4 / 9.0 / 1.5 s against 16.6 /
7.9 / 1.5 s). The repeats were never the cost -- the `emitted` filter
already threw them out before any atom was built; the cost is walking
the binding tree once per marked literal with the marked literal bound
late in the variable order. Reverted. What a round needs is the marked
literal bound FIRST (its new atoms drive the join), which is an
enumeration-order change inside `for_each_binding`, and belongs with the
integer rewrite, not before it.

**(5) BUILT 2026-12-04: the flat leaf.** The sample said where to cut:
the enumeration recursion is a twentieth of the time, the LEAF --
post-filter, `to_dnf`, `ground_effect`, interning, all on `String` atoms
-- is the rest. A flat action (precondition a conjunction of atoms,
negated atoms, object equalities, comparisons; effect a conjunction of
adds, deletes, numeric updates; every variable a parameter; no atom
wider than eight arguments) now compiles once into templates, and a
binding's atoms are a template and integer object ids: membership in
the atom set and the atom's id in the chunk table are remembered per
template under that key, and the string atom is built once per distinct
atom, at the moment the string leaf would first have interned it. Other
actions (quantifiers, conditional effects, disjunction) keep the string
leaf. `FF_NO_FLAT_GROUND=1` is the hatch.

- *Identity* (`ground-diff.py`, one build, flat against the hatch,
  `--twice`): 1,149 of 1,168 sampled cells identical, 0 unstable, 18
  ground under neither in 30 s, 1 grounds only flat. On the 389 routed
  instances with the overflow route on: 313 identical, 58 neither, 17
  ground only flat inside 40 s, 1 only string (recharging-robots 19,
  four 4-8 GB jobs at once; alone both ground to one fingerprint, flat
  in 19 s, string in 27 s).
- *Seconds of CPU, grounding only:* labyrinth 10 16.6 -> 6.1; tetris 5
  4.4 -> 1.8; tidybot 5 0.42 -> 0.21; elevator 10 0.25 -> 0.14;
  folding 2 by the route 13 s where the plain string leaf took 119 s.
  Caldera 3 does not move (22.5 s plain): its actions are not flat, and
  the route is what grounds it (0.7 s).
- *A second determinism defect, found by the differential:*
  settlers-numeric 4 gave one binary two fingerprints. `pddl3::compile`
  folds metric fluents into total-cost by walking a hash map, so an
  action that increases two of them got its mirrored cost effects in a
  different order each run. Now in name order; `ground_det.rs` pins it
  (fails on the old code).
- *What it does to the route's verdict:* labyrinth 10 grounds in 13 s by
  the route and 7 s plain -- still twice, but 13 s is under the 19 s the
  plain route cost when the A/B lost those cells. The route stays opt-in
  until `route-ab.py` is re-read on this build.

**(6) BUILT 2026-12-06: the re-read, the plain order, and the integer
enumeration.**

- *The re-read (`route-ab2.txt`, the flat-leaf build):* gained 23, lost
  3, both-solved wall 4,004 s on against 4,341 s off. Labyrinth turned
  from 3 lost to 5 gained and 2 lost -- and three passes of the seven
  edge cells on a quiet box (`route-ab2-edge.txt`) gave the same answer
  every time. Not noise, and not grounding time either: the route built
  the same ops and facts in ANOTHER ORDER (rounds order an action's ops
  by when they became reachable), and the search broke its ties
  differently. Labyrinth 7, 9, 13 were won that way and labyrinth 16 and
  thoughtful 2 lost that way.
- *The plain order:* on the overflow route an action's ops, all rounds
  together, are put back in binding order (`in_binding_order`, the
  routine the incremental rounds already used; `FF_NO_ROUTE_ORDER=1` is
  the hatch). Labyrinth then grounds to the SAME fingerprint by either
  route. Where the plain enumeration keeps candidates the route never
  sees (thoughtful: 348,260 candidates for 8,295 ops) the ops are in the
  plain order but the facts are still numbered by the route's own first
  references -- the plain numbering depends on candidates that are never
  ops, and the route exists not to enumerate them. Read on this build
  (`route-ab3-edge.txt`): thoughtful 2 back, the three order-won
  labyrinth cells gone with the order, labyrinth 16 still lost -- now
  purely on time, 31 s of grounding by the route against 16 s plain.
- *The integer enumeration:* a sample of that 31 s was allocation,
  copying and SipHash of strings: `for_each_binding` kept a variable ->
  object map current at every node, asked each join literal by building
  its atom, and the leaf cloned the binding to ask whether a round had
  emitted it. Now a node holds object ids, a literal is asked by integer
  key (answers remembered to a bound, the string atom built once a key),
  the MCV level index is keyed on ids, the emitted set holds domain-index
  tuples, and the map is built only at a leaf that reads it (the string
  leaf, a flat action's numeric rows). Labyrinth 16: 5.1 s plain (15.8),
  9.1 s by the route (31); labyrinth 7: 0.7 s (2.0). `ground-diff`
  against a425f7d, three a variant plus the 389 routed cells: 1,097
  identical, 0 different, 23 more ground inside its 10 s wall.
  The two binding-storm fixtures (`ladder_wall`, `tground_wall`) were 30
  objects, 24 M leaf checks built to overrun a 1 s wall; they ground in
  0.17 s now and were raised to 56 and 44.
- *The edge again (`route-ab4-edge.txt`, every labyrinth cell and
  thoughtful 2):* gained 2, lost 0 -- labyrinth 16 and thoughtful 2 are
  solved by both. The route's standing rule (no lost cell) is met on the
  cells that broke it; the default waits only on the whole 389 read on
  this build (`route-ab5.txt`), since the plain order changes what the
  other 360 are searched in.
- *The whole read (`route-ab5.txt`, 2026-12-06, 389 instances, 60 s):*
  **gained 14, lost 0**, both-solved wall 3,949 s on against 4,382 s
  off. Caldera 8, organic-synthesis 6. Fewer gains than the re-read's 23
  because the off arm is better too: the integer enumeration alone took
  solved-by-both from 133 to 138 and the labyrinth and snake cells with
  it. **The route is the default.** `FF_NO_FIXPOINT_OVERFLOW=1` is the
  hatch. Standing beside it: the plain arm on folding still grounds past
  its memory budget and its wall (folding-agile 12 and 13: 151 s and
  130 s of a 60 s wall, 17 GB on a 16 GB box); the route arm ends at
  60 s on the same cells. That is Phase 0.6's folding fixture, not this
  read's.

**Band:** grounding class +15 to +30 of ~50; `night32` median
seconds-to-first-expansion down ≥ 25 % on the cells above 5 s.
**Kill:** the profile names no field above a quarter of resident bytes
(then it is allocator slack and the lane closes at the receipt), or (2)
moves bytes and no row on the fifteen Phase 0.6 cells.

---

## Lane V (groundwork) — the variable layer

**Claim:** a SAS+-grade cover is the one prerequisite three 0.31
negatives share. The engine has sound mutex groups and uses them for
ESPC partitioning; it has never been asked for a *cover*.

**V.0 — the cover receipt (the C.0(a) probe 0.31 did not run to the
end).** Per cell on the seven opt boards and the matrix sample:
variables, largest domain, facts covered by a group of size ≥ 2, facts
left as singletons, synthesis seconds — today's `invariants::synthesize`
against (a) a greedy maximum-coverage selection over its groups and
(b) the candidates the synthesis discards (the Helmert 2009 refinements
the 0.8 build stopped short of — read the code against the paper first;
do not assume which are missing). **The lane opens only if** (a) or (b)
turns the openstacks / scanalyzer shape (1 variable of 155) into
something a pattern can use on a named share of the unsolved opt cells.

**Code read, 2026-11-14 (no box time; `docs/invariants-cover-read-0.32.md`,
the two load-bearing claims re-checked against the source):** the scoping
above guessed wrong about where the gap is. (1) `invariants.rs` seeds a
candidate only with EXACTLY ONE counted position (`seed_candidate`; the
`for counted in 0..arity` loop) — Helmert 2009 §5.1 and Fast Downward
also seed the candidate with NO counted position, every argument a
parameter. Openstacks' order status {waiting, started, shipped}(o) and
product status {made, not-made}(p) are unary and reachable only from
that seed; hand-simulated on the STRIPS domain the code finds one group,
`stacks-avail(*)` — the "1 multi-valued variable of 155" receipt. The
refinement is close to the paper; it is the SEEDS that are short, so
(b) above is mis-aimed and (a), a better selection over existing groups,
cannot help openstacks at all. (2) `vars.rs::from_groups` discards a
group WHOLE when it shares one fact with a chosen group, where Helmert's
Fig. 17 trims it. (3) A fact and its compiled `(NOT p)` twin are two
binary variables, not one. (4) `instantiate` drops a whole candidate
when one instance is overcrowded in the initial state. (5) Scanalyzer
should already get Fast Downward's per-car cover by this code — its
iPDB loss is probably NOT a cover problem, and "1 of 155" is openstacks'
number alone. (6) `vars.rs`'s header ("exactly what a SAS+ translation
would give") is false and is corrected with the fix. No h² or other
pairwise mutex source exists in the engine. All of (1)–(5) on domains
is hand reasoning from the code, not a measurement. **So V.0 is
re-shaped: build the four small fixes first** (zero-counted seed ~20
lines; trim-not-skip ~25; the negation twin ~50, excluding any fact an
op both adds and deletes; per-instance drop ~3), each behind
`FF_INV_*` with soundness fixtures (every group checked mutex along
banked plans), **then** take the cover receipt before and after — the
receipt now measures a fix instead of a guess.

**V.0 BUILT AND READ, 2026-12-04. The lane opens.** The four fixes are
in, each behind its switch and OFF by default (`FF_INV_ZERO_SEED`,
`FF_INV_PER_INSTANCE`, `FF_INV_NEG_TWIN` in `invariants.rs`,
`FF_INV_TRIM` in `vars.rs`; `FF_INV=all` for the lot) -- the groups
feed partitioning, the SAT encoding and the selection as well as the
cover, so a larger family is a different search everywhere and the
default moves only on a board read. The soundness fixture is
`invariants::violations_on_walks` (`FF_INV_CHECK=1`): every group
at-most-one in every state of 20 random walks of 200 steps -- stronger
than "along banked plans", which visits a few dozen states a cell. Nine
unit fixtures (openstacks' unary status variables, the per-instance
drop, the twin, the trim, and the walk catching a planted false group).

*The receipt* (`probes-0.32/vars/cover.py` -> `cover.tsv`, read by
`cover-read.py` -> `cover-read.txt`; the seven opt boards, 1,906 cells,
1,800 with a receipt on every arm, 1,123 of those unsolved by the
baseline `41fdc5f16d38`):

- **Soundness: 0 violations on every arm on every cell** (none, all, and
  each fix alone).
- **The cover moves on 845 cells (515 unsolved), 38 variants.** By fix
  alone: the twin 520 cells / 25 variants, the zero-counted seed 325 /
  14, the trim 147 / 6, the per-instance drop **0** (no opt-board cell
  has a candidate with one overcrowded instance; it stays for what it
  costs, three lines).
- **Variants whose mean covered share rises ten points or more: 23,
  holding 551 cells, 324 of them unsolved.** Covered facts, none -> all:
  openstacks (all three variants) 12 % -> 67-70 %, variables 151 -> 92;
  petri-net-alignment 35 -> 100 %; tidybot 1 -> 49 %; slitherlink 31 ->
  79 %; quantum-layout 0 -> 44 %; floor-tile 27 -> 62 %; peg-solitaire
  19 -> 57 %; snake 19 -> 43 %; data-network 18 -> 42 %; genome-edit
  11 -> 37 %; nurikabe 11 -> 35 %; woodworking 25 -> 44 %; ricochet-
  robots 38 -> 57 %; and four numeric variants (coins 0 -> 100 %,
  line-exchange 0 -> 57 %, delivery 52 -> 94 %, pathways-metric 0 ->
  34 %).
- **What the code read got right and wrong.** Right: openstacks is the
  seed (p01: 1 group -> 11 variables, 31 of 43 facts, exactly the hand
  simulation), and scanalyzer, parking, barman and tetris do not move at
  all -- scanalyzer's iPDB loss is not a cover problem. Wrong: the read's
  caveat that an op adding and deleting `p` leaves `p` and `(NOT p)`
  both true did not show on the grounded task (the grounder keeps the
  add and deletes the twin); the pair is judged op by op on the grounded
  ops regardless, so nothing rests on either reading.
- **Not built:** the twin's variable still carries a `none` value
  (`vars.rs` gives every variable one); dropping it for exactly-one
  pairs is a PDB-size saving, not a cover question, and belongs to V.1.

**So the gate is met** ("(a) or (b) turns the openstacks shape into
something a pattern can use on a named share of the unsolved opt
cells": 324 unsolved cells in 23 variants) **and V.1 opens**: iPDB under
SCP with `FF_INV=all` against without, on those 23 variants first.

**V.1 — the re-reads, on the cover V.0 leaves.** iPDB under SCP
(`FF_OPT_PDB=ipdb`) through the four proof boards again — same band as
0.31's (+40–80), same build-time receipt; red-black with the paper's
semantics (outside conditions followed, numeric black variables) through
the matrix, judged on unique solves and on the consumption charge's five
cells.

**V.1, iPDB: READ 2026-12-06 (`vars/ipdb.py`, `ipdb.tsv`,
`ipdb-read.txt`).** 480 cells (the 22 variants of `cover.tsv` whose
covered share rises ten points; optimal mode, 60 s, one thread), three
arms: LM-cut as shipped, `FF_OPT_PDB=ipdb` on the old cover, the same
with `FF_INV=all`.

| | proven | against base |
|---|---|---|
| base | 204 | |
| iPDB, old cover | 215 | +14 / -3 |
| iPDB, `FF_INV=all` | 235 | +32 / -1 |

- **No cost two arms disagree on** (0 of 480).
- **The cover is the difference, and it is woodworking's:** 18 of 50
  proven by base, 27 by iPDB on the old cover, 46 with the new one (the
  evaluated states on cells both prove: 0.2 of base, then under 0.01).
  Against the old cover `FF_INV=all` gains 22 and loses 2.
- **30 cells the baseline board never proved at its own wall are proven
  here in 60 s** on the `FF_INV=all` arm (woodworking 27, data-network,
  delivery-numeric, rainbowttles one each); 12 on the old cover; none by
  base.
- **Openstacks does not move, and no climb would move it:** on all 80
  cells the collection is the goal singletons, h(init) 0, both covers,
  the evaluated count identical to base's. Read with `FF_PDB_DEBUG=1`
  (every candidate, its gain, h(init)): an order's variable with the
  stack counter still reads 0, because shipping ANY order outside the
  pattern raises the counter for free -- its `started` precondition is
  projected away. The first pattern with h > 0 holds every order and the
  counter: 4^9 x 11 = 2.9 M abstract states on instance 5 as `vars.rs`
  counts them (3^9 x 10 = 197 k without the `none` values), 3^20 and up
  on the cells that are unsolved. (First written here as a plateau the
  climb's one-variable step could not cross; the debug read says
  otherwise, and a wider step would have bought nothing.) Openstacks is
  the symbolic search's domain, as Torralba's table has it: V.2's, not
  this lever's.
- **What that leaves V.1 to build:** dropping the `none` value of an
  exactly-one variable (a fifteenth of the states on that pattern, and
  on every pattern of such variables: more variables under the same
  cap); and the build's budget on a larger cover (below).
- **The `none` value, BUILT and READ 2026-12-07 (`FF_PDB_EXACT=1`, off
  by default; `ipdb-exact.tsv`, the same 480 cells, new cover with and
  without it):** proven 237 -> 238 (tidybot 5 back, nothing lost), no
  cost the two arms disagree on in 237 cells proven by both; on those,
  wall 2,372 s -> 2,209 s and evaluated 107.1 M -> 103.8 M. h(init)
  rises on 106 of the 417 cells that build a collection and falls on one
  (snake 3, 9 -> 8, both builds cut by the deadline). It moves where the
  mutex groups are exactly-one -- peg-solitaire, quantum-layout, tidybot,
  snake, petri-net, slitherlink -- and not at all on openstacks,
  woodworking, genome-edit or floor-tile. A small, sound, free
  strengthening: it rides with `FF_INV=all` when that is read on the
  boards. (The 237 against the first read's 235 on the same arm is two
  cells at the 60 s edge on a quieter box.)
- **What the same table shows of the build budget:** on snake every one
  of 20 builds runs to the deadline (15.0 s), cells included that the
  search then closes in 26 to 7,600 evaluations: the climb is spending
  its quarter-wall whether or not the next pattern pays.
- **The climb's score and sampler, READ 2026-12-07 and NEGATIVE
  (`ipdb-climb.tsv`, 160 cells in the eight variants where h moves).**
  The debug trace found two things wrong on paper: every sample sits a
  step or two from the start (the walk length follows the max goal
  singleton, 1 or 2), and so every candidate raises all 200 samples and
  the first one tried is taken. Built: score by total raise, and walks
  that follow the collection's summed estimate, resampled as it doubles.
  Read: proven 77 old, 76 with the score, 76 with both (quantum-layout
  loses one cell to each, nothing gained); wall on the 76 proven by all,
  1,143 s / 1,141 s / 1,214 s. The longer walks do evaluate fewer states
  (11.5 M against 13.0 M) and pay more than that back in build. Both are
  opt-in (`FF_PDB_SUM_SCORE=1`, `FF_PDB_LONG_WALKS=1`), not defaults. The
  build budget itself is untouched: the quarter-wall is what cuts these
  builds, and at a board's wall it is four to thirty times longer.
- **The one loss is the build budget:** tidybot 5 and 13 -- the new
  cover's collection takes the whole quarter-wall (15.0 s) where the old
  one takes 4 to 7, and the search runs out of the rest. Peg-solitaire
  shows the same lean (evaluated 0.55 of base against 0.37) without
  losing a cell.
- Nothing to read on the three numeric variants with no propositional
  goal variable (pathways-metric, coins, line-exchange: no collection).

So `FF_INV=all` is worth more than iPDB alone on these cells, and both
stay off by default until the proof boards are read whole: this was 22
variants chosen for the cover, and the lane's band is counted on the four
boards.

**V.2 — symbolic bidirectional blind search (0.31's C.2).** Gated on
V.0: the variable order is the whole game and the cover is what it
orders. Priced first (a Rust BDD crate against a small in-house one),
its band written then from Torralba et al.'s domain table against our
opt loss lists. The largest single pool the engine has never had a lane
on (~1,215 unsolved proof rows) — and the largest build in this file.

**V.2, FIRST BUILD 2026-12-07 (`FF_OPT_SYM=1|fw|bw`, off by default).**

- *Priced:* OxiDD is the one serious Rust crate (apply-exists, a node
  capacity that refuses) and is a concurrent framework with its own
  worker pool; biodivine-lib-bdd has no shared node table; CUDD is C.
  In-house, `bdd.rs`: unique table, lossy cache, and/or/not/diff, the
  relational product, an order-preserving rename, a node budget that
  refuses, mark-and-sweep from named roots, a stop asked every 2^16
  nodes (so one operation cannot run through the wall), and an allowance
  for one piece of work. No complement edges, no reordering.
- *Built,* `symbolic.rs`: uniform-cost search over BDD state sets from
  both ends on the variable layer's encoding (a variable of n values in
  ceil(log2 n) bits, a primed bit beside each); a relation per (cost,
  written variables), merged by disjunction; zero-cost closure a sublayer
  a step; the plan read back through the layers and REPLAYED on the task
  before it is returned (a failed replay is a refusal). Scope: STRIPS
  with integer costs; anything else is a note and the A* runs.
  Deterministic: the direction is the one whose last step made fewer
  nodes, and a step that passes the other side's last effort is undone.
- *Fixtures* (`tests/symbolic.rs`): the A*'s cost on the ring, a costed
  gripper with a free action, and lamps whose deletes stand alone, in
  all three directions; no-plan proven; a conditional effect refused; a
  200-node budget is a stop with its reason.
- *By hand, 60 s, before the read:* every cost the A* proves is the
  cost found. Floor-tile 3, proven by no arm of V.1 in 60 s, in 14 s;
  peg-solitaire 20 in 0.3 s for 15; tidybot 5 in 26 s for 41; openstacks
  13 in 14 s forward-only for 28 (48 s from both ends: the backward side
  has no mutex to hold it and is undone seven times). Woodworking 5 is
  lost to the wall where the A* takes 0.5 s -- the two are complements,
  which is the published finding too.
- *Open:* the variable order is the variable layer's as it comes (no
  ordering pass yet -- the first lever), mutexes are not conjoined into
  the backward side, relations are not merged across written-variable
  sets, and the search does not yet share the wall with the A*.

**V.2, READ 2026-12-07** (`sym.tsv`; 480 cells, 60 s, the same cover and
box as `ipdb-exact.tsv`, whose `exact` arm is the comparison):

| arm | proven | gained on `exact` | lost | cost disagreements |
|---|---|---|---|---|
| `exact` (A* + iPDB) | 238 | | | |
| `sym` (both ends) | 187 | 5 | 56 | 0 of 182 |
| `symfw` (forward) | 183 | 2 | 57 | 0 of 181 |
| any of the three | 243 | | | |

- *Sound:* no cost disagreement, between the two symbolic arms or
  against the A*.
- *Not a replacement, a complement:* alone it proves 51 fewer cells; with
  the A* it proves 5 more (floor-tile 2, openstacks 2 of the two
  encodings, peg-solitaire-strips 1). Where both prove, the forward
  search is the faster on 100 of 181 cells (1,184 s for 1,530 s).
- *Where it loses:* woodworking, 30 of the 56 (19 -> 6 and 27 -> 10);
  then quantum-layout 5, tidybot 3, petri-net 3, snake 3. Both ends beat
  forward on floor-tile (4 for 0), data-network and petri-net; forward
  beats both ends on snake, openstacks and quantum-layout -- the
  undoable step is not yet choosing the side well.
- *What the read cannot say:* the arm takes the whole wall, and the A*
  behind it is the default one (no iPDB), run only where the symbolic
  search refuses at once -- the numeric variants and conditional
  effects. The table does not record which engine proved a cell;
  `ipdb.py` now writes `symbolic` in the build column when it was.
- *Verdict:* the first build earns its keep only beside the A*, so the
  wall share is not a detail but the thing that turns 187 into something
  near 243. Order of work: (1) share the wall -- a slice for the symbolic
  search, the rest for the A* with iPDB -- and read that against `exact`;
  (2) the variable ordering pass; (3) mutexes on the backward side.

**V.2, the wall shared, READ 2026-12-07** (`sym-share.tsv`;
`FF_OPT_SYM_SHARE=<0..1>`, the share of the wall left that the symbolic
search takes before the A* with iPDB has the rest; the symbolic search
now runs ahead of the pattern-database build):

| arm | proven | gained on `exact` | lost | proven by the symbolic search |
|---|---|---|---|---|
| `fw10` (forward, a tenth) | 239 | 2 | 1 | 120 |
| `fw25` (forward, a quarter) | 239 | 2 | 1 | 129 |

- The two openstacks cells are gained; snake 2 is lost, a cell `exact`
  proves in 57.6 s of 60. No cost disagreement. On the cells both prove,
  `fw10` takes 1,809 s for `exact`'s 2,193; `fw25` takes 2,321.
- As projected from the two earlier tables, and short of the 243: the
  floor-tile cells want 22 to 36 s of a both-ends search, which no slice
  that keeps the A*'s cells can give. The share is the frame, a tenth is
  the size; what closes the gap is a faster symbolic search.

**V.2, the variable order, BUILT 2026-12-07** (`order_of`;
`FF_OPT_SYM_ORDER=0` is the order as the layer lists it). Swaps that
lower the summed squared distance between variables an operator reads
and writes together, from the given order. By hand, forward, 60 s:
openstacks-strips 13 in 0.05 s for 13.5; tidybot 5 in 5.9 for 25.8;
floor-tile 3 (both ends) 10.8 for 13.7; snake 5 in 5.8 for 1.1 -- a loss,
and with ten shuffled restarts (the published recipe) 35 s, so the
restarts are off (`FF_OPT_SYM_ORDER_RUNS`). Woodworking 5 still unproven.
The pass itself takes under 0.1 s.

**V.2, the variable order, READ 2026-12-08 and a WIN** (`sym-order.tsv`,
480 cells, 60 s):

| arm | proven | against | gained | lost |
|---|---|---|---|---|
| `ofw` (forward, whole wall, ordered) | 227 | `symfw` 183 | 48 | 4 |
| `o10` (forward, a tenth, ordered, then A* + iPDB) | 274 | `fw10` 239 | 35 | 0 |
| `o10` | 274 | `exact` 238 | 36 | 0 |

- No cost disagreement in any pairing. On the cells `o10` and `exact`
  both prove, 1,737 s for 2,251; 160 of the 274 are proven by the
  symbolic search.
- *The gain is openstacks and only openstacks:* +13 (adl), +14 (strips),
  +9 (the 2014 set) -- three encodings and two years of one domain, so
  36 cells and one finding. It is the domain V.1 recorded as the
  symbolic search's, and it was.
- *Alone,* the ordered forward search loses 4 cells to the unordered one
  (snake 2, genome-edit 1, quantum-layout 1) and gains 48; the share
  hides those behind the A*. Any of `exact`, `ofw` and the both-ends
  `sym` proves 278: the two floor-tile cells and two more are still
  outside `o10`.
- *Standing:* `o10` is the lane's best configuration on this board. It
  stays opt-in: defaults are decided when the four proof boards are read
  whole. Next: mutexes on the backward side (the floor-tile cells want
  both ends), then relations merged across written-variable sets, and
  snake's loss under the order.

**V.2, mutex groups on the backward side, BUILT 2026-12-08**
(`FF_OPT_SYM_MUTEX=0` switches them off). Every group of the invariant
synthesis that spans variables becomes an at-most-one diagram, conjoined
to the goal and to every preimage. Fixtures run with and without. By
hand, both ends, 60 s, the same costs: floor-tile 3 in 3.3 s for 11.6,
floor-tile 5 in 13.5 for 40.0; openstacks 13 and peg-solitaire 29
unmoved; woodworking 5 and data-network 8 still unproven. Full suite 517
passed.

**V.2, both ends in the slice, READ 2026-12-08 and MIXED**
(`sym-mutex.tsv`):

| arm | proven | against `o10` (274): gained | lost |
|---|---|---|---|
| `b10` (both ends, a tenth) | 267 | 2 (floor-tile 3, 4) | 9 |
| `b25` (both ends, a quarter) | 269 | 4 (floor-tile 3 to 6) | 9 |

- No cost disagreement. The nine lost are the same in both: openstacks
  26, 27, 29, 30 in two encodings, and snake 2 (the 57.6 s cell).
- *Why:* on openstacks the backward side blows up, is undone, and is
  tried again each time the forward step doubles -- instance 26 takes
  4.6 s forward and 18.8 s from both ends, seven steps undone. The
  mutex groups do what they were built for (floor-tile) and the chooser
  spends it elsewhere.
- *Built after the read, by hand only:* each undone step of a side
  doubles again what the other must spend before the side is retried.
  Openstacks 26 in 12.6 s for 18.8, 30 in 12.1 for 15.8, peg-solitaire 29
  in 20.7 for 36.0, floor-tile unmoved. Still near three times the
  forward search on openstacks, more than the allowances account for:
  the undone work is not yet understood (suspects: the table filled
  with an undone step's garbage, and relational products that run long
  without making nodes, which the allowance does not see).
- *Understood, 2026-12-08* (`FF_SYM_DEBUG=1`, a line a step): a step is
  a whole cost layer with its zero-cost closure, so openstacks 26 is
  five forward steps, the last 4.7 s of the 4.8 -- and the backward
  side's third refused attempt, allowed 16.8 M nodes, was 5.8 s by
  itself. No retry schedule is cheap against steps that lumpy. Built: a
  side undone twice running, with no step of its own kept between, is
  GIVEN UP and the search goes on from the other alone. By hand, both
  ends: openstacks 26 in 4.8 s (forward 4.6), 30 in 3.6 (3.4);
  floor-tile 3, 5, 6 and peg-solitaire 29 to the hundredth as before.

**V.2, giving a side up, READ 2026-12-08 and a WIN** (`sym-giveup.tsv`):

| arm | proven | against `o10` (274): gained | lost | against `exact` (238) |
|---|---|---|---|---|
| `b10` (both ends, a tenth) | 272 | 2 | 4 | +35, -1 |
| `b25` (both ends, a quarter) | 277 | 4 (floor-tile 3 to 6) | 1 (snake 2) | +40, -1 |

- No cost disagreement. 187 of `b25`'s 277 are proven by the symbolic
  search; on the cells it and `exact` both prove, 1,847 s for 2,193.
- The one cell lost in every pairing is snake 2, which `exact` proves in
  57.6 s of 60: a slice of any size takes it. `b10` also drops three
  large openstacks cells at the edge of its 6 s.
- *Standing:* `b25` -- both ends, mutex groups, the order, a quarter of
  the wall, then the A* with iPDB -- is the lane's configuration at 277
  of 480 against 238. Opt-in until the four proof boards are read whole.
  Open, in order: relations merged across written-variable sets; snake
  under the order; woodworking (30 cells the symbolic search does not
  reach and the A* does).

**V.2, THE BOARDS WHOLE, READ 2026-12-09** (`boards-rest.tsv`: the 60
variants of `cover.tsv` outside the 480, three arms, 60 s; 40 of its
1,232 cells have no file in the corpus. With the 480's own tables --
`ipdb.tsv` for `base`, `ipdb-exact.tsv`, `sym-giveup.tsv`'s `b25` -- this
is every optimal cell of the cover, 1,672):

| | `base` (as shipped) | `exact` (A* + iPDB) | `lane` (`b25`) |
|---|---|---|---|
| the 480 | 204 | 238 | 277 |
| the other 1,192 | 422 | 434 | 450 |
| **all 1,672** | **626** | **672** | **727** |

- No cost disagreement between any two arms on any cell.
- On the 1,192: `lane` gains 31 on `base` (termes 10, elevator 10 in two
  encodings, no-mystery 3, sokoban 3, recharging-robots 2, hiking 1,
  agricola 1) and loses 3 (scanalyzer 11 and 25, sokoban-strips 27);
  161 of its 450 are the symbolic search's.
- *The three lost, by hand afterwards:* sokoban 27 is proven in 32 s and
  scanalyzer 11 in 7 s on a quiet box -- the read ran through a stretch
  when the machine was critically short of memory, and these are cells
  of it, not of the configuration. Not re-read; counted as lost above.
- *What it costs:* on the cells `lane` and `base` both prove, `lane`
  takes 3,615 s for 1,847 -- where the symbolic search fails it has
  spent its quarter first. Sokoban 27 showed the worst of it: the whole
  15 s slice went on building mutex diagrams and no image was taken.
  Fixed after the read: the mutex groups are built inside a node
  allowance and the rest left out.
- *Standing:* +101 proven on `base` and +55 on `exact` over the cover,
  at about twice the wall on the easy cells. The count says default; the
  wall says not at a quarter on every task. Not switched on in this
  commit: the relation merging below changes the search enough that the
  share wants reading again first.

**V.2, relations merged across written variables, BUILT 2026-12-09**
(`merge_relations`; `FF_OPT_SYM_MERGE=0` is one written set a relation).
Neighbours of one cost are joined pairwise under the 100,000-node cap,
the narrower widened with frame conditions, until no pair fits. Fixtures
run merged and apart. By hand, both ends, 60 s, every cost the same:

| cell | merged | apart | relations |
|---|---|---|---|
| woodworking-strips 5 | **30.3 s** | unproven | 6 for 481 |
| openstacks-strips 26 | 1.5 s | 5.4 s | 2 for 61 |
| floor-tile 5 | 5.8 s | 14.2 s | 4 for 116 |
| peg-solitaire-strips 29 | 14.0 s | 23.0 s | 2 for 77 |
| snake 5 | 4.9 s | 7.4 s | 27 for 6,612 |
| tidybot 5 | 20.4 s | 6.2 s | 81 for 2,314 |

Woodworking is the first cell of the domain the symbolic search has
proven. Tidybot is a loss, three times over.

**V.2, the merging, READ 2026-12-09 and a WIN at a tenth**
(`sym-merge.tsv`, the 480):

| arm | proven | before the merging | gained | lost | against `exact` (238) |
|---|---|---|---|---|---|
| `b10` (a tenth) | 276 | 272 | 4 | 0 | +39, -1 (snake 2) |
| `lane` (a quarter) | 276 | 277 | 2 | 3 | +42, -4 |

- No cost disagreement. `b10` gains three large openstacks cells and a
  petri-net cell and loses nothing; on the cells it and `exact` both
  prove it takes 1,456 s for 2,193. 180 of its 276 are the symbolic
  search's.
- The quarter gains floor-tile 5 and 6 on the tenth and pays for them
  with genome-edit 11 and 13 and quantum-layout 4, which the A* needs
  the time for. Woodworking does not move on the board: the A* has
  those cells already.
- *Standing:* the lane's configuration is now `b10` -- both ends, mutex
  groups, the order, the merging, **a tenth** of the wall, then the A*
  with iPDB: the same count as the quarter at well under half the slice,
  which is the answer to what the boards-whole read said it cost. Being
  read on the other 1,192 cells (`boards-rest-b10.tsv`) before any
  default moves.

**V.2, THE BOARDS WHOLE WITH THE TENTH, READ 2026-12-10**
(`boards-rest-b10.tsv`: the other 1,192 cells, `b10` with the merging,
60 s; beside `boards-rest.tsv`'s three arms and the 480's own tables):

| | `base` (as shipped) | `exact` (A* + iPDB) | `b25`, unmerged | `b10`, merged |
|---|---|---|---|---|
| the 480 | 204 | 238 | 277 | 276 |
| the other 1,192 | 422 | 434 | 450 | 451 |
| **all 1,672** | **626** | **672** | **727** | **727** |

- No cost disagreement between any two arms on any cell.
- On the 1,192, `b10` loses **no cell** `base` or `exact` proves and
  gains 17 on `exact` (elevator 8 in two encodings, termes 5,
  parc-printer, child-snack, hiking and recharging-robots 1 each); 166
  of its 451 are the symbolic search's. Over all 1,672 its one loss to
  `exact` is snake 2.
- Against the quarter: 9 gained (elevator-strips 23 to 26, parc-printer
  14, child-snack 3, and the three the starved read lost -- scanalyzer
  11 and 25, sokoban-strips 27), 8 lost (no-mystery 6, 7, 16, agricola
  3, termes 5, 14, 20, recharging-robots 2): each of the eight is a cell
  the symbolic search proved in 8.6 to 13.3 s, past a 6 s slice, and the
  A* does not prove at all. The slice is a trade, not a dominance.
- *What it costs:* on the cells `exact`, `b25` and `b10` all prove,
  3,054 s, 3,842 s and 2,734 s. The tenth is cheaper than the A* with
  iPDB alone; the quarter's doubling is gone.
- *Standing:* the four proof boards are read whole, which is what the
  default waited for. `b10` is 727 for the shipped 626 with nothing
  `base` proves lost on the 1,192. What a default still owes: (1) the
  cover fixes (`FF_INV=all`) are read by every consumer of the mutex
  groups, satisficing included, so they are switched for the optimal
  route only, not globally; (2) the share is a share of a wall, and a
  run with no wall has none -- the symbolic search then needs a bound
  of its own before the A* gets its turn; (3) the defaulted binary is
  read as `base` against this table before it is called done.

**V.2, THE DEFAULT, BUILT 2026-12-10.** The optimal route runs the
lane's configuration unless told otherwise: the symbolic search from
both ends in a tenth of the wall, then the A* under the iPDB collection,
over the cover with its fixes and exactly-one marks. `FF_OPT_LANE_V=0`
is the route as 0.31 shipped it; `FF_OPT_SYM`, `FF_OPT_SYM_SHARE`,
`FF_OPT_PDB`, `FF_INV`, `FF_PDB_EXACT` each still override their part.
- *Scoped:* the cover fixes are named inside `solve_optimal`, not
  switched in the environment -- no satisficing consumer of the mutex
  groups sees them. A task with a compiled constraint keeps the 0.31
  route (the symbolic search is out of scope there and the iPDB
  collection was not read on one).
- *No wall:* the symbolic search stops after 60 s (`FF_OPT_SYM_SECS`)
  and the iPDB build has 15 s. Neither number is read: every board runs
  under a wall.
- *By hand:* the defaulted binary against the read's (`v2f` with the
  switches) on elevator-strips 23, openstacks-strips 26, termes 5,
  child-snack 3: the same verdicts and costs, the same layers;
  `FF_OPT_LANE_V=0` on elevator-strips 23 is unproven as `base` was.
- *The suite:* 517 pass. Three fixtures pin the A* ladder's own shape
  (`inc_lmcut`, `opt_wall`, the orbit receipt) and now ask for the 0.31
  route by name; nothing else moved.
- *Its own read, 2026-12-10* (`default-480.tsv`, `default-rest.tsv`,
  `default-recheck.txt`; the defaulted binary with no switch, as `base`):
  - **The 480: 276, cell for cell `b10`'s** -- none gained, none lost,
    no cost differs.
  - **The other 1,192 was not read clean and is not counted.** The box
    was loaded through it (load averages 24 to 25, swap mostly used;
    expedition-numeric 3 is recorded unproven at 62 s and takes 13 s by
    hand in the same hour, 3.9 s in `boards-rest-b10.tsv`). Stopped at
    961 cells: 17 of `b10`'s cells lost on them, none gained, no cost
    differs.
  - **In its place, pairs:** those 17, and the 18 unread cells `b10`
    took 2 s or more to prove, each run on the defaulted binary and
    then on the read's (`v2f` with the switches), one at a time. 28
    proven by both (327 s and 333 s), 5 by neither while the load was
    back (scanalyzer-strips 16 and 25, hiking 8, spider 3 and 9), 2 by
    the read's binary alone (scanalyzer 10, termes 17) -- and those two
    again, twice each, alternating, at load 3 to 4: scanalyzer 10 in
    29.6 / 29.7 s against 29.7 / 29.9, termes 17 in 5.0 / 4.9 against
    4.8 / 4.9, the same layers and peak to the node. No cell separates
    the two binaries; the five neither proved are the box's.
  - *Standing:* the default is the configuration that was read. What
    this did not produce is a clean second count on the 1,192, and five
    of its cells (30 to 50 s cells, and hiking 8 at the slice's edge)
    are shown again to be at the mercy of the machine at a 60 s wall.

Open after the default: the eight cells between a tenth and a quarter (a
slice that grows while the search is still closing layers); snake under
the order; tidybot under the merging.

**Kill for the lane:** V.0 finds no cover gain on the unsolved opt cells
→ V.1 and V.2 do not open, and the optimal half is recorded as needing a
different substrate, not a better heuristic.

---

## Lane S — satisficing rungs (opens after the groundwork)

The matrix is the judge: a rung is a candidate only by its unique solves
against the standing eight (oracle 759 of 936; ladder 662). Candidates,
none promised:

- **The side-by-side portfolio under auto threads.** 0.31 scoped it to
  an explicit thread count because it is timing-dependent. The question
  for 0.32 is whether a *deterministic* form exists (evaluation-sliced
  interleaving, `portfolio.rs`'s currency) that keeps the
  identical-plans-at-any-worker-count contract and most of the +79.
- **Red-black, re-read** on Lane V's cover (V.1).
- **A type-based exploration queue** in the LAMA slot (the remaining
  piece of Scorpion Maidu's `hnew` that 0.31 Lane B did not build) —
  check `lama.rs` first; a fixture before a claim.
  **BUILT 2026-12-10, not yet read** (suite 517 green but for
  `lazy_frontier`'s resident-memory fixture, which fails about one run
  in five on a loaded box with or without this change and passes six
  of six alone): `lama.rs` had none; `TypeQueue` buckets open entries
  by (parent's FF h, landmark count, depth) and draws a type, then an
  entry, uniformly from a seeded generator; `FF_LAMA_TYPE=1` pops 64 a
  round beside the 192 preferred and 64 normal (`=<n>` for another
  share). Off, the rung allocates nothing new. Fixtures: a lone entry of
  its type beside ten thousand of another is out within 64 pops; nothing
  is lost and the order repeats. Its matrix read is the claim.
  **A first look, 2026-12-10** (`probes-0.32/lane-s/typeq.py`: the LAMA
  rung alone, 14 hand-picked variants x instances 3 / 8 / 13 / 18, 30 s,
  one cell at a time, on a box that was not quiet; `typeq-64.tsv` the
  first pass at 64 a round, `typeq.tsv` three arms): plain 22 of 56,
  **16 a round 25, 64 a round 25** -- city-car 8 and cave-diving 8 and
  18 gained (cave-diving in under a second where the rung hands down
  unsolved after one), none lost; on the 22 all solve, 16 a round takes
  164 s for 180 and 1.79M evaluations for 2.19M, plans 2,385 steps for
  2,379. The first pass at 64 lost three cells that sat at the wall
  (thoughtful 13, spider 8, snake 3) and paid a fifth more
  evaluations; which cells sit at a 30 s wall moved between the two
  passes (hiking 18, city-car 3 and 8), so the three gained are a
  reason to ask for the night, not a count. `FF_LAMA_TYPE=1` is 16.
  **Owed: the matrix night for `lama` with `FF_LAMA_TYPE=1` as a
  candidate rung, on a quiet box** -- unique solves against the
  standing eight decide it.
  **The night, launched 2026-12-10 17:25** (`lane-s/run-matrix-lamatype.sh`,
  `matrix32-lamatype`: `FF_RUNG_ONLY=lamatype` -- the hatch's name for
  LAMA with the queue at 16 a round -- on the matrix's 1,008 rows, engine
  `de7e3a72801b` frozen, under the supervisor, which waits for the box).
  Read with `matrix-read.py --candidate lamatype`. The rb night took 29 h.
  **The night, READ 2026-12-11** (`lane-s/read-lamatype.py` ->
  `matrix-lamatype-read.txt`; the sweep was stopped at 1,007 of 1,008
  rows, one ipc2018 cell starved by memory pressure through eight
  passes; all 936 cells that carry the eight rungs are read). `lamatype`
  solves **591**; `lama` 547, `lamanov` 636, `driverx` 587, `bfs` 555.
  **15 cells no rung of the eight reaches** (oracle 759 -> 774): caldera
  6, 8, 10, 11, 13, city-car 8, 11, 15 on both tracks, cave-diving 1 on
  both, organic-synthesis 6 and 8. Against `lama`: 56 gained, 12 lost.
  BUT the eight's rows are the 0.31 engine's (`6facbec9163c`) and the
  candidate's a 0.32 engine's, so the night alone cannot say whose a
  cell is. **Attribution, one engine** (`lane-s/attrib.py` ->
  `attrib.tsv`: the 68 gained and lost cells, `FF_RUNG_ONLY=lama` plain
  and with `FF_LAMA_TYPE=16`, 60 s, load 2 to 4): of the 56 gained, **45
  are the queue's** (plain LAMA on the same engine does not solve them),
  10 are the engine's (caldera 3, 4, 6, 8, 10, 11, 13, organic-synthesis
  6 and 8, folding 1: plain solves them too) and 1 neither arm solved
  (tetris-agile 15). Of the 12 lost, **4 are the queue's** (floor-tile 4
  and 6, ricochet-robots 11, settlers 13), 3 both arms solve, 5 neither.
  Of the 15 unique cells **8 are the queue's** (city-car six, cave-diving
  two) and 7 the 0.32 engine's (no other rung has been run on it, so
  those seven are unique only against 0.31's rows). The queue's cells by
  domain: cave-diving 8, city-car 6, caldera-split 3, storage 3, tidybot
  3, ricochet-robots 3, quantum-layout 2, trucks 2, sokoban 3, parking 2,
  pathways 2, and eight singles. **Standing:** on one engine the queue is
  45 for 4 inside the LAMA rung and reaches 8 cells nothing else does;
  it has earned a place. Which place -- on by default in the LAMA slot,
  or a rung of its own -- is the ladder's question and is read on the
  gate, not here. The floor-tile pair is the loss to look at first.
  **In the ladder, a first look 2026-12-11** (`attrib.py --ladder` on
  the 49 cells where the two arms differed, `queue-cells.txt` ->
  `ladder-queue.tsv`; the default ladder plain and with
  `FF_LAMA_TYPE=16`, one thread, 60 s): the plain ladder already solves
  37 of them by another rung. With the queue in its LAMA slot it solves
  **6 more** (cave-diving 1 and city-car 8 and 11, each on both tracks,
  cave-diving in 4 s for 59) and **loses none** -- the four the rung
  lost alone (floor-tile 4 and 6, settlers 13 solved either way;
  ricochet-robots 11 by neither). Six stay unsolved in both: city-car 15
  twice and ricochet-robots 3, 8, 13, which the typed rung reaches alone
  with the whole wall and the slot's share does not, and ricochet 11.
  37 cells both solve: 587 s typed for 644. Not a gate: 49 cells chosen
  because the queue moved them. **Owed and launched 2026-12-11 10:58:
  the ladder A/B on the matrix's 1,008 rows, one engine**
  (`lane-s/run-ladder-typed.sh`: `ladder32-typed` with
  `FF_LAMA_TYPE=16`, then `ladder32-plain`, engine `de7e3a72801b`,
  under the supervisor). It decides the default; the cells lost outside
  these 49 are what it is for.
  **The ladder A/B, READ 2026-12-12** (`lane-s/read-ladder.py` ->
  `ladder-read.txt`; both arms banked all 1,008 rows on engine
  `8a5618f2b26c`, the typed arm across a reboot, every row timed dirty):
  typed **763**, plain **756**, 16 gained, 9 lost. **Rechecked by hand**
  (`attrib.py --ladder --cells ladder-ab-cells.txt` ->
  `ladder-ab-recheck.tsv`, one thread, 60 s, load 3): **13 of the 16 gains
  hold** (city-car 8 cells over both tracks, cave-diving 1 on both in 4 s,
  pipesworld 28, caldera 11, parking-agile 4); **6 of the 9 losses are
  real**: child-snack 11 on both tracks (plain 10 s), pathways 19 (5 s),
  trucks 19 (6 s), rovers 40, settlers 20. The plain ladder solves all
  six in its LAMA slot, which is LAMA-novelty; the queue's 16 pops a round
  spend the slot's quarter of the wall before novelty reaches the plan.
  **Net +7 with six solved cells lost: NOT the default** (`FF_LAMA_TYPE`
  stays opt-in). **Fewer pops a round, READ 2026-12-13**
  (`batch-sweep.py --arms 0,4,8,16` -> `batch-sweep.tsv`, the 25 cells,
  whole ladder, one thread, 60 s, load 1.5; the plain arm matches the
  recheck cell for cell): solved of 25 -- plain 9, 4 a round 12, 8 a
  round 13, 16 a round 17. Fewer pops give back trucks 19, pathways 19,
  rovers 40 and settlers 20, but keep fewer gains (8 a round: city-car 11
  both tracks, 6, 8, parking-agile 4, settlers 17; cave-diving 1 and
  pipesworld 28 are 16's alone) and **child-snack 11 is lost at every
  count, 4 included** -- the queue does not only take the slot's time, it
  changes the novelty search's course. **Negative: no pop count in the
  slot keeps the gains without losing solved cells.** Left: the queue as
  a rung of its own after the slot (plain's cells kept by construction;
  the price is wall taken from the rungs after it), which needs its own
  ladder A/B.
  **The rung, built 2026-12-13** (`FF_LAMATYPE_RUNG=1`, opt-in): after
  the LAMA slot and before the driver, a quarter of the remaining wall
  (`FF_LAMATYPE_WALL_FRAC`), the queue at 16 a round beside the
  NOVELTY-FIRST key (`lama::search_typed_cfg`; `FF_LAMATYPE_NOV=0` for
  plain LAMA's key, the matrix's `lamatype`). The key matters:
  cave-diving-agile 1 is solved by the rung in 164,956 evaluations with
  the novelty key (the slot's typed arm's count) and not at all with
  plain LAMA's (1.48 M evaluations, wall). Owed, when the box is free: the
  25 moved cells by hand (`lane-s/rung-check.py`), then the ladder A/B
  on the 1,008 rows (`lane-s/run-ladder-rung.sh`, rung vs plain2, one
  engine).
  **The 25 by hand, 2026-12-13** (`rung-check.tsv`, 60 s, load ~2):
  **plain 10, rung 18** (the slot at 16 had 17). The rung keeps 10 of
  the slot's 13 real gains -- cave-diving 1 and city-car 10, 11, 18 on
  both tracks, parking-agile 4, pipesworld 28 -- and none of the slot's
  real losses: child-snack 11 both tracks, pathways 19, trucks 19 and
  rovers 40 are solved as plain solves them. It loses settlers 20 and
  data-network 8, both solved by plain at 59.6 s and 58.6 s against the
  60 s wall: the time the rung takes from the driver. City-car 8 and
  caldera 11 are the slot's alone. The ladder A/B is launched
  (`ladder32-rung` then `ladder32-plain2`, engine `ff-3a648ae826de`).
  **The ladder A/B, finished 2026-12-14, read 2026-12-15**
  (`lane-s/read-ladder-rung.py` -> `ladder-rung-read.txt`; both arms all
  1,008 banked, engine blake3 `2afad41f6fd7`): **rung 759, plain 755 --
  11 gained, 7 lost**, and the wall on the 748 both solve 9,986 s
  against 9,500 s (+5%). Gained: cave-diving 1 and city-car 10, 11, 18
  on both tracks, parking 4 on both (the sat one is noise: plain solves
  it in 22 s by hand), pipesworld 28. Lost: data-network 8 and 17,
  settlers 18 and 20, recharging-robots 11, rovers 40, transport-sat 15;
  five of the seven are plain's at 58 s or later. Rovers 40 was kept by
  hand (42.7 s), so it is suspect; data-network 17 (plain 39.9 s) is
  not explained. By board: 2014 +5 on each track, 2018 -4, 2023 -1,
  ipc67 -1, ipc5 level. **The default is NOT decided:** the rung stays
  opt-in. Owed: the 18 moved cells by hand on a quiet box, and a smaller
  `FF_LAMATYPE_WALL_FRAC` (what city-car,
  solved at 58 s, needs of it is not measured).
- **Per-instance rung selection** on cheap features (0.31's "probes
  only") — opens only if the matrix shows the fastest rung predictable
  from ops / facts / goals / variables on held-out domains.

**Band and kill:** written per rung from its matrix read; the standing
kill is 0.17's — budget-edge losses exceed gains.

## Lane K — constraints (28/120; opens after the groundwork)

Two negatives (0.28, 0.29 Lane 3) and a probe scoped twice and never
run. **The probe is this lane's first step and is not optional this
time:** tpp / pipesworld constraints i1–i5 solo — the compiled task's
shape, and whether an `always` / `sometime-before` compiled to an
automaton (Baier, Bacchus & McIlraith, AIJ 2009) gives the landmark
machinery something to see. A lane only if the record names a
mechanism; band and kill written from the probe.

**THE PROBE, RUN 2026-12-11** (engine `de7e3a72801b`, i1 to i5 solo, one
thread, 20 s; by hand while Lane S's ladder A/B held the box, so shapes
and verdicts, not times).

- **tpp-metric-time-constraints, 0 of 5** ("temporal ladder stopped at
  the wall after refilling the temporal node cap to x8"). i1 is two
  trucks, one market, three goods. The domain's block is four families:
  two numeric `at end`, an `always` that keeps two trucks out of one
  market, a `sometime` that makes every truck carry something. Taking
  them out one family at a time, in every combination, changes nothing:
  **i1 fails with NO constraint left in the domain**. It fails on the
  plain `tpp-metric-time` domain too so long as the problem keeps its
  empty `(:constraints (and))`, and with that one line gone it is
  **solved in 0.01 s after 8,267 evaluations -- by the compression
  rung** (11 steps, makespan 4,659); the decision-epoch search beside it
  expires at 221k nodes without a plan. `FF_WALL_DEBUG` names it on the
  first line: "compression rung declined (trajectory constraints)".
  **So the board's 0 of 30 is not the constraints' doing.** The rung
  that solves this family declines any task with a `(:constraints`
  block, an empty one included, and what is left is the search that
  cannot solve plain `tpp-metric-time` beyond one truck either (i5 and
  i8, two trucks: wall).
- **pipesworld-metric-time-constraints, 3 of 5** (i1 to i3 in 0.1 to
  4.5 s). i4 stops at the wall at 6,398 nodes in 14.9 s; i5 gives up in
  0.09 s after 12 nodes with the wall unspent. Its blocks are deadlines
  only (94 `within`, 295 `always-within` over the 20). **Read further
  the same afternoon, and it is the same failure:** i5 gives up at 12
  nodes under ANY block -- one `within`, its deadline at 1,000, an `at
  end` the goal already states, the empty `(and)` -- and with no block
  it is solved in 0.00 s after 470 evaluations by the compression rung
  (18 steps, makespan 8.016). With the rung off (`FF_NO_TCOMPRESS=1`)
  and no block it gives up at 12 nodes again. So the constraints do
  nothing here either: the rung is declined and the decision-epoch
  search cannot plan the non-unitary pipes at all (that it EXHAUSTS a
  solvable task at 12 nodes is a completeness hole of its own, owed a
  look). 0.29 counted 14 of the 20 rows in this shape. What the rung
  cannot promise here is the deadlines: its plan puts b5 on a1 at 7.5
  and the block wants 5.1, and the classical search does not know there
  is a clock. The validator will say how many rows that costs.
- **The four temporal constraint domains by operator** (domain and
  instances together): tpp `always` 46, `sometime-before` 42,
  `always-within` 22, `at-most-once` 20, `sometime` 1; storage-time
  `sometime-before` 106, `within` 20, `always-within` 10, `at-most-once`
  10; trucks-time `within` 176; pipesworld as above.

**The mechanism the record names: the compression rung under
constraints.** Not an automaton for the landmark machinery -- the
classical monitor compile (`constraints::compile`, 0.7) already is one,
and the compressed task is classical. The rung declined constraints
because "a compressed action has no inside for an `always` to look at,
and `within` needs the clock"; but the rung is never trusted on a plan
(`temporal::validate` referees the ORIGINAL pair, timed operators
included, on the laid-out plan), so it can plan under what the classical
search CAN be held to and let the referee say the rest. **Built, not
yet compiled or measured (the box is the A/B's): `FF_TCOMPRESS_TRAJ=1`.**
`tcompress::relax_timed` gives each timed operator its untimed shadow
(`within t f` -> `sometime f`, `always-within t f g` -> `sometime-after
f g`; `hold-*` and soft constraints stay declined, by name), the
compressed pair goes through the classical monitor compile, `TRAJ-END`
is stripped, and the two layouts (left-shifted, then end to end) meet
the validator as before. Fixture `tests/tcompress_traj.rs`: off, the old
decline; on, a `sometime` forces the second truck out and an `always`
keeps the two apart; a `within` that can be met is; one that cannot is a
refusal, never a plan.
**Band:** tpp-metric-time-constraints is 30 rows at 0, storage-time-
constraints 30 more; plain `tpp-metric-time` is "numeric-guidance
residue" for the rung beyond the small instances, so +5 to +15 rows on
`ipc5-constraints` (28 of 120). **Kill:** fewer than +3, or one row of
the 28 lost. An empty `(:constraints (and))` should not be a constraint
to anyone; that is fixed by the same switch and read with it.
**Compiled 2026-12-13**: the fixture passes; by hand (20 s, one
thread, loaded box) tpp i1 goes unsolved -> solved, pipesworld i1 solved
either way; pipesworld i5's shadow plan is found in 0.6 s and both
layouts are refused by the validator (`within` missed) -- the referee
doing its job; tpp i5 is not reached under the shadow in 20 s. **The
read** (`lane-k/run-traj-ab.sh`): the `ipc5-constraints` board whole,
`traj32-on` with `FF_TCOMPRESS_TRAJ=1` then `traj32-plain`, one frozen
engine, under the supervisor.
**The read, 2026-12-13** (`lane-k/read-traj.py` -> `traj-read.txt`;
both arms banked all 120 rows on engine `5ab544991129`, timed dirty, the
user's VM at load 15 to 35): **on 33, plain 28 (+5), none lost** --
tpp-metric-time-constraints 0 -> 5 (i1, i2, i11, i12, i21); pipesworld
3, storage 15, trucks 5, trucks-TIL 5 unchanged. Inside the band (+5 to
+15), clear of the kill: **DEFAULT ON** (`FF_TCOMPRESS_TRAJ=0` is the
hatch back to the decline). **The price:** on the 28 rows both solve the
wall is 103 s against 40 s, all storage; by hand on a quiet box storage
16 11 -> 26 s, 7 5 -> 14 s, 6 7 -> 12 s -- the rung bets first and its
search under the compiled monitor runs at ~400 evaluations a second (16:
5,852 in 15 s, no plan), and where it does find one the ladder's
makespan beats it (7: 45 against 24). Owed: the rung after the ladder,
or a shorter bet, on constrained tasks; and why the monitor-compiled
compressed task evaluates so slowly.
**The order, paid, 2026-12-13** (`b96f199`): on a constrained task the
decision-epoch ladder runs first and the rung (`Bet::Rest`) gets what it
leaves; `FF_TCOMPRESS_TRAJ_FIRST=1` keeps the old bet-first order. By
hand, storage 16/7/6 back to 13/5/8 s and the five tpp gains kept. **The
read** (`lane-k/run-traj-order.sh`, `read-traj-order.py` ->
`traj-order-read.txt`; `traj32-order` against `traj32-off`, the board
whole, one engine `74c6e1af5b08`, both arms all 120 banked): **order 34,
off 28 (+6), none lost** -- tpp 0 -> 6 (i1, i2, i11, i12, i21 and now
i22, 51 s), every other variant unchanged; **wall on the 28 both solve
42 s against 43 s** -- the price is gone. The order STANDS as the
default. Still owed: why the monitor-compiled compressed task evaluates
slowly (tpp past i22 is that wall), and pipesworld's deadlines.

## Lane P — preference points (opens after Lane G)

0.31 Lane E's verdict stands: the points are the **polish's**, and the
cells are a wall-allocation question (grounding 12 s + polish 12 s
against the B&B's share). So this lane reads *after* Lane G moves the
grounding, on the ten pre-registered cells (trucks-simple 6/14/15/16/17,
trucks-qualitative 4/5, tpp-complex 3, openstacks-simple 15/18):
`FF_PREF_POLISH_ROUNDS` / `FF_PREF_POLISH_EVALS` against the B&B's
share; then the 30 coverage points (storage-complex 16 of 20 unsolved,
tpp-complex 12 of 20), which are Lane G's and Lane K's cells as much as
this one's. **Band:** 0.31's — complex 54.1 → 65 of 100, qualitative
64.3 → 72 of 92, simple flat. **Kill:** points flat with the wall
re-split on five of the ten.

---

## Side track — the re-entrant Thinker (`docs/thinker.md`)

Not on the cycle's critical path, by the operator's call. Tier 1
(`spawn_think` / `poll` / `cancel` — days, no search change, unshipped
as of this scoping) may land any time the box is free; tier 2 (the
resumable `step`) waits until the lanes above have stopped moving the
rung loops it has to restructure. Measured in milliseconds per call,
never in rows.

---

## Side track — domain profiles (asked for 2026-12-07; NOT a contest entry)

A domain rarely changes; its problems do. A tool that takes a domain
and a few example problems, finds the settings that run them best, and
writes that down beside the domain, so that similar problems are solved
with it afterwards. The evidence it would work is this file's own: the
winner is decided by the domain (woodworking is the A*'s with pattern
databases, floor-tile and peg-solitaire the symbolic search's,
openstacks the symbolic search forward-only, caldera the grounder
route's).

- **Kept out of the contest space.** No board row, no cut gate and no
  declared measure is ever run with a profile; a profile is used only
  when the caller supplies one. The boards stay the default engine's.
- **The shape.** (1) A static pass that costs no run: is the domain in
  the symbolic search's scope, does the cover gain, are its variables
  exactly-one, does it carry costs / constraints / preferences. (2) A
  race of a small NAMED menu of presets on the examples under a time
  budget -- not an open parameter search (the probes' arms are this
  already). (3) A profile file: the preset chosen, the evidence, and the
  instance sizes it was read on.
- **What it must say and not hide.** Size matters (a setting that wins
  small can lose large): the profile records the sizes it saw and the
  planner says so when a problem is far outside them. In optimal mode
  every preset proves the same cost, so a profile changes only time; in
  satisficing mode it can change plan quality, so the race reports
  quality beside time.
- **Needs first:** a configuration layer (the levers are environment
  switches today), and a menu worth choosing from -- which is what
  Lanes V and S build. Opens after them.

---

## Anti-pots — priced at zero, standing

Everything 0.28–0.31 listed, plus:

- **A lane read on the full sweep that `night32` could have read.** The
  60-hour instrument is for the cut.
- **A pattern-selection or painting change before the cover receipt.**
  0.31 measured the climb on a cover with nothing to climb.
- **A preference-search change before the grounder's seconds move.**
  0.31 measured a schedule on a B&B that never ran.
- **A grounder receipt taken before 0.6.** Seconds that include a
  grounder running past its wall are the defect's.
- **A slice table, again.** Closed by measurement in 0.31.

---

## The order, and where the cut can fall

```
Phase 0 (cut31 closed + published; supervisor; one hash; gate; night32; grounder wall)
   → Lane G  (heap profile → packed CondEff → grounding seconds)      ← cut possible here
   → Lane V  (V.0 cover receipt → V.1 re-reads → V.2 symbolic, each gated)   ← cut possible here
   ── the groundwork ends; the parked pools open ──
   → Lane S  (rungs through the matrix)        ‖  Lane K probe → lane
   → Lane P  (on Lane G's grounder)                                   ← cut possible here
   → the cut
Beside the cycle: the Thinker, tier 1 whenever the box is free.
```

The cut may be taken after Lane G, after Lane V, or at the end, at the
operator's call; what has landed is published as 0.32 and the rest moves
to 0.33's roadmap with its receipts.

## The cut rule

The 32-board `cut32` set, the same instrument, under the Phase 0.2
supervisor; the three declared measures read on it; the cells 0.31.0
lost and every lane's named cells re-run on both engines before any is
named. The baseline is the banked 0.31.0 engine, never a rebuild.
Nothing is published until `main` has it and the pre-flight
(`RELEASING.md`) is green — with a crates.io token newer than
2026-09-29 on the checklist.
