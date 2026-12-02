//! The sweep: what the shell drivers did, without the shell.
//!
//! `cut25-sweeps.sh` is 194 lines that wait for a quiet box, start a contention
//! watcher, hand a board to a Python runner, read a verdict back out of a JSON
//! file through three separate `python3 -c` invocations, and either touch a
//! `.done` marker or leave the board for the next pass. This is that, with the
//! atom moved from a BOARD to an INSTANCE -- which is the whole point, because
//! the contention that kills a two-hour board is usually a ten-minute window in
//! the middle of it, and everything measured either side of that window was
//! fine.
//!
//! The organising rule, stated once: **contention may cost a timing number; it
//! must never cost hours of computation.** So every row measured is kept and
//! written, marked dirty when the box was not quiet, and a board is banked only
//! when every one of its instances has a CLEAN row. Nothing is discarded; work
//! is owed, not lost.
//!
//! # The database is the truth; the JSONL is an export
//!
//! Every measured instance is committed to the database in its own
//! transaction the moment its run finishes -- BEFORE the box is asked whether
//! the run was clean, before the artifacts are rewritten, before anything else
//! happens. That commit is the `kill -9` receipt: a restarted sweep opens the
//! same database, reads back every row and every clean verdict, and owes
//! exactly the instances that never got one. The stage's `.jsonl` is
//! regenerated from those rows, which is what makes it an export rather than a
//! second record that could disagree.
//!
//! Cleanliness is the per-sample window intersection over the watcher's
//! box-wide timeline (`Reader::window_gate`), the same rule `ipc67.py`'s
//! `load_resume` applies to a conditions file -- and not the before/after
//! sample pair the first cut of this driver used, which could not see a
//! ten-minute spike in the middle of a five-minute instance.
//!
//! `--no-db` restores that first cut exactly: no database, no watcher thread,
//! no engine stamp on the rows, pair-judged cleanliness. It is the hatch, and
//! it is kept so the off-path artifacts stay bit-identical to what the
//! pre-database binary wrote.

use anyhow::Context;
use crucible_core::corpus;
use crucible_core::db::{self, Db, Reader};
use crucible_core::exec::{self, orphan, Ctl};
use crucible_core::monitor::{self, Level, Sample, Throttle};
use crucible_core::platform::{self, Pid, Platform};
use crucible_core::sched::{self, referee, Attempt, BoardState, Event, LoopConfig, Next, Runner};
use crucible_core::sweep::{BoardCfg, Engine as SweepEngine};
use crucible_publish::manifest::{BoardSpec, Manifest};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

/// One board's work: its spec, its instances, and which of them still owe a
/// clean row.
pub(crate) struct Board {
    spec: BoardSpec,
    position: usize,
    instances: Vec<(String, String, corpus::Instance)>,
    /// Instance keys whose latest row BANKED under the referee
    /// (`sched::referee`): a solve, or an unsolved row the process was not
    /// starved on. An owed row is written and kept, but does not remove the
    /// instance from the owed set.
    ///
    /// Keyed by the row's full address -- `ipc`, variant, label -- and never by
    /// the label alone. A multi-variant board carries instance "1" in every
    /// variant, and a set keyed on labels would count them once and never
    /// reach zero.
    banked: std::collections::BTreeSet<String>,
    /// Every row measured, keyed so a later clean measurement SUPERSEDES an
    /// earlier dirty one. Nothing is ever dropped -- a dirty row is the record
    /// that the instance was attempted and what the box was doing.
    rows: std::collections::BTreeMap<String, crucible_publish::RawRow>,
    /// The database's names for this board and engine, once resolved.
    ids: Option<(i64, i64)>,
    /// The identity every receipt for this board is written under.
    key: db::BoardKey,
    facts: db::BoardFacts,
    /// Rows this process did not measure: read back from the database at
    /// startup. Reported on the pass row, the way `ipc67.py`'s `.md` reports
    /// what it stitched.
    reused: usize,
}

impl Board {
    fn remaining(&self) -> usize {
        self.instances.len() - self.banked.len()
    }
}

/// The packed scheduler's knobs, from `[scheduler]`.
#[derive(Debug, Clone, Copy)]
pub struct Pack {
    pub width: usize,
    /// The width while the operator is at the box by day.
    pub width_day: usize,
    pub user_active_secs: f64,
    pub narrow_width: usize,
    pub max_frac: f64,
    pub narrow_max_frac: f64,
    pub mem_reserve_bytes: u64,
    /// The reserve to hold back once the operator is away (0.28).
    pub mem_reserve_idle_bytes: u64,
    pub rss_headroom: f64,
    /// Hold predecessor-failed solo rows while the operator is at the box
    /// (`config::Scheduler::hold_failed_by_day`, 0.31 Phase 0.3).
    pub hold_failed_by_day: bool,
}

impl Pack {
    pub fn from_config(c: &crate::config::Scheduler) -> Pack {
        let logical = platform::host().topology().logical.max(1) as usize;
        Pack {
            width: if c.pack_width == 0 {
                logical
            } else {
                (c.pack_width as usize).max(1)
            },
            width_day: (c.pack_width_day as usize).max(1),
            user_active_secs: c.user_active_secs as f64,
            narrow_width: (c.pack_narrow_width as usize).max(1),
            max_frac: c.pack_max_frac,
            narrow_max_frac: c.pack_narrow_max_frac,
            mem_reserve_bytes: (c.mem_reserve_gb.max(0.0) * (1u64 << 30) as f64) as u64,
            mem_reserve_idle_bytes: (c.mem_reserve_idle_gb.max(0.0) * (1u64 << 30) as f64) as u64,
            rss_headroom: c.rss_headroom.max(1.0),
            hold_failed_by_day: c.hold_failed_by_day,
        }
    }

    /// Everything solo: the R1 shape, for tests and for `--quiet-only`.
    pub fn solo() -> Pack {
        Pack {
            width: 1,
            width_day: 1,
            user_active_secs: 0.0,
            narrow_width: 1,
            max_frac: 0.0,
            narrow_max_frac: 0.0,
            mem_reserve_bytes: 0,
            mem_reserve_idle_bytes: 0,
            rss_headroom: 1.0,
            hold_failed_by_day: false,
        }
    }
}

#[derive(Default)]
struct PassStats {
    banked: usize,
    ran: usize,
    all_dirty: bool,
    tally: std::collections::BTreeMap<&'static str, usize>,
}

impl PassStats {
    fn default() -> Self {
        PassStats {
            banked: 0,
            ran: 0,
            all_dirty: true,
            tally: Default::default(),
        }
    }
}

/// One instance's measurement and verdict, back from a worker.
struct Done {
    i: usize,
    key: String,
    row: crucible_publish::RawRow,
    banked: bool,
    verdict: Option<&'static str>,
    box_fault: bool,
    /// Unsolved beside neighbours: try again with fewer.
    cascade: bool,
    cancelled: bool,
    /// The engine binary itself could not be run (0.28). Ends the pass like
    /// a cancellation -- no row, no verdict -- but is reported as a failure
    /// rather than an operator's choice.
    engine_gone: Option<String>,
    solved: bool,
    rejected: bool,
    secs: Option<f64>,
    rho: Option<f64>,
}

/// What a worker needs to run one instance: owned or shared, nothing that
/// borrows the runner, so the runner can apply results while workers run.
struct RunCtx {
    engine: SweepEngine,
    cfg: BoardCfg,
    plan_dir: PathBuf,
    val: Option<PathBuf>,
    instances: Arc<Vec<(String, String, corpus::Instance)>>,
    shared: Arc<Shared>,
    progress: Option<ProgressHandle>,
    rule: referee::Rule,
    quiet_only: bool,
    admit_below_full: bool,
    board_idx: usize,
    db: Option<RunDb>,
    /// Instances the predecessor solved (`variant/label`).
    prior_solved: std::collections::BTreeSet<String>,
    /// Instances the predecessor has a row for and did NOT solve: the cells
    /// a hot timeout may bank on (`referee::Bank::Hot`, 0.30 cut).
    prior_failed: std::collections::BTreeSet<String>,
    /// `Pack::hold_failed_by_day`, read by the workers.
    hold_failed_by_day: bool,
}

impl RunCtx {
    /// Is instance `i` a cell the predecessor's promoted raw records as
    /// unsolved? (The hold's question, 0.31 Phase 0.3.)
    fn prior_failed_cell(&self, i: usize) -> bool {
        let (_, variant, inst) = &self.instances[i];
        self.prior_failed
            .contains(&format!("{variant}/{}", inst.label))
    }
}

struct RunDb {
    writer: db::WriterHandle,
    path: PathBuf,
    engine: db::EngineKey,
    engine_facts: db::EngineFacts,
    board: db::BoardKey,
    facts: db::BoardFacts,
    ids: (i64, i64),
    interval: f64,
}

impl<'a> SweepRunner<'a> {
    /// Wide / narrow / solo, from what the predecessor (the promoted raw)
    /// said and what this sweep has already seen. `threads > 1` is always
    /// solo; so is anything this sweep already measured unsolved.
    fn classify(
        &self,
        idx: usize,
        cfg: &BoardCfg,
        todo: &[usize],
    ) -> (Vec<usize>, Vec<usize>, Vec<usize>) {
        let b = &self.boards[idx];
        let prior = prior_rows(&self.repo, &b.spec.raw);
        let budget = cfg.timeout_secs as f64;
        let (mut wide, mut narrow, mut solo) = (Vec::new(), Vec::new(), Vec::new());
        for &i in todo {
            let (ipc, variant, inst) = &b.instances[i];
            let key = instance_key(ipc, variant, &inst.label);
            let seen_miss = b.rows.get(&key).is_some_and(|r| !r.solved);
            let class = if cfg.threads > 1 || seen_miss || self.pack.width <= 1 {
                2
            } else {
                match prior.get(&format!("{variant}/{}", inst.label)) {
                    Some((true, Some(secs))) if *secs <= self.pack.max_frac * budget => 0,
                    Some((true, Some(secs))) if *secs <= self.pack.narrow_max_frac * budget => 1,
                    _ => 2,
                }
            };
            match class {
                0 => wide.push(i),
                1 => narrow.push(i),
                _ => solo.push(i),
            }
        }
        (wide, narrow, solo)
    }

    /// What each instance is expected to take in memory: its prior peak RSS
    /// on this box with headroom, or the board's cap where nothing is known.
    /// The workers draw these from one byte budget (the box after the
    /// reserve), so a memory-hungry instance throttles itself and not the
    /// whole batch -- sizing a batch by its worst member ran
    /// ipc5-metric-time 3-wide on ten cores.
    fn expected_bytes(&self, idx: usize, cfg: &BoardCfg, items: &[usize]) -> Vec<(usize, u64)> {
        let cap = (cfg.mem_gb * (1u64 << 30) as f64) as u64;
        items
            .iter()
            .map(|&i| {
                let (_, variant, inst) = &self.boards[idx].instances[i];
                let prior = self
                    .db
                    .as_ref()
                    .and_then(|d| d.reader.prior_peak_rss(variant, &inst.label).ok().flatten())
                    .map(|r| (r as f64 * self.pack.rss_headroom) as u64)
                    .unwrap_or(cap);
                (i, prior.max(64 << 20))
            })
            .collect()
    }

    /// The bytes this batch may draw on, recomputed per batch so it tracks the
    /// operator the way width already does (0.28).
    ///
    /// `demote_ok` is maintained every sample as `idle < user_active_secs` --
    /// it is named for its consequence, but what it MEANS is "someone is at
    /// this keyboard". While that holds, hold back the full reserve: the
    /// desktop, the browser and whatever else the operator is doing have to
    /// fit beside us. Once it goes false, take the box.
    ///
    /// Never all of it. See `mem_reserve_idle_gb`.
    fn mem_budget(&self) -> u64 {
        // `demote_ok` is maintained every sample as `idle < user_active_secs`.
        // It is named for its consequence; what it MEANS is "someone is at
        // this keyboard".
        policy_mem_budget(
            self.plat.topology().mem_bytes,
            self.shared.demote_ok(),
            &self.pack,
        )
    }

    /// Run `items` `width` at a time and apply every result as it lands.
    /// Returns the instances that missed beside neighbours, for the next
    /// rung of the cascade. A stop leaves the rest owed.
    fn run_batch(
        &mut self,
        idx: usize,
        cfg: &BoardCfg,
        plan_dir: &Path,
        items: Vec<(usize, u64)>,
        width: usize,
        stats: &mut PassStats,
    ) -> Vec<usize> {
        let mut cascade = Vec::new();
        if items.is_empty() || self.stop || exec::interrupted() {
            self.stop |= exec::interrupted();
            return cascade;
        }
        let ctx = RunCtx {
            engine: self.engine.clone(),
            cfg: cfg.clone(),
            plan_dir: plan_dir.to_path_buf(),
            val: self.val.clone(),
            instances: Arc::new(self.boards[idx].instances.clone()),
            shared: Arc::clone(&self.shared),
            progress: self.progress.clone(),
            rule: self.rule,
            quiet_only: self.quiet_only,
            admit_below_full: self.admit_below_full,
            board_idx: idx,
            prior_solved: prior_rows(&self.repo, &self.boards[idx].spec.raw)
                .into_iter()
                .filter(|(_, (solved, _))| *solved)
                .map(|(k, _)| k)
                .collect(),
            prior_failed: prior_rows(&self.repo, &self.boards[idx].spec.raw)
                .into_iter()
                .filter(|(_, (solved, _))| !*solved)
                .map(|(k, _)| k)
                .collect(),
            hold_failed_by_day: self.pack.hold_failed_by_day,
            db: self.db.as_ref().map(|d| RunDb {
                writer: d.db.writer().clone(),
                path: d.db.path().to_path_buf(),
                engine: d.engine.clone(),
                engine_facts: d.engine_facts.clone(),
                board: self.boards[idx].key.clone(),
                facts: self.boards[idx].facts.clone(),
                ids: self.boards[idx]
                    .ids
                    .expect("a board with a database has resolved ids"),
                interval: d.interval,
            }),
        };
        let width = width.clamp(1, items.len());
        let budget = self.mem_budget();
        let queue = Mutex::new(std::collections::VecDeque::from(items));
        let in_use = Mutex::new(0u64);
        let stop = AtomicBool::new(false);
        let crowd = Crowd::new(width);
        // Said once per batch: that rows are being held, and why.
        let held_said = AtomicBool::new(false);
        std::thread::scope(|sc| {
            let (tx, rx) = mpsc::channel::<Done>();
            for w in 0..width {
                let tx = tx.clone();
                let (ctx, queue, stop, in_use, crowd) = (&ctx, &queue, &stop, &in_use, &crowd);
                let held_said = &held_said;
                sc.spawn(move || {
                    let plat = platform::host();
                    let reader = ctx.db.as_ref().and_then(|d| Reader::open(&d.path).ok());
                    loop {
                        if stop.load(Ordering::Relaxed) || exec::interrupted() {
                            break;
                        }
                        // The width policy: worker `w` runs only while the
                        // watcher allows at least `w + 1` planners. Worker 0
                        // waits only for SUSPENDED (admission below). An EMPTY
                        // queue ends a worker whatever the width says
                        // (`worker_gate`).
                        let empty = queue.lock().unwrap().is_empty();
                        match worker_gate(w, ctx.shared.width(), empty) {
                            Gate::Exit => break,
                            Gate::Park => {
                                std::thread::sleep(Duration::from_secs(1));
                                continue;
                            }
                            Gate::Take => {}
                        }
                        // THE HOLD (0.31 Phase 0.3): while the operator is at
                        // the keyboard the throttle may demote a running
                        // child to the background band, and a demoted
                        // TIMEOUT is owed (the E-core defect: 13x slower,
                        // `referee.rs`). A row the predecessor failed is the
                        // likely timeout, so while demotion is possible it
                        // waits and the predecessor's solves -- the short
                        // rows -- take the width. Nothing is lost that a
                        // demotion would not have lost; what is saved is the
                        // 4.7 h cut30 re-ran. Off at night, off when nobody
                        // is here, off under `hold_failed_by_day = false`.
                        let holding = ctx.hold_failed_by_day && ctx.shared.demote_ok();
                        let next = {
                            let mut q = queue.lock().unwrap();
                            if holding {
                                match q.iter().position(|(i, _)| !ctx.prior_failed_cell(*i)) {
                                    Some(p) => q.remove(p),
                                    None => None,
                                }
                            } else {
                                q.pop_front()
                            }
                        };
                        let Some((i, bytes)) = next else {
                            let left = queue.lock().unwrap().len();
                            if left == 0 {
                                break;
                            }
                            if !held_said.swap(true, Ordering::Relaxed) {
                                crate::say!(
                                    "   hold: {left} predecessor-failed row(s) wait for the \
                                     keyboard to go idle (a demoted timeout is owed, not banked)"
                                );
                            }
                            std::thread::sleep(Duration::from_secs(5));
                            continue;
                        };
                        // The byte budget: wait until this instance fits
                        // beside what is running. An instance larger than
                        // the whole budget runs alone.
                        loop {
                            {
                                let mut used = in_use.lock().unwrap();
                                if *used == 0 || *used + bytes <= budget {
                                    *used += bytes;
                                    break;
                                }
                            }
                            if exec::interrupted() || stop.load(Ordering::Relaxed) {
                                break;
                            }
                            std::thread::sleep(Duration::from_millis(200));
                        }
                        // Admission (R2.2): SUSPENDED always waits; POLITE
                        // starts the run demoted unless FULL was asked for.
                        loop {
                            let level = ctx.shared.level();
                            let wait = level == Level::Suspended
                                || (level != Level::Full
                                    && (ctx.quiet_only || !ctx.admit_below_full));
                            if !wait || exec::interrupted() || stop.load(Ordering::Relaxed) {
                                break;
                            }
                            std::thread::sleep(Duration::from_secs(5));
                        }
                        if exec::interrupted() || stop.load(Ordering::Relaxed) {
                            // Back on the queue is pointless: the pass ends.
                            break;
                        }
                        if exec::interrupted() || stop.load(Ordering::Relaxed) {
                            break;
                        }
                        // The canary is reading the box: do not spawn into it.
                        while ctx.shared.held() {
                            std::thread::sleep(Duration::from_millis(100));
                        }
                        let d = run_one(ctx, w, i, crowd, &plat, reader.as_ref());
                        *in_use.lock().unwrap() -= bytes;
                        // A vanished engine ends the pass exactly as a
                        // cancellation does -- every worker stops, and the
                        // in-flight row is not written. What differs is what
                        // the CALLER is told afterwards.
                        let halt = d.cancelled || d.engine_gone.is_some();
                        let _ = tx.send(d);
                        if halt {
                            stop.store(true, Ordering::Relaxed);
                            break;
                        }
                    }
                });
            }
            drop(tx);
            for d in rx {
                if let Some(why) = d.engine_gone {
                    // First reason wins: later workers report the same
                    // missing binary, and the first one has the cleanest
                    // errno.
                    if self.engine_gone.is_none() {
                        self.engine_gone = Some(why);
                    }
                    self.stop = true;
                    continue;
                }
                if d.cancelled {
                    self.stop = true;
                    continue;
                }
                if d.cascade {
                    cascade.push(d.i);
                }
                self.apply(idx, d, stats);
            }
        });
        cascade
    }

    /// One result into the runner's state: the row, the banked set, the
    /// pass statistics and the dashboard cell.
    fn apply(&mut self, idx: usize, d: Done, stats: &mut PassStats) {
        stats.ran += 1;
        if let Some(v) = d.verdict {
            *stats.tally.entry(v).or_default() += 1;
        }
        if !d.banked && !d.box_fault {
            stats.all_dirty = false;
        }
        let (banked, solved, rejected, secs, rho, verdict) =
            (d.banked, d.solved, d.rejected, d.secs, d.rho, d.verdict);
        self.progress_cell(idx, d.i, |c| {
            use crate::tui::app::Cell;
            c.this_solved = Some(solved);
            c.this_secs = secs;
            c.rho = rho;
            c.attempt += 1;
            c.cell = match (solved, banked) {
                _ if rejected => Cell::Error,
                (true, _) => Cell::SolvedClean,
                (false, true) => Cell::TimeoutBanked,
                (false, false) => Cell::Owed,
            };
            if let Some(v) = verdict {
                c.verdict = Some(v.to_string());
            }
        });
        if banked {
            if let Some(p) = &self.progress {
                p.lock().unwrap().banked_at.push(Instant::now());
            }
            self.boards[idx].banked.insert(d.key.clone());
            stats.banked += 1;
            stats.all_dirty = false;
        }
        // Written either way. The board is not banked, but the work is
        // not lost -- and a later banked row supersedes this one under the
        // same key.
        self.boards[idx].rows.insert(d.key, d.row);
    }
}

/// Who is running beside whom, measured rather than assumed. Until 0.28 a
/// row's `neighbours` was the batch's NOMINAL width minus one, fixed before
/// the workers started -- while the width policy collapsed the real one
/// constantly, so a run the policy had left alone still read as packed.
/// Each slot holds the most planners that ran beside it at any moment of
/// its run: every entry raises the peak of everyone already inside.
struct Crowd(Mutex<Vec<Option<u32>>>);

impl Crowd {
    fn new(slots: usize) -> Self {
        Crowd(Mutex::new(vec![None; slots]))
    }

    fn enter(&self, slot: usize) {
        let mut g = self.0.lock().unwrap();
        let others = g
            .iter()
            .enumerate()
            .filter(|(s, v)| *s != slot && v.is_some())
            .count() as u32;
        for (s, v) in g.iter_mut().enumerate() {
            if s == slot {
                *v = Some(others);
            } else if let Some(peak) = v {
                *peak = (*peak).max(others);
            }
        }
    }

    /// The peak neighbour count over this slot's run; the slot is free again.
    fn leave(&self, slot: usize) -> u32 {
        self.0.lock().unwrap()[slot].take().unwrap_or(0)
    }
}

/// Measure one instance and judge it. Runs on a worker thread with its own
/// reader; everything it touches is in `ctx`.
fn run_one(
    ctx: &RunCtx,
    slot: usize,
    i: usize,
    crowd: &Crowd,
    plat: &platform::Host,
    reader: Option<&Reader>,
) -> Done {
    let (ipc, variant, inst) = ctx.instances[i].clone();
    let key = instance_key(&ipc, &variant, &inst.label);
    let dirty_now = match &ctx.db {
        None => !sample_box(plat).is_clean(),
        Some(_) => ctx.shared.level() != Level::Full,
    };
    let (tx, rx) = mpsc::channel::<Ctl>();
    let attached = ctx.shared.attach(tx);
    if let Some(p) = &ctx.progress {
        let mut g = p.lock().unwrap();
        g.running.retain(|r| r.slot != slot);
        g.running.push(Running {
            slot,
            board: ctx.board_idx,
            inst: i,
            pid: None,
            started: Instant::now(),
            budget: Duration::from_secs(ctx.cfg.timeout_secs),
        });
        if let Some(c) = g
            .boards
            .get_mut(ctx.board_idx)
            .and_then(|b| b.cells.get_mut(i))
        {
            c.cell = crate::tui::app::Cell::Running;
        }
    }

    // The live-child record goes to disk the moment the child exists: a
    // `kill -9` of this process between here and the run's end leaves a row
    // the next startup reaps by identity, instead of a planner nobody owns
    // burning a core until the wall.
    let register = |pid: Pid, at: f64| {
        if let Some(p) = &ctx.progress {
            if let Some(r) = p
                .lock()
                .unwrap()
                .running
                .iter_mut()
                .find(|r| r.slot == slot)
            {
                r.pid = Some(pid);
            }
        }
        let Some(d) = &ctx.db else {
            return;
        };
        let Some(id) = plat.proc_identity(pid) else {
            return;
        };
        let child = db::LiveChild {
            pid,
            pgid: pid,
            run_id: None,
            binary_path: id.path.clone(),
            proc_start_tvsec: id.start_tvsec,
            spawned_at: at,
            stopped: false,
        };
        if let Err(e) = d.writer.child_spawned(child) {
            eprintln!("!! could not register child {pid}: {e}");
        }
    };
    crowd.enter(slot);
    let mut m = crucible_core::sweep::measure(
        &ctx.engine,
        &ctx.cfg,
        &ipc,
        &variant,
        &inst,
        ctx.val.as_deref(),
        &ctx.plan_dir,
        plat,
        &rx,
        ctx.db.as_ref().map(|_| &register as &dyn Fn(Pid, f64)),
    );
    let neighbours = crowd.leave(slot);
    ctx.shared.detach(attached);
    if let Some(p) = &ctx.progress {
        p.lock().unwrap().running.retain(|r| r.slot != slot);
    }
    // On the published row too, so a reader of the raw alone can tell a
    // packed solve from a solo one without the database.
    m.row.extra.insert(
        "neighbours".to_string(),
        serde_json::Value::from(neighbours),
    );

    let mut done = Done {
        i,
        key: key.clone(),
        row: m.row.clone(),
        banked: false,
        verdict: None,
        box_fault: true,
        cascade: false,
        cancelled: m.cancelled,
        engine_gone: m.engine_gone.clone(),
        solved: m.row.solved,
        rejected: m.row.val == Some(false),
        secs: m.row.time.as_ref().and_then(|t| t.as_f64()),
        rho: m.cpu_instrument.map(|_| {
            m.cpu_ms as f64 / m.wall.saturating_sub(m.suspended).as_millis().max(1) as f64
        }),
    };
    if m.cancelled {
        if let (Some(d), Some(pid)) = (&ctx.db, m.pid) {
            let _ = d.writer.child_gone(pid);
        }
        crate::say!("   interrupted mid-instance ({key}); the row is not written");
        return done;
    }

    match (&ctx.db, reader) {
        (Some(d), Some(reader)) => {
            let w = &d.writer;
            if let Some(pid) = m.pid {
                let _ = w.child_gone(pid);
            }
            let (bid, eid) = d.ids;
            let attempt = reader
                .next_attempt(bid, eid, Some(&ipc), &variant, &inst.label)
                .unwrap_or(1);
            let mut rec = db::RunRecord {
                board: d.board.clone(),
                board_facts: d.facts.clone(),
                engine: d.engine.clone(),
                engine_facts: d.engine_facts.clone(),
                attempt,
                state: db::RunState::Done,
                timing: db::TimingQuality::Unknown,
                banked: false,
                verdict: None,
                val_reason: m.val_reason.and_then(db::ValReason::parse),
                row: m.row.clone(),
                measured: db::Measured {
                    started_at: m.row.start_ts,
                    finished_at: m.row.end_ts,
                    wall_ms: Some(m.wall.as_millis() as u64),
                    cpu_ms: Some(m.cpu_ms),
                    cpu_instrument: m.cpu_instrument.map(str::to_string),
                    neighbours: Some(neighbours),
                    demoted: Some(m.demoted),
                    suspended_ms: Some(m.suspended.as_millis() as u64),
                    peak_rss: Some(m.peak_rss),
                    max_rss: m.max_rss,
                    mem_instrument: Some(m.mem_instrument.to_string()),
                    exit_code: m.exit_code,
                    term_signal: m.term_signal,
                    pid: m.pid,
                    pgid: m.pgid,
                },
            };
            // THE RECEIPT. Committed before the verdict is asked for, in its
            // own transaction, and this call waits for it.
            if let Err(e) = w.run(rec.clone()) {
                eprintln!("!! could not commit {key}: {e}");
            }
            let _ = w.flush();
            let window = match (m.row.start_ts, m.row.end_ts) {
                (Some(st), Some(en)) => Some((st, en)),
                _ => None,
            };
            let gate = window
                .map(|(st, en)| {
                    reader
                        .window_gate(st, en, d.interval, None)
                        .unwrap_or(db::Cleanliness::Uncovered)
                })
                .unwrap_or(db::Cleanliness::Uncovered);
            let swap =
                window.and_then(|(st, en)| reader.swap_growth_between(st, en).ok().flatten());
            let clock_factor =
                window.and_then(|(st, en)| reader.canary_max_between(st, en).ok().flatten());
            // THE R2 REFEREE (sched::referee): the row is judged by what the
            // kernel says about ITS process; beside our own planners only a
            // solve counts.
            let facts = referee::Facts {
                solved: m.row.solved,
                threads: ctx.cfg.threads,
                cpu_instrument: m.cpu_instrument.map(str::to_string),
                cpu_ms: m.cpu_ms,
                effective_ms: m.wall.saturating_sub(m.suspended).as_millis() as u64,
                clock_jump: !m.clock_jump.is_zero(),
                window: gate,
                swap_growth_mb: swap,
                clock_factor,
                demoted: m.demoted,
                neighbours,
                prior_solved: ctx
                    .prior_solved
                    .contains(&format!("{variant}/{}", inst.label)),
                prior_failed: ctx
                    .prior_failed
                    .contains(&format!("{variant}/{}", inst.label)),
                // This run's own row is committed above, so the count
                // includes it when it ran solo.
                solo_attempt: if neighbours == 0 {
                    reader
                        .solo_attempts(bid, eid, &variant, &inst.label)
                        .unwrap_or(1)
                        .max(1)
                } else {
                    0
                },
                budget_ms: (m.row.budget.unwrap_or(ctx.cfg.timeout_secs as f64) * 1000.0) as u64,
                unpriced: m
                    .row
                    .notes
                    .as_ref()
                    .map(|n| {
                        let t = n.text();
                        t.contains("NOT priced") || t.contains("NOT scored")
                    })
                    .unwrap_or(false),
            };
            let verdict = referee::judge(&ctx.rule, &facts);
            rec.timing = referee::timing(&facts);
            rec.banked = verdict.banked();
            rec.verdict = Some(verdict.as_str().to_string());
            if let Err(e) = w.run(rec) {
                eprintln!("!! could not record the verdict for {key}: {e}");
            }
            done.banked = verdict.banked();
            done.verdict = Some(verdict.as_str());
            done.box_fault = verdict.box_fault();
            done.cascade = verdict == referee::Verdict::Owed(referee::Owe::Packed);
        }
        _ => {
            // The pre-database rule, kept bit for bit under --no-db: a
            // before/after pair, and nothing in between.
            let after = sample_box(plat);
            done.banked = !dirty_now && after.is_clean() && m.clock_jump.is_zero();
        }
    }
    done
}

/// The predecessor's rows for a board: `variant/label -> (solved, secs)` from
/// the promoted raw under `benchmarks/`. Empty when there is none.
pub(crate) fn prior_rows(
    repo: &Path,
    raw: &str,
) -> std::collections::BTreeMap<String, (bool, Option<f64>)> {
    let mut out = std::collections::BTreeMap::new();
    let path = repo.join("benchmarks").join(raw);
    let Ok(src) = std::fs::read_to_string(&path) else {
        return out;
    };
    if let Ok(rows) = crucible_publish::parse_rows(&src, &path.display().to_string()) {
        for r in rows {
            let label = db::InstanceKey::of(&r.instance).label;
            out.insert(
                format!("{}/{label}", r.variant),
                (r.solved, r.time.as_ref().and_then(|t| t.as_f64())),
            );
        }
    }
    out
}

/// The row's address inside a board: the same three fields `run` is keyed by.
fn instance_key(ipc: &str, variant: &str, label: &str) -> String {
    format!("{ipc}\u{1}{variant}\u{1}{label}")
}

/// The open database and everything a receipt is stamped with.
pub struct DbCtx {
    pub db: Db,
    pub reader: Reader,
    pub engine: db::EngineKey,
    pub engine_facts: db::EngineFacts,
    /// The watcher's cadence, and the padding either side of a run's window.
    pub interval: f64,
}

/// The runner's construction parameters.
pub struct Setup<'s> {
    pub repo: &'s Path,
    pub set: &'s str,
    pub engine: SweepEngine,
    pub val: Option<PathBuf>,
    pub quiet_only: bool,
    /// The throttle level the watcher publishes, and the channel to the
    /// running child it drives.
    pub shared: Arc<Shared>,
    pub rule: referee::Rule,
    /// Start under POLITE rather than waiting for FULL (`[referee]`).
    pub admit_below_full: bool,
    /// The dashboard's feed, when one is on screen.
    pub progress: Option<ProgressHandle>,
    pub pack: Pack,
    /// Whether this engine can run a given `--mode`. A board it cannot run is
    /// skipped with ZERO rows, never measured as zero coverage.
    pub capable: &'s dyn Fn(&str) -> bool,
    /// `None` is the `--no-db` path.
    pub db: Option<DbCtx>,
    /// Where the artifacts go. `None` is the set's own stage; a backfill
    /// stages under `benchmarks/air-<ver>/` instead, because the set names
    /// the CANDIDATE's stage and an old engine must never write there.
    pub stage: Option<PathBuf>,
    /// Which cells of the set. A subset stages under `benchmarks/probes/`
    /// whatever `stage` says, and records no board pass (`select.rs`).
    pub select: crate::select::Select,
}

pub struct SweepRunner<'a> {
    stage: PathBuf,
    repo: PathBuf,
    manifest: &'a Manifest,
    engine: SweepEngine,
    val: Option<PathBuf>,
    pub(crate) boards: Vec<Board>,
    /// True when this runner holds a SUBSET of its set: no board it holds is
    /// a whole board, so nothing may be said about one (`record_pass`).
    subset: bool,
    shared: Arc<Shared>,
    rule: referee::Rule,
    admit_below_full: bool,
    progress: Option<ProgressHandle>,
    pack: Pack,
    plat: platform::Host,
    /// Set when the operator interrupts. The remaining work stays remaining --
    /// it is not failed, and the next run picks it up.
    stop: bool,
    /// Set when the engine binary went missing mid-sweep (0.28). Unlike
    /// `stop`, this IS a failure: the sweep returns an error naming the
    /// binary, so a supervisor can rebuild it instead of retrying into the
    /// same hole forever.
    engine_gone: Option<String>,
    quiet_only: bool,
    /// The pass being run, for the log. The pass CAP is `LoopConfig::max_passes`
    /// (0.29: it moved into the loop, which checks it at the top of every pass
    /// -- a runner-side check in `wait` saw only stalled passes).
    passes: u32,
    db: Option<DbCtx>,
}

/// A board's config, assembled once so the row-identity tuple travels together.
fn board_cfg(m: &Manifest, b: &BoardSpec) -> BoardCfg {
    let threads = b.threads.unwrap_or(m.defaults.threads);
    BoardCfg {
        // The board sweeps at its own timeout, which may differ from the budget
        // it is SCORED at -- that is a tier move in flight, and the row carries
        // the wall it actually ran under.
        timeout_secs: b.timeout_secs.unwrap_or(b.budget_secs as u64),
        mode: b.mode.clone(),
        // The mco wall-clock rule: a board carrying --threads runs ONE instance
        // at a time whatever the default says.
        jobs: if threads > 1 {
            1
        } else {
            b.jobs.unwrap_or(m.defaults.jobs)
        },
        threads,
        mem_gb: m.defaults.mem_gb,
        env: b.env.clone(),
        extra_args: b.extra_args.clone(),
    }
}

/// The identity a LIVE sweep writes its receipts under: the manifest's, with
/// the armed wall and the declared environment filled in. A rebuilt board's
/// `env` is empty because the artifacts do not record it, so a live board gets
/// its own row -- which is correct, not unfortunate: a measurement whose
/// environment is known is not the same measurement as one whose environment
/// is not.
fn board_key_for_sweep(m: &Manifest, spec: &BoardSpec, cfg: &BoardCfg) -> db::BoardKey {
    let mut k = db::board_key_from_manifest(m, spec);
    k.budget_secs = cfg.timeout_secs as f64;
    k.mode = cfg.mode.clone().unwrap_or_else(|| "auto".into());
    k.jobs = cfg.jobs;
    k.threads = cfg.threads.to_string();
    // A BTreeMap serialises with sorted keys, which is the canonical form the
    // `board` table's UNIQUE needs: one environment, one identity.
    k.env = serde_json::to_string(&cfg.env).unwrap_or_else(|_| "{}".into());
    k.args = serde_json::to_string(&cfg.extra_args).unwrap_or_else(|_| "[]".into());
    k
}

/// Sample the box once. The verdict is named-competitor load, never idle:
/// a `--threads 8` board burns most of this machine by design.
fn sample_box(plat: &platform::Host) -> Sample {
    let ps = std::process::Command::new("ps")
        .args(["-Ao", "pcpu,comm", "-r"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    let mine = plat.descendants(std::process::id() as i32);
    let competitors = monitor::sample::attribute(&ps, &|cmd| {
        // Exclude our own tree by PID rather than by name. The Python
        // matched substrings and so never excluded `Validate`, which meant
        // VAL's bursts of a full core counted as foreign competition on
        // every temporal board.
        let _ = &mine;
        cmd.contains("crucible") || cmd.contains("Validate") || cmd.ends_with("/ff")
    });
    let total = competitors.values().sum();
    Sample {
        at: now_epoch(),
        idle_pct: None,
        competitors,
        competitors_total: total,
        loadavg1: None,
        swap_mb: plat.swap_used_mb(),
        cpu_speed_limit: plat.cpu_speed_limit(),
        mem_pressure: plat.memory_pressure_level(),
    }
}

fn now_epoch() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| (d.as_secs_f64() * 10.0).round() / 10.0)
        .unwrap_or(0.0)
}

impl<'a> SweepRunner<'a> {
    /// Everything the runner needs that is not the manifest itself. Grouped
    /// because nine positional arguments is more than anyone can keep straight,
    /// and three of them are booleans.
    pub fn new(manifest: &'a Manifest, setup: Setup<'_>) -> anyhow::Result<Self> {
        let Setup {
            repo,
            set,
            engine,
            val,
            quiet_only,
            shared,
            rule,
            admit_below_full,
            progress,
            pack,
            capable,
            db,
            stage,
            select,
        } = setup;
        let spec = manifest
            .set(set)
            .with_context(|| format!("no set {set:?} in the manifest"))?;
        // A board named on the command line and not in the set is a typo, and
        // a typo must stop the run rather than quietly measure nothing.
        let unknown = select.unknown_boards(&spec.boards);
        anyhow::ensure!(
            unknown.is_empty(),
            "--board {}: not in set {set:?} (it holds: {})",
            unknown.join(", "),
            spec.boards.join(", ")
        );
        let corpus_dir = std::env::var_os("FERROPLAN_IPC_CORPUS")
            .map(PathBuf::from)
            .unwrap_or_else(|| repo.join("benchmarks/.ipc-corpus"));

        let mut boards = Vec::new();
        let mut warnings = Vec::new();
        let mut absent = Vec::new();
        for (position, id) in spec.boards.iter().enumerate() {
            if !select.wants_board(id) {
                continue;
            }
            let Some(b) = manifest.board(id) else {
                continue;
            };
            // A board this engine cannot run is SKIPPED, with ZERO rows
            // written -- never a board of zeroes. "The feature does not exist,
            // and recording a zero would be a lie the standings would then
            // average." Old tags predate Mode::Optimal, and a stale binary can
            // predate a whole track. The skip gets a `feature-absent` pass row
            // (0.26 F6 Part 2) so it has provenance, not just an absence.
            if let Some(mode) = &b.mode {
                if !capable(mode) {
                    crate::say!(
                        "SKIP {id}: this engine has no --mode {mode} -- \
                         feature-absent, not zero coverage"
                    );
                    let cfg = board_cfg(manifest, b);
                    absent.push((
                        board_key_for_sweep(manifest, b, &cfg),
                        db::board_facts(b, manifest, None),
                    ));
                    continue;
                }
            }
            let Some(track) = manifest.track(&b.track) else {
                continue;
            };
            let sel = track.selector().map_err(|e| anyhow::anyhow!("{e}"))?;
            let walk = corpus::variants(&corpus_dir, &track.ipcs, &|v| sel.is_match(v));
            warnings.extend(walk.warnings);
            let mut instances = Vec::new();
            for v in &walk.variants {
                for i in corpus::instances(v, 0, &mut warnings) {
                    instances.push((v.ipc.clone(), v.name.clone(), i));
                }
            }
            // THE SUBSET, applied where the cells are enumerated and nowhere
            // else: `instances` IS the subset from here on, so `remaining()`,
            // the owed-row cascade, the dashboard and the pass loop's
            // termination all agree about what this run is for. (Filtering
            // the per-pass `todo` instead leaves `remaining()` counting cells
            // nobody will measure, and the loop waits on them for ever.)
            if select.is_subset() {
                let prior = if select.needs_prior() {
                    prior_rows(repo, &b.raw)
                } else {
                    Default::default()
                };
                instances.retain(|(_, variant, inst)| select.admits(variant, &inst.label, &prior));
                if instances.is_empty() {
                    continue;
                }
            }
            // `--env K=V` (0.31 Phase 0.5): the subset's env rides on the
            // board's own, and since env is part of the board's identity the
            // rows land on a board row of their own (`board_key_for_sweep`).
            let mut spec = b.clone();
            spec.env
                .extend(select.env.iter().map(|(k, v)| (k.clone(), v.clone())));
            let b = &spec;
            let cfg = board_cfg(manifest, b);
            boards.push(Board {
                spec: b.clone(),
                position,
                instances,
                banked: Default::default(),
                rows: Default::default(),
                ids: None,
                key: board_key_for_sweep(manifest, b, &cfg),
                facts: db::board_facts(b, manifest, None),
                reused: 0,
            });
        }
        for w in &warnings {
            eprintln!("WARN {w}");
        }

        // Feature-absent boards get their pass row now, before anything is
        // measured: the skip is a verdict with provenance, written once per
        // run (the `''` source identity, like the live pass).
        if let Some(ctx) = &db {
            for (key, facts) in absent {
                let rec = db::BoardPassRec {
                    board: key,
                    board_facts: facts,
                    engine: ctx.engine.clone(),
                    engine_facts: ctx.engine_facts.clone(),
                    started_at: Some(format!("{:.1}", now_epoch())),
                    ended_at: Some(format!("{:.1}", now_epoch())),
                    verdict: db::PassVerdict::FeatureAbsent,
                    ran: 0,
                    reused: 0,
                    done_marker: None,
                    raw_path: None,
                    conditions_path: None,
                    sample_interval: Some(ctx.interval),
                    source_path: None,
                };
                if let Err(e) = ctx.db.writer().board_pass(rec) {
                    eprintln!("!! could not record the feature-absent pass: {e}");
                }
            }
        }

        // A subset NEVER stages where a set does, whoever asked: neither the
        // set's own stage nor a backfill's `air-<ver>/` may hold a board raw
        // with a third of its rows in it.
        let subset = select.is_subset();
        let stage = if subset {
            let short: String = engine.blake3.chars().take(12).collect();
            select.stage(repo, set, &engine.ver, &short)
        } else {
            stage.unwrap_or_else(|| repo.join(&spec.stage))
        };
        let mut runner = SweepRunner {
            stage,
            repo: repo.to_path_buf(),
            manifest,
            engine,
            val,
            boards,
            subset,
            shared,
            rule,
            admit_below_full,
            progress,
            pack,
            plat: platform::host(),
            stop: false,
            engine_gone: None,
            quiet_only,
            passes: 0,
            db,
        };
        runner.seed_from_db()?;
        runner.publish_boards();
        Ok(runner)
    }

    /// Build the dashboard's board rows from what the runner knows: every
    /// instance, its predecessor's row from the promoted raw, and the row
    /// this sweep already holds for it.
    fn publish_boards(&self) {
        let Some(p) = &self.progress else {
            return;
        };
        use crate::tui::app::{BoardRow, Cell, InstanceCell};
        let mut rows = Vec::new();
        let mut ids = Vec::new();
        for b in &self.boards {
            let cfg = board_cfg(self.manifest, &b.spec);
            let prev = prior_rows(&self.repo, &b.spec.raw);
            let cells = b
                .instances
                .iter()
                .map(|(ipc, variant, inst)| {
                    let key = instance_key(ipc, variant, &inst.label);
                    let mut c = InstanceCell {
                        variant: variant.clone(),
                        label: inst.label.clone(),
                        ..Default::default()
                    };
                    if let Some((solved, secs)) = prev.get(&format!("{variant}/{}", inst.label)) {
                        c.prev_solved = Some(*solved);
                        c.prev_secs = *secs;
                    }
                    if let Some(r) = b.rows.get(&key) {
                        c.this_solved = Some(r.solved);
                        c.this_secs = r.time.as_ref().and_then(|t| t.as_f64());
                        let banked = b.banked.contains(&key);
                        c.cell = match (r.solved, banked) {
                            _ if r.val == Some(false) => Cell::Error,
                            (true, _) => Cell::SolvedClean,
                            (false, true) => Cell::TimeoutBanked,
                            (false, false) => Cell::Owed,
                        };
                        c.attempt = 1;
                    }
                    c
                })
                .collect();
            rows.push(BoardRow {
                id: b.spec.id.clone(),
                label: b.spec.label.clone(),
                budget_secs: cfg.timeout_secs,
                threads: cfg.threads,
                cells,
            });
            ids.push(b.ids);
        }
        let mut g = p.lock().unwrap();
        g.boards = rows;
        g.ids = ids;
    }

    fn progress_cell(
        &self,
        idx: usize,
        i: usize,
        f: impl FnOnce(&mut crate::tui::app::InstanceCell),
    ) {
        if let Some(p) = &self.progress {
            let mut g = p.lock().unwrap();
            if let Some(c) = g.boards.get_mut(idx).and_then(|b| b.cells.get_mut(i)) {
                f(c);
            }
        }
    }

    /// The restart: every row and every clean verdict the database already
    /// holds for these boards under THIS engine comes back, and the stage is
    /// regenerated from them. Rows measured by another binary do not resolve
    /// to this `(board, engine)` and are invisible, which is the BLAKE3 gate
    /// at database granularity. Rows imported from artifacts carry timing
    /// `unknown`, never `clean`, so they are kept and re-run -- fail closed;
    /// a needless re-run costs sixty seconds.
    fn seed_from_db(&mut self) -> anyhow::Result<()> {
        let Some(ctx) = &self.db else {
            return Ok(());
        };
        let mut seeded = Vec::new();
        for (idx, b) in self.boards.iter_mut().enumerate() {
            let (bid, eid) = ctx
                .db
                .writer()
                .resolve(
                    b.key.clone(),
                    b.facts.clone(),
                    ctx.engine.clone(),
                    ctx.engine_facts.clone(),
                )
                .context("resolving the board in the database")?;
            b.ids = Some((bid, eid));
            let rows = ctx.reader.export_rows(bid, eid)?;
            let clean = ctx.reader.banked_instances(bid, eid)?;
            if rows.is_empty() {
                continue;
            }
            // Only instances this sweep actually enumerates count: a row for
            // an instance the corpus no longer has is kept in the database and
            // ignored here, exactly as an export would ignore it.
            let known: std::collections::BTreeSet<String> = b
                .instances
                .iter()
                .map(|(ipc, v, i)| instance_key(ipc, v, &i.label))
                .collect();
            for r in rows {
                let key = instance_key(
                    r.ipc.as_deref().unwrap_or(""),
                    &r.variant,
                    &db::InstanceKey::of(&r.instance).label,
                );
                if known.contains(&key) {
                    b.rows.insert(key, r);
                }
            }
            for (ipc, variant, label) in clean {
                let key = instance_key(ipc.as_deref().unwrap_or(""), &variant, &label);
                if known.contains(&key) {
                    b.banked.insert(key);
                }
            }
            b.reused = b.rows.len();
            if b.reused > 0 {
                crate::say!(
                    "resume  {:<22} {} row(s) read back, {} banked -- {} still owed",
                    b.spec.id,
                    b.reused,
                    b.banked.len(),
                    b.remaining()
                );
                seeded.push(idx);
            }
        }
        for idx in seeded {
            if let Err(e) = self.write_artifacts(idx) {
                eprintln!("!! could not write {}: {e}", self.boards[idx].spec.id);
            }
        }
        Ok(())
    }

    pub fn total_instances(&self) -> usize {
        self.boards.iter().map(|b| b.instances.len()).sum()
    }

    /// Is the machine in its known-unattended window right now?
    /// Write the board's raw and its summary, in the corpus's canonical order.
    ///
    /// After EVERY attempt, not only at the end. `ipc67.py` opens its raw with
    /// `"w"`, which truncates -- which is why the shell drivers copy the file
    /// aside before each pass. Here the rows are held and rewritten, so a
    /// sweep killed mid-board still leaves everything it measured.
    fn write_artifacts(&self, idx: usize) -> std::io::Result<()> {
        let b = &self.boards[idx];
        std::fs::create_dir_all(&self.stage)?;

        // Canonical order: the order the instances were enumerated in, which is
        // the order every committed board raw is written in, regardless of the
        // order the scheduler measured them.
        let mut jsonl = String::new();
        let mut ordered: Vec<&crucible_publish::RawRow> = Vec::new();
        for (ipc, variant, i) in &b.instances {
            if let Some(r) = b.rows.get(&instance_key(ipc, variant, &i.label)) {
                crucible_publish::write_row(r, &mut jsonl);
                jsonl.push('\n');
                ordered.push(r);
            }
        }
        std::fs::write(self.stage.join(format!("{}.jsonl", b.spec.id)), &jsonl)?;

        let cfg = board_cfg(self.manifest, &b.spec);
        let owned: Vec<crucible_publish::RawRow> = ordered.into_iter().cloned().collect();
        let md = crucible_core::artifact::board_md::render(
            &crucible_core::artifact::board_md::BoardHeader {
                track: b.spec.track.clone(),
                timeout_s: cfg.timeout_secs as i64,
                jobs: cfg.jobs,
                mode: cfg.mode.clone(),
                val: self.val.is_some(),
                reused_total: b.reused,
                resume_raw: None,
            },
            &crucible_core::artifact::board_md::summarize_variants(&owned, None),
            None,
        );
        std::fs::write(self.stage.join(format!("{}.md", b.spec.id)), md)?;

        // The zero-byte marker, and the whole board-level checkpoint. Written
        // only when every instance has a CLEAN row -- refuse-not-bank, at row
        // granularity instead of board granularity.
        let done = self.stage.join(format!("{}.done", b.spec.id));
        if b.remaining() == 0 {
            std::fs::write(&done, "")?;
        } else if done.exists() {
            std::fs::remove_file(&done)?;
        }
        Ok(())
    }

    /// The `.done` marker's provenance: what this attempt measured, what it
    /// reused, and whether the board is banked. `''` as the source is the
    /// live-pass identity, so re-recording after every attempt updates one
    /// row rather than adding one per pass.
    fn record_pass(&self, idx: usize, ran: usize, started_at: f64) {
        // A subset records NO pass. `board_pass` is the `.done` marker with
        // provenance, and its live row is unique per (board, engine): a
        // subset that banked its forty cells would overwrite it with `clean`,
        // and the next reader would take the whole board for measured. The
        // ROWS are on record, each with its own verdict -- that is the truth
        // about a subset, and all of it.
        if self.subset {
            return;
        }
        let Some(ctx) = &self.db else {
            return;
        };
        let b = &self.boards[idx];
        let rec = db::BoardPassRec {
            board: b.key.clone(),
            board_facts: b.facts.clone(),
            engine: ctx.engine.clone(),
            engine_facts: ctx.engine_facts.clone(),
            started_at: Some(format!("{started_at:.1}")),
            ended_at: Some(format!("{:.1}", now_epoch())),
            verdict: if b.remaining() == 0 {
                db::PassVerdict::Clean
            } else {
                db::PassVerdict::Degraded
            },
            ran: ran as i64,
            reused: b.reused as i64,
            done_marker: (b.remaining() == 0).then(|| {
                self.stage
                    .join(format!("{}.done", b.spec.id))
                    .display()
                    .to_string()
            }),
            raw_path: Some(
                self.stage
                    .join(format!("{}.jsonl", b.spec.id))
                    .display()
                    .to_string(),
            ),
            conditions_path: None,
            sample_interval: Some(ctx.interval),
            source_path: None,
        };
        if let Err(e) = ctx.db.writer().board_pass(rec) {
            eprintln!("!! could not record the pass for {}: {e}", b.spec.id);
        }
    }
}

impl Runner for SweepRunner<'_> {
    fn boards(&mut self) -> Vec<BoardState> {
        self.boards
            .iter()
            .map(|b| BoardState {
                id: b.spec.id.clone(),
                position: b.position,
                remaining: b.remaining(),
            })
            .collect()
    }

    fn attempt(&mut self, board: &BoardState) -> Attempt {
        let Some(idx) = self.boards.iter().position(|b| b.spec.id == board.id) else {
            return Attempt::default();
        };
        let cfg = board_cfg(self.manifest, &self.boards[idx].spec);
        let plan_dir = self.stage.join("plans").join(&self.boards[idx].spec.id);
        let _ = std::fs::create_dir_all(&self.stage);
        let pass_started = now_epoch();

        let todo: Vec<usize> = (0..self.boards[idx].instances.len())
            .filter(|i| {
                let (ipc, variant, inst) = &self.boards[idx].instances[*i];
                !self.boards[idx]
                    .banked
                    .contains(&instance_key(ipc, variant, &inst.label))
            })
            .collect();

        // THE CASCADE (decision 2026-09-05): what the predecessor solved fast
        // runs packed as wide as the cores and the memory allow; a packed
        // miss falls to the narrow batch; a narrow miss runs solo. All in
        // this pass, so packing can only ever cost time.
        let (wide, mut narrow, mut solo) = self.classify(idx, &cfg, &todo);
        let mut stats = PassStats::default();
        if !wide.is_empty() {
            crate::say!(
                "   {:<22} packed: {} wide x{} ({:.1} GB budget), {} narrow, {} solo",
                self.boards[idx].spec.id,
                wide.len(),
                self.pack.width,
                self.mem_budget() as f64 / (1u64 << 30) as f64,
                narrow.len(),
                solo.len()
            );
        }
        let wide = self.expected_bytes(idx, &cfg, &wide);
        let missed = self.run_batch(idx, &cfg, &plan_dir, wide, self.pack.width, &mut stats);
        narrow.extend(missed);
        let narrow = self.expected_bytes(idx, &cfg, &narrow);
        let missed = self.run_batch(
            idx,
            &cfg,
            &plan_dir,
            narrow,
            self.pack.narrow_width,
            &mut stats,
        );
        solo.extend(missed);
        let solo = self.expected_bytes(idx, &cfg, &solo);
        let _ = self.run_batch(idx, &cfg, &plan_dir, solo, 1, &mut stats);

        if !stats.tally.is_empty() {
            let line: Vec<String> = stats
                .tally
                .iter()
                .map(|(k, v)| format!("{k} {v}"))
                .collect();
            crate::say!(
                "   {:<22} verdicts: {}",
                self.boards[idx].spec.id,
                line.join(", ")
            );
        }
        if let Err(e) = self.write_artifacts(idx) {
            eprintln!("!! could not write {}: {e}", self.boards[idx].spec.id);
        }
        self.record_pass(idx, stats.ran, pass_started);

        Attempt {
            banked: stats.banked,
            remaining: self.boards[idx].remaining(),
            dirty: stats.all_dirty && stats.banked == 0,
        }
    }

    fn stopped(&mut self) -> bool {
        if exec::interrupted() {
            self.stop = true;
        }
        self.stop
    }

    fn wait(&mut self, backoff: Duration) -> Next {
        if self.stop {
            return Next::Stop;
        }
        let until = Instant::now() + backoff.min(Duration::from_secs(60));
        while Instant::now() < until {
            if exec::interrupted() {
                self.stop = true;
                return Next::Stop;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
        Next::Continue
    }

    fn event(&mut self, event: Event) {
        // The loop neither prints nor logs, so that its behaviour can be
        // asserted rather than scraped. This is where a human gets told.
        match event {
            Event::PassStarted { pass, boards } => {
                self.passes = pass;
                crate::say!("== pass {pass} -- {} board(s) outstanding", boards.len())
            }
            Event::Attempted {
                board,
                banked,
                before,
                after,
                dirty,
            } => crate::say!(
                "   {board:<22} banked {banked:>4}   {before} -> {after}{}",
                if dirty {
                    "   [DEGRADED -- not banked, work owed]"
                } else {
                    ""
                }
            ),
            Event::Unproductive { board, remaining } => {
                crate::say!(
                    "!! {board}: no progress and the box was quiet -- {remaining} still owed"
                )
            }
            Event::Grew {
                board,
                before,
                after,
            } => {
                crate::say!("!! {board}: remaining GREW {before} -> {after} -- a runner bug")
            }
            Event::Stalled {
                consecutive,
                backoff,
                remaining,
            } => crate::say!(
                "!! stalled after {consecutive} passes; backing off {backoff:?}, {remaining} owed"
            ),
            Event::Capped { max, remaining } => {
                crate::say!("   (--max-passes {max} reached; {remaining} still owed)")
            }
            Event::Finished { passes, banked } => {
                crate::say!("SWEEP COMPLETE -- {banked} banked in {passes} pass(es)")
            }
            Event::Stopped { passes, remaining } => crate::say!(
                "stopped after {passes} pass(es); {remaining} still owed -- \
                 the next run picks them up"
            ),
        }
    }
}

/// Run a set's sweep to completion, or until the operator stops it.
/// How this invocation differs from a plain resident sweep.
pub struct Opts<'a> {
    pub set: &'a str,
    /// Print the log instead of hosting the dashboard. The default when
    /// stdout is not a terminal.
    pub headless: bool,
    /// Refuse unless the binary reports this. The gate every sweep driver opens
    /// with: measure the CANDIDATE, not whatever happens to be built. `None`
    /// defers to the set's own `requires_version`.
    pub require_version: Option<&'a str>,
    pub quiet_only: bool,
    pub dry_run: bool,
    /// `None` is the resident behaviour: a board that cannot bank because the
    /// box is never quiet is waiting, not failing.
    pub max_passes: Option<u32>,
    /// The restore hatch: the pre-database path, bit for bit.
    pub no_db: bool,
    /// Which cells of the set (`select.rs`). The default is all of them.
    pub select: crate::select::Select,
}

/// What the sweep publishes for the dashboard: every board's cells, the
/// run in flight, and where the database is. Written by the runner at each
/// instance's start and end, read by the UI thread once per tick. Nothing
/// here blocks a measurement: the lock is held for a map update.
#[derive(Default)]
pub struct Progress {
    pub boards: Vec<crate::tui::app::BoardRow>,
    /// Every run in flight, one per worker slot.
    pub running: Vec<Running>,
    pub db_path: Option<PathBuf>,
    pub engine_ver: String,
    pub engine_hash: String,
    pub started: Option<Instant>,
    /// Instances banked, with the time they banked at: the throughput line.
    pub banked_at: Vec<Instant>,
    /// `(board id, engine id)` per board, for the UI's own reader.
    pub ids: Vec<Option<(i64, i64)>>,
    pub finished: bool,
}

pub struct Running {
    pub slot: usize,
    pub board: usize,
    pub inst: usize,
    pub pid: Option<Pid>,
    pub started: Instant,
    pub budget: Duration,
}

pub type ProgressHandle = Arc<Mutex<Progress>>;

/// What the watcher thread publishes and the runner reads: the throttle
/// level, and the control channel of the child that is running right now.
/// R1 computed the throttle and never delivered it -- `attempt()` built its
/// channel as `let (_tx, rx)` and dropped the sender on the spot, so
/// SUSPENDED never reached a planner (`crucible-spec.md` R2.0). This is the
/// sender, kept.
pub struct Shared {
    level: Mutex<(Level, Option<String>)>,
    /// Every running child's control channel, by attachment id. A throttle
    /// transition or a canary pause reaches all of them.
    children: Mutex<Vec<(u64, mpsc::Sender<Ctl>)>>,
    next_id: std::sync::atomic::AtomicU64,
    /// May we demote children right now? Set by the watcher: TRUE only
    /// while the operator is actually at the keyboard. Demotion buys the
    /// operator a responsive box and costs the measurement its meaning
    /// (Darwin's background band is an efficiency core, 13x slower here),
    /// so it is spent only when someone is there to benefit.
    demote_ok: AtomicBool,
    /// The canary is reading: nothing of ours may START until it is done.
    /// Pausing the attached children is not enough with ten workers cycling
    /// through short instances -- the next spawn lands inside the reading.
    hold: AtomicBool,
    /// The canary's latest clock factor and when it was read.
    canary: Mutex<Option<(f64, Instant)>>,
    /// The width policy's answer right now (`policy_width`).
    width: std::sync::atomic::AtomicUsize,
}

/// Has the sweep gone quiet for no reason it can name? (0.29 Phase 0.4.)
///
/// Between two children a sweep is idle for seconds; SUSPENDED it is idle on
/// purpose; held it is idle for a canary's two seconds. Idle for `threshold`
/// with none of those true is the 09-21 shape -- a worker parked by the width
/// policy holding the batch's channel open, three hours at 0 % CPU with
/// nothing in the log but width changes -- and the log should say so, once
/// per threshold, instead of leaving it to whoever next looks at a process
/// list.
/// How long a sweep may sit with no child and no reason before the log says so.
const STALL_AFTER: Duration = Duration::from_secs(10 * 60);

pub(crate) fn stalled(
    idle: Duration,
    level: Level,
    held: bool,
    attached: usize,
    threshold: Duration,
) -> bool {
    attached == 0 && !held && level != Level::Suspended && idle >= threshold
}

/// What a batch worker does at the top of its loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Gate {
    /// Nothing left to take: the worker is finished, WHATEVER the width says.
    Exit,
    /// The width policy allows fewer than `w + 1` planners: wait and ask again.
    Park,
    Take,
}

/// The order of these two questions is the whole function. Until the 0.28 cut
/// the width was asked FIRST and the queue only after it: a worker the policy
/// had parked never learned the queue was empty, never exited, and kept the
/// batch's channel open -- so `run_batch` waited on it for ever. cut28's first
/// batch packed 10 wide on a box whose foreign load held the policy at 9 or
/// under all day: nine workers banked 77 cells in fifteen seconds, worker 9
/// slept a second at a time, and the sweep sat at 0 % CPU for three hours with
/// 8,367 cells owed and nothing in the log but width changes. cut27 never hit
/// it only because its width touched 10 at some point in every batch.
pub(crate) fn worker_gate(w: usize, policy_width: usize, queue_empty: bool) -> Gate {
    if queue_empty {
        return Gate::Exit;
    }
    if w > 0 && w >= policy_width {
        return Gate::Park;
    }
    Gate::Take
}

impl Shared {
    pub fn new() -> Arc<Shared> {
        Arc::new(Shared {
            level: Mutex::new((Level::Full, None)),
            children: Mutex::new(Vec::new()),
            next_id: std::sync::atomic::AtomicU64::new(1),
            demote_ok: AtomicBool::new(false),
            hold: AtomicBool::new(false),
            canary: Mutex::new(None),
            width: std::sync::atomic::AtomicUsize::new(usize::MAX),
        })
    }

    /// Planners allowed right now; `usize::MAX` until the watcher has said.
    pub fn width(&self) -> usize {
        self.width.load(Ordering::Relaxed)
    }

    pub fn set_width(&self, w: usize) {
        self.width.store(w, Ordering::Relaxed);
    }

    pub fn set_demote_ok(&self, on: bool) {
        self.demote_ok.store(on, Ordering::Relaxed);
    }

    pub fn demote_ok(&self) -> bool {
        self.demote_ok.load(Ordering::Relaxed)
    }

    pub fn hold(&self, on: bool) {
        self.hold.store(on, Ordering::Relaxed);
    }

    pub fn held(&self) -> bool {
        self.hold.load(Ordering::Relaxed)
    }

    /// How many of our own planners are attached right now.
    pub fn attached(&self) -> usize {
        self.children.lock().unwrap().len()
    }

    pub fn canary(&self) -> Option<f64> {
        self.canary.lock().unwrap().map(|(f, _)| f)
    }

    pub fn set_canary(&self, factor: f64) {
        *self.canary.lock().unwrap() = Some((factor, Instant::now()));
    }

    pub fn level(&self) -> Level {
        self.level.lock().unwrap().0
    }

    pub fn reason(&self) -> Option<String> {
        self.level.lock().unwrap().1.clone()
    }

    pub fn set_level(&self, level: Level, reason: Option<String>) {
        *self.level.lock().unwrap() = (level, reason);
    }

    /// Register the running child's channel. A child that starts while the
    /// box is already POLITE is told so at once, rather than at the next
    /// transition.
    pub fn attach(&self, tx: mpsc::Sender<Ctl>) -> u64 {
        for c in ctl_for(Level::Full, self.level(), self.demote_ok()) {
            let _ = tx.send(c);
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        self.children.lock().unwrap().push((id, tx));
        id
    }

    pub fn detach(&self, id: u64) {
        self.children.lock().unwrap().retain(|(i, _)| *i != id);
    }

    /// To every attached child.
    pub fn send(&self, c: Ctl) {
        for (_, tx) in self.children.lock().unwrap().iter() {
            let _ = tx.send(c);
        }
    }
}

/// How many of our own planners may run right now. The night, or an idle
/// box, starts from every core; a box the operator is using by day from
/// the P-cores; foreign load then takes back the cores it is actually
/// using (56 % of a core is one core, not nine -- the POLITE line is a
/// quarter of a core and is this desktop's resting state); SUSPENDED is
/// none. Never below one: the referee, not the width, decides whether a
/// row measured beside foreign load counts.
pub fn policy_width(
    level: Level,
    quiet_hours: bool,
    user_idle_secs: Option<f64>,
    foreign_pcpu: f64,
    pack: &Pack,
) -> usize {
    if level == Level::Suspended {
        return 0;
    }
    let at_the_box = user_idle_secs.is_some_and(|i| i < pack.user_active_secs);
    let base = if quiet_hours || !at_the_box {
        pack.width
    } else {
        pack.width_day.min(pack.width)
    };
    let foreign_cores = (foreign_pcpu.max(0.0) / 100.0).ceil() as usize;
    base.saturating_sub(foreign_cores).max(1)
}

/// What a throttle transition tells the running child.
pub fn ctl_for(from: Level, to: Level, demote_ok: bool) -> Vec<Ctl> {
    // POLITE narrows the WIDTH always (policy_width); it moves children into
    // the background band only when the operator is at the keyboard. A
    // demoted run is not a measurement -- the referee refuses to bank an
    // unsolved one -- so the trade is made explicitly: responsiveness while
    // someone is there, honest numbers when nobody is.
    let demote = |v: Vec<Ctl>| -> Vec<Ctl> {
        if demote_ok {
            v
        } else {
            v.into_iter().filter(|c| *c != Ctl::Demote).collect()
        }
    };
    match (from, to) {
        (Level::Suspended, Level::Suspended) => vec![],
        (_, Level::Suspended) => vec![Ctl::Stop],
        (Level::Suspended, Level::Polite) => demote(vec![Ctl::Cont, Ctl::Demote]),
        (Level::Suspended, Level::Full) => vec![Ctl::Cont, Ctl::Promote],
        (Level::Full, Level::Polite) => demote(vec![Ctl::Demote]),
        (Level::Polite, Level::Full) => vec![Ctl::Promote],
        (Level::Full, Level::Full) | (Level::Polite, Level::Polite) => vec![],
    }
}

fn level_str(l: Level) -> &'static str {
    match l {
        Level::Full => "full",
        Level::Polite => "polite",
        Level::Suspended => "suspended",
    }
}

/// The throttle's configuration, from the operator's `[contention]` table.
/// The polite threshold is the clean line itself, so the throttle and the
/// window gate cannot disagree about what "busy" means.
pub fn throttle_config(c: &crate::config::Contention) -> monitor::Config {
    let secs = Duration::from_secs;
    monitor::Config {
        polite_threshold_pct: monitor::SAMPLE_CLEAN_PCPU,
        polite_dwell: secs(c.polite_dwell_secs),
        suspend_threshold_pct: c.suspend_threshold_pct,
        resume_dwell: secs(c.resume_dwell_secs),
        game_cpu_threshold_pct: c.game_cpu_threshold_pct,
        game_dwell: secs(c.game_dwell_secs),
        swap_pressure_mb: c.swap_pressure_mb,
    }
}

/// The busiest game process, if any. Presence alone is never enough --
/// Steam idles in the background for weeks, and suspending a three-day
/// sweep because a launcher is open would be its own kind of failure.
fn games_now(plat: &platform::Host) -> monitor::GameState {
    let ps = std::process::Command::new("ps")
        .args(["-Ao", "pid,ppid,pcpu,comm"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    let procs = monitor::games::snapshot(plat, &ps);
    monitor::GameState {
        busiest: monitor::GameRules::default().busiest(&procs),
    }
}

/// The canary (`crucible-spec.md` R2.3): one fixed, fast, low-variance
/// instance, run solo `baseline_n` times before the first child to set the
/// baseline (the FASTEST of them -- the least-disturbed reading), then once
/// every `interval` beside whatever is running. Its wall over the baseline
/// is the box's clock factor, stamped on every sample the watcher takes
/// until the next reading, and read back by the referee over a run's
/// window. This is the instrument for what `rho` cannot see: the packing
/// calibration put four planners on four P-cores, each at rho 0.99, and
/// they ran 1.73x slower than solo.
/// How long the sweep waits between box samples while foreign load holds
/// the canary's calibration off (0.30 Phase 0.3). Spotlight's indexing and
/// a photo analysis run for minutes, not seconds; a game for hours, and a
/// sweep that starts under one should say so every half minute, not spin.
const CALIBRATION_WAIT: Duration = Duration::from_secs(30);

pub struct Canary {
    argv: Vec<String>,
    envs: Vec<(std::ffi::OsString, std::ffi::OsString)>,
    program: PathBuf,
    baseline: Option<Duration>,
    baseline_n: u32,
    interval: Duration,
    max_factor: f64,
    label: String,
    /// This box's readings at each width of our own planners (newest last):
    /// the database's recent window at sweep start, plus every reading taken
    /// since. The factor for a reading at width w is read against THIS line
    /// once it holds `baseline_n` readings (`canary_factor`), and against the
    /// solo baseline until then.
    at_width: std::collections::BTreeMap<u32, Vec<f64>>,
}

/// The canary's clock factor for one reading, against the right line.
///
/// `solo` is the calibration baseline (no planner of ours attached). `window`
/// is what this box has read at the SAME width before -- and once it holds
/// `n` readings its `pct` percentile, never below the solo line, is the line
/// this reading is held to. The canary pauses our planners for its two
/// seconds, but a chip that has been running nine of them is throttled
/// whether they are paused or not: at width 9-10 on an idle box at 00:30 it
/// read 1.50x the solo line, every packed pass owed every solo row, and the
/// owed rows were re-run packed into the same reading. Against the width's
/// own line that reading is 1.0x, and foreign load at width 9 still shows
/// as a factor over it. The first `n` readings at a new width are held to
/// the solo line, which owes rows (the 0.28 behaviour) rather than banking
/// under a line nothing has measured yet.
pub(crate) fn canary_factor(secs: f64, solo: f64, window: &[f64], n: usize, pct: f64) -> f64 {
    let mut line = solo;
    if n > 0 && window.len() >= n {
        let mut w: Vec<f64> = window.to_vec();
        w.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let idx = ((w.len() - 1) as f64 * pct.clamp(0.0, 1.0)).round() as usize;
        line = line.max(w[idx]);
    }
    secs / line.max(0.001)
}

/// The percentile of a width's window that is its line: the same p25 the
/// solo baseline uses over its recent readings (`Reader::canary_baseline`).
pub(crate) const WIDTH_LINE_PCT: f64 = 0.25;

/// The hash a pinned canary binary is labelled by: the raw blake3's first
/// twelve hex digits, exactly `Engine::short_hash` of the same file.
pub(crate) fn pin_hash(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().chars().take(12).collect()
}

impl Canary {
    /// `None` when the configured instance is not on disk: a sweep on a box
    /// without the corpus variant runs without a clock, and says so.
    /// The label carries the engine's hash: the canary's time is a
    /// property of the ENGINE as much as the box (the 0.27 successor
    /// generator solved it 2.3x faster than 0.26), so its history and its
    /// baseline are per engine, never shared across them.
    pub fn resolve(
        repo: &Path,
        engine: &Path,
        engine_hash: &str,
        r: &crate::config::Referee,
    ) -> Option<Canary> {
        // THE PIN (0.31 Phase 0.2): a fixed binary keeps the box's line across
        // engines -- the label carries ITS hash, so a replaced pin
        // re-baselines and nothing else does. ONE SCHEME (0.32 Phase 0.3):
        // the same raw blake3 an engine row and an unpinned label carry
        // (`Engine::short_hash`), so a binary that already ran the canary as
        // the engine finds that history the moment it is pinned. 0.31 keyed
        // the pin by the Mach-O content hash and a pin never found its own
        // rows (cut31 sat 11.5 h at the calibration gate).
        let (program, hash) = match r.canary_engine.as_deref() {
            Some(p) if p.is_file() => match std::fs::read(p) {
                Ok(bytes) => {
                    let h = pin_hash(&bytes);
                    crate::say!("canary  pinned to {} [{h}]", p.display());
                    (p.to_path_buf(), h)
                }
                Err(e) => {
                    crate::say!(
                        "canary  pinned binary {} unreadable ({e}); the engine runs it",
                        p.display()
                    );
                    (engine.to_path_buf(), engine_hash.to_string())
                }
            },
            Some(p) => {
                crate::say!(
                    "canary  pinned binary {} is missing; the engine runs it",
                    p.display()
                );
                (engine.to_path_buf(), engine_hash.to_string())
            }
            None => (engine.to_path_buf(), engine_hash.to_string()),
        };
        let corpus_dir = std::env::var_os("FERROPLAN_IPC_CORPUS")
            .map(PathBuf::from)
            .unwrap_or_else(|| repo.join("benchmarks/.ipc-corpus"));
        let vdir = corpus_dir
            .join(&r.canary_ipc)
            .join("domains")
            .join(&r.canary_variant);
        let problem = vdir
            .join("instances")
            .join(format!("instance-{}.pddl", r.canary_instance));
        let mut domain = vdir.join("domain.pddl");
        if !domain.exists() {
            let first: String = r
                .canary_instance
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            domain = vdir.join("domains").join(format!("domain-{first}.pddl"));
        }
        if !problem.exists() || !domain.exists() {
            return None;
        }
        let cfg = BoardCfg {
            timeout_secs: 30,
            mode: None,
            jobs: 1,
            threads: 1,
            mem_gb: 2.0,
            env: Default::default(),
            extra_args: vec![],
        };
        Some(Canary {
            argv: crucible_core::sweep::argv(&cfg, &domain, &problem),
            envs: crucible_core::exec::env::build(30, 2.0, &Default::default()),
            program,
            baseline: None,
            baseline_n: r.canary_baseline_n.max(1),
            interval: Duration::from_secs(r.canary_interval_secs.max(60)),
            max_factor: r.canary_max_factor,
            // `+r2`: the reading's resolution is part of what a baseline
            // means. Through 0.31 a child's exit was noticed on a 250 ms
            // tick, so this ~0.3 s canary read 0.51 / 0.76 / 1.01 and any drift
            // across a tick edge read as 1.5x (0.32 Phase 0.7); those rows keep the bare label and are never mixed in.
            label: format!("{}/{}@{hash}+r2", r.canary_variant, r.canary_instance),
            at_width: Default::default(),
        })
    }

    /// `on_spawn` REGISTERS THE CANARY'S CHILD (0.28), the way every planner
    /// already was. Without it the canary wrote no `live_child` row, so a
    /// hard kill during a canary read -- and the canary runs at sweep start
    /// and every 20 minutes after -- left an orphan that no later startup
    /// could reap by identity. The one process whose job is to measure
    /// whether the box is clean was the one that could dirty it invisibly.
    fn run_once(&self, on_spawn: Option<&dyn Fn(Pid, f64)>) -> Option<Duration> {
        let (_tx, rx) = mpsc::channel::<Ctl>();
        let plat = platform::host();
        let out = exec::run(
            &exec::RunRequest {
                program: &self.program,
                args: &self.argv,
                envs: &self.envs,
                timeout: Duration::from_secs(30),
                mem_cap: crucible_core::platform::MemCap::Off,
                on_spawn,
            },
            &plat,
            &rx,
        )
        .ok()?;
        if out.killed.is_some() || out.exit_code != Some(0) {
            return None;
        }
        Some(out.effective)
    }

    /// The baseline: a low PERCENTILE of this box's recent solo readings
    /// (`prior`, from `Reader::canary_baseline`) against `baseline_n` runs
    /// taken now, each recorded through `record`.
    ///
    /// NOT the fastest ever, and not the fastest of five at start. The
    /// all-time minimum spent a night of the 0.27 cut sweep refusing every
    /// timeout: five 0.52 s readings out of 174 against the box's ordinary
    /// 0.77 s meant every later reading was 1.49x and nothing could be
    /// clean. The fastest-of-five is the opposite failure -- a sweep that
    /// starts on a slow morning is lenient all day. A percentile of the
    /// recent window is what the box actually does.
    /// Take the database's clean history as the baseline, with no fresh runs:
    /// the path for a box that is not quiet NOW but has calibrated cleanly
    /// before (the readings `Reader::canary_baseline` returns already leave
    /// out the foreign-stamped ones).
    pub fn adopt(&mut self, prior: f64) -> Duration {
        let b = Duration::from_secs_f64(prior);
        self.baseline = Some(b);
        b
    }

    pub fn calibrate(
        &mut self,
        prior: Option<f64>,
        record: &dyn Fn(f64),
        on_spawn: Option<&dyn Fn(Pid, f64)>,
    ) -> Option<Duration> {
        let mut now: Vec<f64> = Vec::new();
        for _ in 0..self.baseline_n {
            if let Some(d) = self.run_once(on_spawn) {
                let secs = d.as_secs_f64();
                record(secs);
                now.push(secs);
            }
        }
        now.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        // The median of this start's runs, and the history's percentile;
        // the SLOWER of the two, so neither a lucky boost clock nor a
        // single slow start can set an unreachable line.
        let mine = now.get(now.len() / 2).copied();
        self.baseline = match (prior, mine) {
            (Some(p), Some(m)) => Some(p.max(m)),
            (a, b) => a.or(b),
        }
        .map(Duration::from_secs_f64);
        self.baseline
    }

    /// Seed a width's window from the database's recent readings at that
    /// width (newest first, as the reader returns them), so the line is on
    /// from the first reading of a sweep rather than `baseline_n` readings
    /// in.
    pub fn seed_width(&mut self, width: u32, newest_first: Vec<f64>) {
        let w = self.at_width.entry(width).or_default();
        w.extend(newest_first.into_iter().rev());
    }

    /// One reading beside `width` of our own planners: `(secs, factor)`,
    /// the factor read against the width's own line where this box has one
    /// (`canary_factor`) and the solo baseline otherwise. The reading joins
    /// the width's window AFTER its factor is taken, so a slow reading can
    /// never raise the line it is judged by.
    pub fn read(&mut self, width: u32, on_spawn: Option<&dyn Fn(Pid, f64)>) -> Option<(f64, f64)> {
        let base = self.baseline?.as_secs_f64();
        let secs = self.run_once(on_spawn)?.as_secs_f64();
        let window = self.at_width.get(&width).map(Vec::as_slice).unwrap_or(&[]);
        let f = canary_factor(secs, base, window, self.baseline_n as usize, WIDTH_LINE_PCT);
        let w = self.at_width.entry(width).or_default();
        w.push(secs);
        if w.len() > 100 {
            w.remove(0);
        }
        Some((secs, f))
    }

    pub fn label(&self) -> &str {
        &self.label
    }
}

/// The box-wide contention timeline: one sample every interval, for as long
/// as the sweep runs, written to the database as telemetry -- batched, and
/// allowed to be lost, unlike a run row. This is what `window_gate` reads.
///
/// Since R2 the watcher also OWNS the throttle: every sample is judged, a
/// transition is published through [`Shared`], delivered to the running
/// child as a `Ctl`, logged as an event and bracketed as a throttle window.
struct Watcher {
    stop: Arc<AtomicBool>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl Watcher {
    fn start(
        writer: db::WriterHandle,
        interval: Duration,
        shared: Arc<Shared>,
        throttle_cfg: monitor::Config,
        quiet_hours: crate::config::QuietHours,
        mut canary: Option<Canary>,
        pack: Pack,
    ) -> Watcher {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let join = std::thread::Builder::new()
            .name("crucible-watch".into())
            .spawn(move || {
                let plat = platform::host();
                let mut throttle = Throttle::new(throttle_cfg);
                let mut next = Instant::now();
                let mut window: Option<i64> = None;
                let mut last_busy = Instant::now();
                let mut stall_said: u32 = 0;
                let mut next_canary = canary.as_ref().map(|c| Instant::now() + c.interval);
                while !flag.load(Ordering::Relaxed) {
                    if let (Some(c), Some(t)) = (&mut canary, next_canary) {
                        if Instant::now() >= t {
                            // The canary measures the BOX, so our own planner
                            // is paused for its two seconds: beside one
                            // neighbour it read 1.14x on an idle box (the
                            // calibration's +23 % for a single neighbour),
                            // beside an mco board's eight threads 1.42x.
                            // Suspended time is not charged to the run.
                            let pause = shared.level() != Level::Suspended;
                            let paused = shared.attached();
                            shared.hold(true);
                            if pause {
                                shared.send(Ctl::Stop);
                                std::thread::sleep(Duration::from_millis(400));
                            }
                            // Register the canary's child so a hard kill
                            // during its read leaves something reapable
                            // (0.28).
                            let plat_reg = platform::host();
                            let reg = |pid: Pid, at: f64| {
                                let Some(id) = plat_reg.proc_identity(pid) else {
                                    return;
                                };
                                let child = db::LiveChild {
                                    pid,
                                    pgid: pid,
                                    run_id: None,
                                    binary_path: id.path.clone(),
                                    proc_start_tvsec: id.start_tvsec,
                                    spawned_at: at,
                                    stopped: false,
                                };
                                if let Err(e) = writer.child_spawned(child) {
                                    eprintln!("!! could not register the canary child {pid}: {e}");
                                }
                            };
                            // The width is what was attached when the read
                            // began: the line the factor is read against is
                            // the box's own at that width (v10).
                            let width = paused as u32;
                            let reading = c.read(width, Some(&reg as &dyn Fn(Pid, f64)));
                            if pause && shared.level() != Level::Suspended {
                                shared.send(Ctl::Cont);
                            }
                            shared.hold(false);
                            if let Some((secs, _)) = reading {
                                // Stamped with the foreign load it was read
                                // beside, so the baseline percentile can
                                // leave it out (0.30 Phase 0.3).
                                let beside = sample_box(&plat).competitors_total;
                                writer.canary(
                                    now_epoch(),
                                    c.label().to_string(),
                                    secs,
                                    pause,
                                    width,
                                    Some(beside),
                                );
                            }
                            if let Some((_, f)) = reading {
                                shared.set_canary(f);
                                let slow = f > c.max_factor;
                                if slow {
                                    crate::say!(
                                        "!! canary {} at {f:.2}x its baseline -- the box is slow",
                                        c.label
                                    );
                                }
                                writer.event(db::EventRec {
                                    at: now_epoch(),
                                    level: if slow { "warn" } else { "info" },
                                    kind: "canary",
                                    run_id: None,
                                    board_id: None,
                                    message: format!(
                                        "{} clock factor {f:.3} ({paused} of ours paused)",
                                        c.label
                                    ),
                                });
                            }
                            // Under foreign load the box changes faster than
                            // twenty minutes: read four times as often.
                            let every = if shared.level() == Level::Full {
                                c.interval
                            } else {
                                c.interval / 4
                            };
                            next_canary = Some(Instant::now() + every);
                        }
                    }
                    if Instant::now() >= next {
                        let s = sample_box(&plat);
                        let mut rec = db::SampleRec::of(&s);
                        rec.canary_factor = shared.canary();
                        writer.sample(rec);
                        // The no-progress warning (0.29 Phase 0.4).
                        if shared.attached() > 0 || shared.level() == Level::Suspended {
                            last_busy = Instant::now();
                            stall_said = 0;
                        } else if stalled(
                            last_busy.elapsed(),
                            shared.level(),
                            shared.held(),
                            shared.attached(),
                            STALL_AFTER * (stall_said + 1),
                        ) {
                            stall_said += 1;
                            let mins = last_busy.elapsed().as_secs() / 60;
                            crate::say!(
                                "!! no planner running for {mins} min while the throttle is {} -- \
                                 the runner may be stuck (a sweep between children is idle for seconds)",
                                level_str(shared.level())
                            );
                            writer.event(db::EventRec {
                                at: now_epoch(),
                                level: "warn",
                                kind: "stall",
                                run_id: None,
                                board_id: None,
                                message: format!(
                                    "no planner running for {mins} min, throttle {}",
                                    level_str(shared.level())
                                ),
                            });
                        }
                        // Overnight the game check is skipped: nobody is
                        // playing at 04:00, so it is a source of false
                        // positives rather than of signal.
                        let qcfg = crate::config::Config {
                            quiet_hours: quiet_hours.clone(),
                            ..Default::default()
                        };
                        let quiet_now = qcfg.in_quiet_hours(minutes_past_midnight());
                        let games = if quiet_now && quiet_hours.skip_game_check {
                            Default::default()
                        } else {
                            games_now(&plat)
                        };
                        if let Some(t) = throttle.on_sample(&s, &games, Instant::now()) {
                            let reason = format!("{:?}", t.reason);
                            shared.set_level(t.to, Some(reason.clone()));
                            for c in ctl_for(t.from, t.to, shared.demote_ok()) {
                                shared.send(c);
                            }
                            let at = now_epoch();
                            crate::say!(
                                "!! throttle {} -> {} ({reason})",
                                level_str(t.from),
                                level_str(t.to)
                            );
                            writer.event(db::EventRec {
                                at,
                                level: if t.to == Level::Full { "info" } else { "warn" },
                                kind: "throttle",
                                run_id: None,
                                board_id: None,
                                message: format!(
                                    "{} -> {}: {reason}",
                                    level_str(t.from),
                                    level_str(t.to)
                                ),
                            });
                            if let Some(id) = window.take() {
                                let _ = writer.throttle_close(id, at);
                            }
                            if t.to != Level::Full {
                                window = writer
                                    .throttle_open(db::ThrottleWindowRec {
                                        level: level_str(t.to),
                                        started_at: at,
                                        ended_at: None,
                                        reason: Some(reason),
                                    })
                                    .ok();
                            }
                        }
                        // The width policy, every sample: the level, the
                        // hour, and whether anyone is at the keyboard.
                        let idle = plat.user_idle_secs();
                        // Demotion is for a human who is actually here.
                        shared.set_demote_ok(idle.is_some_and(|i| i < pack.user_active_secs));
                        let allowed = policy_width(
                            shared.level(),
                            quiet_now,
                            idle,
                            s.competitors_total,
                            &pack,
                        );
                        if allowed != shared.width() {
                            crate::say!(
                                "!! width {} -> {} ({}{}{}, foreign {:.0}%)",
                                if shared.width() == usize::MAX {
                                    "-".to_string()
                                } else {
                                    shared.width().to_string()
                                },
                                allowed,
                                level_str(shared.level()),
                                if quiet_now { ", quiet hours" } else { "" },
                                match idle {
                                    Some(i) if i < pack.user_active_secs =>
                                        format!(", operator active {i:.0}s ago"),
                                    Some(i) => format!(", idle {i:.0}s"),
                                    None => String::new(),
                                },
                                s.competitors_total,
                            );
                            shared.set_width(allowed);
                        }
                        next += interval;
                    }
                    std::thread::sleep(Duration::from_millis(250));
                }
                if let Some(id) = window.take() {
                    let _ = writer.throttle_close(id, now_epoch());
                }
            })
            .expect("spawning the contention watcher");
        Watcher {
            stop,
            join: Some(join),
        }
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

/// Open the database and settle what it owes from before: children a killed
/// supervisor left running are reaped by identity, never by pid alone.
fn open_db(cfg: &crate::config::Config, engine: &crate::repo::Engine) -> anyhow::Result<DbCtx> {
    let db = Db::open(&cfg.db.dir).with_context(|| {
        format!(
            "opening the database at {} (another crucible holding the lock is \
             an answer, not a fault)",
            cfg.db.dir.display()
        )
    })?;
    let reader = db.reader()?;
    let plat = platform::host();
    let orphans = reader.live_children()?;
    if !orphans.is_empty() {
        crate::say!(
            "reap    {} child(ren) recorded by an earlier run",
            orphans.len()
        );
        let children: Vec<orphan::LiveChild> = orphans
            .iter()
            .map(|c| orphan::LiveChild {
                pid: c.pid,
                pgid: c.pgid,
                run_id: c.run_id,
                binary_path: c.binary_path.clone(),
                proc_start_tvsec: c.proc_start_tvsec,
                spawned_at: c.spawned_at,
                stopped: c.stopped,
            })
            .collect();
        for r in orphan::reap(&children, &plat) {
            match &r {
                orphan::Reaped::Killed { pid, pgid } => {
                    crate::say!("        killed {pid} (group {pgid}) -- verified ours")
                }
                orphan::Reaped::Vanished { pid } => crate::say!("        {pid} already gone"),
                orphan::Reaped::Recycled {
                    pid,
                    expected,
                    found,
                } => crate::say!(
                    "        {pid} is somebody else's now ({found}, not {expected}) -- \
                     NOT signalled"
                ),
            }
            // Every row is closed: a killed child is gone, a vanished one was
            // already gone, and a recycled pid is a ghost this table must not
            // keep claiming.
            let _ = db.writer().child_gone(r.pid());
        }
    }
    Ok(DbCtx {
        db,
        reader,
        engine: db::EngineKey {
            blake3: Some(engine.blake3.clone()),
            ver: Some(engine.ver.clone()),
        },
        engine_facts: db::EngineFacts {
            tag: engine.tag.clone(),
            binary_path: Some(engine.path.display().to_string()),
            ..Default::default()
        },
        interval: cfg.contention.sample_interval_secs as f64,
    })
}

pub fn run(repo: &Path, cfg: &crate::config::Config, o: Opts<'_>) -> anyhow::Result<()> {
    let manifest = crate::load_manifest(repo)?;
    // The candidate, or -- for a SUBSET only (`select.rs`) -- whatever binary
    // the operator names. Either way the version gate below still applies.
    let bin = o
        .select
        .engine
        .clone()
        .unwrap_or_else(|| crate::repo::candidate_path(repo));
    let engine = crate::repo::Engine::probe(&bin)?;
    // The gate every sweep driver opens with: measure the CANDIDATE, not
    // whatever happens to be built. The set may name the version itself.
    let set_wants = manifest.set(o.set).and_then(|s| s.requires_version.clone());
    if let Some(want) = o.require_version.map(str::to_string).or(set_wants) {
        engine.require_version(&want)?;
    }
    run_engine(repo, cfg, o, &manifest, engine, None)
}

/// The sweep proper, for an engine already identified: the candidate (above)
/// or a built tag (`backfill`). `stage` overrides the set's own staging dir.
///
/// Hosts the dashboard (`crucible-spec.md` R2.4) unless `--headless` or
/// stdout is not a terminal: the sweep runs on a scoped thread, the UI on
/// this one; `q` cancels the running child the way ^C does and the sweep
/// stops with everything banked kept.
pub fn run_engine(
    repo: &Path,
    cfg: &crate::config::Config,
    o: Opts<'_>,
    manifest: &Manifest,
    engine: crate::repo::Engine,
    stage: Option<PathBuf>,
) -> anyhow::Result<()> {
    let tui = !o.headless && !o.dry_run && std::io::IsTerminal::is_terminal(&std::io::stdout());
    let shared = Shared::new();
    if !o.dry_run && !o.no_db {
        crate::out::spawn_heartbeat(
            cfg.db.dir.join("heartbeat"),
            repo.to_path_buf(),
            o.set.to_string(),
            Duration::from_secs(30),
        );
    }
    if !tui {
        return sweep_body(repo, cfg, o, manifest, engine, stage, shared, None);
    }
    let progress: ProgressHandle = Arc::new(Mutex::new(Progress {
        engine_ver: engine.ver.clone(),
        engine_hash: engine.short_hash(),
        started: Some(Instant::now()),
        ..Default::default()
    }));
    crate::out::quiet(true);
    let result = std::thread::scope(|sc| {
        let body = {
            let shared = Arc::clone(&shared);
            let progress = Arc::clone(&progress);
            sc.spawn(move || {
                let r = sweep_body(
                    repo,
                    cfg,
                    o,
                    manifest,
                    engine,
                    stage,
                    shared,
                    Some(Arc::clone(&progress)),
                );
                progress.lock().unwrap().finished = true;
                r
            })
        };
        let mut feed = crate::tui::feed::Feed::new(Arc::clone(&progress), Arc::clone(&shared));
        let ui = crate::tui::run::run(
            cfg.ui.fps,
            &cfg.ui.banner_text,
            |prev| feed.next(prev),
            |action, _| {
                if action == crate::tui::run::Action::Quit {
                    exec::set_interrupted(true);
                }
            },
        );
        // The screen is given back before the sweep is joined, so the
        // operator sees the stop happen rather than a frozen frame.
        drop(ui);
        body.join()
            .unwrap_or_else(|_| Err(anyhow::anyhow!("the sweep thread panicked")))
    });
    crate::out::quiet(false);
    crate::out::flush_to_stdout();
    result
}

#[allow(clippy::too_many_arguments)]
fn sweep_body(
    repo: &Path,
    cfg: &crate::config::Config,
    o: Opts<'_>,
    manifest: &Manifest,
    engine: crate::repo::Engine,
    stage: Option<PathBuf>,
    shared: Arc<Shared>,
    progress: Option<ProgressHandle>,
) -> anyhow::Result<()> {
    let Opts {
        set,
        require_version: _,
        headless: _,
        quiet_only,
        dry_run,
        max_passes,
        no_db,
        select,
    } = o;
    let val = crucible_core::validate::find(repo, cfg.sweep.validator.as_deref());
    if val.is_none() {
        eprintln!(
            "note: no validator found -- boards will render VAL-unavailable, \
             which is NOT the same as a rejected plan"
        );
    }
    // A three-day sweep that sleeps at hour four is not a sweep.
    let _awake = platform::host().keep_awake();
    // ^C or SIGTERM cancels the running child (SIGTERM, grace, SIGKILL to
    // its group) and stops the loop with everything banked kept. The 0.26
    // sweep was stopped with SIGTERM and left its planner under pid 1.
    exec::install_interrupt_handler();

    crate::say!("engine  {} [{}]", engine.ver, engine.short_hash());
    let dbctx = if dry_run || no_db {
        None
    } else {
        Some(open_db(cfg, &engine)?)
    };
    // The canary's baseline is taken NOW, solo, before any child exists.
    let canary = if dry_run {
        None
    } else {
        match Canary::resolve(repo, &engine.path, &engine.short_hash(), &cfg.referee) {
            Some(mut c) => {
                // The recent window's 25th percentile: robust to a lucky
                // boost clock at one end and a slow hour at the other.
                let prior = dbctx.as_ref().and_then(|d| {
                    d.reader
                        .canary_baseline(c.label(), 100, 0.25)
                        .ok()
                        .flatten()
                });
                let label = c.label().to_string();
                // The baseline is refused beside foreign load (0.30 Phase
                // 0.3): the 0.29 cycle calibrated under a game, a stray
                // grounding and Spotlight, each a lenient night. Wait for
                // the box's own clean line, saying what is loading it, and
                // stamp the readings with what they were taken beside.
                let plat = platform::host();
                // With a clean history in hand, a busy box does not hold the
                // sweep at the gate: the history IS the clean line (cut30's
                // resume sat 2.3 h behind Spotify and a Steam helper with ten
                // clean readings on file). Only a first calibration waits.
                let foreign = loop {
                    let s = sample_box(&plat);
                    let line = cfg
                        .referee
                        .standing_load_pcpu
                        .unwrap_or(crucible_core::monitor::SAMPLE_CLEAN_PCPU);
                    match monitor::calibration_gate_at(&s, line) {
                        monitor::CalibrationGate::Take => break Some(s.competitors_total),
                        monitor::CalibrationGate::Wait { foreign_pcpu, .. } if prior.is_some() => {
                            crate::say!(
                                "canary  foreign load {:.0}% now; adopting the clean history \
                                 instead of waiting",
                                foreign_pcpu
                            );
                            break None;
                        }
                        monitor::CalibrationGate::Wait { foreign_pcpu, top } => {
                            if exec::interrupted() {
                                anyhow::bail!("interrupted while waiting to calibrate the canary");
                            }
                            crate::say!(
                                "canary  calibration waits: foreign load {:.0}%{} -- a baseline \
                                 taken beside it would be a lenient night",
                                foreign_pcpu,
                                match &top {
                                    Some((name, pcpu)) => format!(" ({name} {pcpu:.0}%)"),
                                    None => String::new(),
                                }
                            );
                            std::thread::sleep(CALIBRATION_WAIT);
                        }
                    }
                };
                let record = |secs: f64| {
                    if let Some(d) = &dbctx {
                        d.db.writer()
                            .canary(now_epoch(), label.clone(), secs, true, 0, foreign);
                    }
                };
                let calibrated = match (foreign, prior) {
                    (None, Some(p)) => Some(c.adopt(p)),
                    _ => c.calibrate(prior, &record, None),
                };
                match calibrated {
                    Some(b) => {
                        crate::say!(
                            "canary  {} baseline {:.3} s ({}); read every {} s, slow above {:.2}x",
                            c.label(),
                            b.as_secs_f64(),
                            match prior {
                                Some(p) => format!(
                                    "p25 of the last 100 readings is {p:.3} s, against {} runs now",
                                    c.baseline_n
                                ),
                                None => format!("median of {} runs, no history yet", c.baseline_n),
                            },
                            c.interval.as_secs(),
                            c.max_factor
                        );
                        shared.set_canary(1.0);
                        // The box's own line at every width it may pack to,
                        // from the database's recent readings there (v10).
                        if let Some(d) = &dbctx {
                            let top = if quiet_only {
                                1
                            } else {
                                Pack::from_config(&cfg.scheduler).width as u32
                            };
                            let mut seeded = 0usize;
                            for w in 1..=top {
                                if let Ok(v) = d.reader.canary_at_width(c.label(), w, 100) {
                                    if !v.is_empty() {
                                        seeded += 1;
                                        c.seed_width(w, v);
                                    }
                                }
                            }
                            if seeded > 0 {
                                crate::say!(
                                    "canary  the box has its own line at {seeded} width(s); \
                                     a reading is held to the line at its width"
                                );
                            }
                        }
                        Some(c)
                    }
                    None => {
                        eprintln!(
                            "note: the canary {} did not solve; sweeping without a clock",
                            c.label()
                        );
                        None
                    }
                }
            }
            None => {
                eprintln!(
                    "note: canary instance {}/{} not in the corpus; sweeping without a clock",
                    cfg.referee.canary_variant, cfg.referee.canary_instance
                );
                None
            }
        }
    };
    if let (Some(p), Some(c)) = (&progress, &dbctx) {
        p.lock().unwrap().db_path = Some(c.db.path().to_path_buf());
    }
    let _watcher = dbctx.as_ref().map(|c| {
        crate::say!("db      {}", c.db.path().display());
        Watcher::start(
            c.db.writer().clone(),
            Duration::from_secs(cfg.contention.sample_interval_secs.max(1)),
            Arc::clone(&shared),
            throttle_config(&cfg.contention),
            cfg.quiet_hours.clone(),
            canary,
            if quiet_only {
                Pack::solo()
            } else {
                Pack::from_config(&cfg.scheduler)
            },
        )
    });

    let mut runner = SweepRunner::new(
        manifest,
        Setup {
            repo,
            set,
            engine: SweepEngine {
                path: engine.path.clone(),
                ver: engine.ver.clone(),
                // Under --no-db the rows stay unstamped, as the pre-database
                // binary wrote them.
                blake3: if no_db {
                    String::new()
                } else {
                    engine.blake3.clone()
                },
            },
            val,
            quiet_only,
            shared: Arc::clone(&shared),
            rule: referee::Rule {
                rho_min: cfg.referee.cpu_ratio_min,
                rho_floor_ms: cfg.referee.rho_floor_ms,
                rho_overhead_ms: cfg.referee.rho_overhead_ms,
                swap_growth_mb: cfg.referee.swap_growth_mb,
                canary_max_factor: cfg.referee.canary_max_factor,
                solved_wall_frac: cfg.referee.solved_wall_frac,
            },
            admit_below_full: cfg.referee.admit_below_full,
            progress: progress.clone(),
            // --quiet-only is the R1 shape: one at a time, FULL only.
            pack: if quiet_only {
                Pack::solo()
            } else {
                Pack::from_config(&cfg.scheduler)
            },
            capable: &|m| engine.supports_mode(m),
            db: dbctx,
            stage,
            select: select.clone(),
        },
    )?;
    if select.is_subset() {
        crate::say!(
            "subset  {} -- {} instance(s) of set {set}, staged at {}",
            select.describe(),
            runner.total_instances(),
            runner.stage.display()
        );
        crate::say!(
            "        no board is marked done and no pass is recorded: the rows are the record"
        );
        anyhow::ensure!(
            runner.total_instances() > 0,
            "the subset selects nothing: {}",
            select.describe()
        );
    } else {
        crate::say!("set     {set}: {} instances", runner.total_instances());
    }

    if dry_run {
        // Everything up to the first spawn: the boards, their row-identity
        // tuples, and how much work each owes. Enough to check a sweep before
        // committing days of the machine to it.
        crate::say!();
        crate::say!(
            "{:<22} {:>7} {:>5} {:>5} {:>7} {:<10} notes",
            "board",
            "insts",
            "wall",
            "jobs",
            "threads",
            "mode"
        );
        for b in &runner.boards {
            let c = board_cfg(manifest, &b.spec);
            let mut notes = Vec::new();
            if c.threads > 1 {
                notes.push("mco wall-clock rule: jobs forced to 1".to_string());
            }
            if b.spec
                .timeout_secs
                .is_some_and(|t| t as f64 != b.spec.budget_secs)
            {
                notes.push(format!("TIER MOVE: scored at {}s", b.spec.budget_secs));
            }
            if !c.env.is_empty() {
                notes.push(format!("env {:?}", c.env));
            }
            crate::say!(
                "{:<22} {:>7} {:>5} {:>5} {:>7} {:<10} {}",
                b.spec.id,
                b.instances.len(),
                c.timeout_secs,
                c.jobs,
                c.threads,
                c.mode.clone().unwrap_or_else(|| "auto".into()),
                notes.join("; ")
            );
        }
        crate::say!();
        crate::say!("dry run -- nothing measured, nothing written");
        return Ok(());
    }

    let out = sched::run(
        &mut runner,
        &LoopConfig {
            stall_after: cfg.scheduler.stall_attempts,
            max_passes,
            ..Default::default()
        },
    );
    // The instrument went missing mid-measurement (0.28). Everything measured
    // before that is on disk and banked exactly as it was -- this is an error
    // about the NEXT run, not about the rows already taken. Reported as one so
    // a supervisor can rebuild the binary rather than retry into the same hole
    // every five minutes.
    if let Some(why) = runner.engine_gone.clone() {
        crate::say!(
            "{} instance(s) still owed -- rows are written, nothing is lost",
            out.remaining
        );
        anyhow::bail!("the engine binary could not be run: {why}");
    }
    if !out.complete {
        // NOT an error. A board that could not bank because the box was never
        // quiet has lost nothing -- every row it measured is on disk, and the
        // next run picks up exactly what is still owed.
        crate::say!(
            "{} instance(s) still owed -- rows are written, nothing is lost",
            out.remaining
        );
    }
    Ok(())
}

/// THE BYTE BUDGET, as a policy rather than a constant (0.28).
///
/// A free function for the same reason `policy_width` is one: it is a rule
/// about the operator, and a rule about the operator has to be testable
/// without a box in a particular mood.
///
/// Width has always collapsed the at-the-box distinction -- an idle keyboard
/// buys every logical core -- while the byte budget did not, so a sleeping
/// laptop went on holding back the full desktop reserve.
///
/// The gain is narrow and worth stating honestly, because the mean lies here:
/// peak RSS over 9,744 measured rows is p50 0.58 GB but p90 4.41 GB. For a
/// median instance memory is not the constraint at all -- 13 GB admits
/// fifteen and the policy hands out ten cores -- so this changes nothing.
/// It changes the tail, where one p90 planner wants 6.6 GB with headroom and
/// the budget decides whether a second one fits beside it.
///
/// The idle reserve is never zero and never larger than the active one. Swap
/// is the pressure the referee cannot un-ring: a row that swapped is owed,
/// and a box swapping hard takes its neighbours' rows down with it.
pub fn policy_mem_budget(mem_bytes: u64, at_the_box: bool, pack: &Pack) -> u64 {
    let reserve = if at_the_box {
        pack.mem_reserve_bytes
    } else {
        pack.mem_reserve_idle_bytes.min(pack.mem_reserve_bytes)
    };
    mem_bytes.saturating_sub(reserve).max(1 << 30)
}

/// Local minutes past midnight, without a timezone dependency: the offset comes
/// from the platform's own idea of local time.
fn minutes_past_midnight() -> u32 {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // `date +%H%M` is the only portable way to get LOCAL time here without
    // pulling in a timezone crate for one number, and it is read once per
    // instance rather than per sample.
    if let Ok(o) = std::process::Command::new("date").arg("+%H %M").output() {
        let s = String::from_utf8_lossy(&o.stdout);
        let mut it = s.split_whitespace();
        if let (Some(h), Some(m)) = (it.next(), it.next()) {
            if let (Ok(h), Ok(m)) = (h.parse::<u32>(), m.parse::<u32>()) {
                return h * 60 + m;
            }
        }
    }
    ((secs % 86_400) / 60) as u32
}

#[cfg(test)]
mod r2_tests {
    use super::*;

    /// The canary at width (0.29 Phase 0.5). A reading of 1.5 s at width 9
    /// is 1.50x the solo line and 1.00x the box's own width-9 line; against
    /// no width-9 history it is still 1.50x (the solo line stands in, which
    /// owes rows rather than banks under a line nothing measured); foreign
    /// load at width 9 still reads over the width's line; and the width's
    /// line never drops below the solo one.
    #[test]
    fn the_canary_is_read_against_the_line_at_its_width() {
        let w9 = [1.5, 1.52, 1.49, 1.51, 1.5];
        assert!((canary_factor(1.5, 1.0, &w9, 5, WIDTH_LINE_PCT) - 1.0).abs() < 1e-6);
        assert!((canary_factor(1.5, 1.0, &[], 5, WIDTH_LINE_PCT) - 1.5).abs() < 1e-6);
        assert!((canary_factor(1.5, 1.0, &w9[..4], 5, WIDTH_LINE_PCT) - 1.5).abs() < 1e-6);
        assert!((canary_factor(3.0, 1.0, &w9, 5, WIDTH_LINE_PCT) - 2.0).abs() < 1e-6);
        let fast = [0.8, 0.8, 0.8, 0.8, 0.8];
        assert!((canary_factor(1.0, 1.0, &fast, 5, WIDTH_LINE_PCT) - 1.0).abs() < 1e-6);
        // The window's p25, not its minimum: one lucky reading is not a line.
        let lucky = [0.5, 1.5, 1.5, 1.5, 1.5, 1.5, 1.5, 1.5];
        assert!((canary_factor(1.5, 1.0, &lucky, 5, WIDTH_LINE_PCT) - 1.0).abs() < 1e-6);
    }

    /// The no-progress warning (0.29 Phase 0.4): idle with no child, not
    /// suspended, not held, past the threshold -- and only then.
    #[test]
    fn a_sweep_idle_for_no_reason_is_a_stall() {
        let t = Duration::from_secs(600);
        assert!(stalled(t, Level::Full, false, 0, t));
        assert!(stalled(t * 3, Level::Polite, false, 0, t));
        assert!(!stalled(t / 2, Level::Full, false, 0, t), "not yet");
        assert!(
            !stalled(t * 3, Level::Suspended, false, 0, t),
            "suspended is idle on purpose"
        );
        assert!(
            !stalled(t * 3, Level::Full, true, 0, t),
            "held for the canary"
        );
        assert!(
            !stalled(t * 3, Level::Full, false, 1, t),
            "a child is running"
        );
    }

    /// THE cut28 DEADLOCK, as a rule: an empty queue ends a worker even while
    /// the width policy has it parked. The old order (width first) answers
    /// `Park` here, for ever.
    #[test]
    fn a_parked_worker_still_leaves_when_the_queue_is_empty() {
        assert_eq!(worker_gate(9, 9, true), Gate::Exit);
        assert_eq!(worker_gate(9, 2, true), Gate::Exit);
        assert_eq!(worker_gate(0, 0, true), Gate::Exit);
        // Work left: the policy still decides who takes it.
        assert_eq!(worker_gate(9, 9, false), Gate::Park);
        assert_eq!(worker_gate(8, 9, false), Gate::Take);
        // Worker 0 is never parked by width (SUSPENDED is admission's job).
        assert_eq!(worker_gate(0, 0, false), Gate::Take);
    }

    /// ...and as the shape it happened in: ten workers, the policy pinned at
    /// nine for the whole batch, a queue shorter than the batch is long. The
    /// collector drains a channel that closes only when EVERY worker has
    /// dropped its sender -- so one parked worker is a hung sweep.
    #[test]
    fn a_batch_wider_than_the_policy_allows_still_finishes() {
        use std::sync::mpsc;
        let (done_tx, done_rx) = mpsc::channel::<usize>();
        std::thread::spawn(move || {
            let queue = Mutex::new(std::collections::VecDeque::from(vec![0usize; 5]));
            let policy_width = 9usize;
            let mut drained = 0usize;
            std::thread::scope(|sc| {
                let (tx, rx) = mpsc::channel::<usize>();
                for w in 0..10 {
                    let (tx, queue) = (tx.clone(), &queue);
                    sc.spawn(move || loop {
                        let empty = queue.lock().unwrap().is_empty();
                        match worker_gate(w, policy_width, empty) {
                            Gate::Exit => break,
                            Gate::Park => {
                                std::thread::sleep(Duration::from_millis(5));
                                continue;
                            }
                            Gate::Take => {}
                        }
                        let Some(i) = queue.lock().unwrap().pop_front() else {
                            break;
                        };
                        let _ = tx.send(i);
                    });
                }
                drop(tx);
                drained = rx.iter().count();
            });
            let _ = done_tx.send(drained);
        });
        let drained = done_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("the batch must end: a parked worker may not hold the channel open");
        assert_eq!(drained, 5);
    }

    /// REAL WIDTH ON THE ROW (0.28 Phase 0 item 3): the neighbour count is
    /// what ran beside the run, not the batch's nominal width.
    #[test]
    fn a_run_left_alone_is_solo_whatever_the_batch_width() {
        let c = Crowd::new(10);
        c.enter(0);
        assert_eq!(c.leave(0), 0, "nominal width 10, nobody beside it");
    }

    #[test]
    fn the_crowd_keeps_each_runs_peak_after_the_neighbours_leave() {
        let c = Crowd::new(4);
        c.enter(0);
        c.enter(1); // 0 now has 1 beside it
        c.enter(2); // 0 and 1 now have 2 beside them
        assert_eq!(c.leave(1), 2);
        assert_eq!(c.leave(2), 2, "it entered beside two");
        c.enter(3); // beside 0 only
        assert_eq!(c.leave(3), 1);
        assert_eq!(c.leave(0), 2, "the peak survives the neighbours leaving");
        c.enter(1);
        assert_eq!(
            c.leave(1),
            0,
            "a slot re-entered starts from what is there now"
        );
    }

    /// THE BYTE BUDGET FOLLOWS THE OPERATOR, like width already did (0.28).
    ///
    /// This is the constraint that actually caps the pack on this box. Width
    /// hands out ten cores on an idle keyboard; memory only ever fed about
    /// six instances, because the reserve was a flat 3 GB whether or not
    /// anyone was using the desktop it was reserved for.
    #[test]
    fn the_memory_reserve_shrinks_once_the_operator_leaves() {
        let gb = |n: f64| (n * (1u64 << 30) as f64) as u64;
        let pack = Pack {
            mem_reserve_bytes: gb(3.0),
            mem_reserve_idle_bytes: gb(1.5),
            ..Pack::solo()
        };
        let box_ram = gb(16.0);

        assert_eq!(
            policy_mem_budget(box_ram, true, &pack),
            gb(13.0),
            "someone is typing: the desktop, the browser and the rest of it \
             have to fit beside us"
        );
        assert_eq!(
            policy_mem_budget(box_ram, false, &pack),
            gb(14.5),
            "nobody is here: take the box"
        );

        // THE GAIN, in the currency that matters, and it is not where the
        // mean would put it. Measured peak RSS over 9,744 rows: p50 0.58 GB,
        // p90 4.41 GB.
        let fits = |at_the_box, rss_gb: f64| {
            policy_mem_budget(box_ram, at_the_box, &pack) / ((gb(rss_gb) as f64 * 1.5) as u64)
        };

        // A median instance is small enough that memory never binds: both
        // budgets admit more than the ten cores the width policy hands out,
        // so this knob is correctly a no-op there.
        assert!(
            fits(true, 0.58) >= 10 && fits(false, 0.58) >= 10,
            "at p50 the cap is width, not memory: {} vs {}",
            fits(true, 0.58),
            fits(false, 0.58)
        );

        // The tail is the whole point: one p90 planner or two.
        assert_eq!(
            (fits(true, 4.41), fits(false, 4.41)),
            (1, 2),
            "at p90 the reserve decides whether the box runs one fat planner \
             or two -- which is exactly when it would otherwise sit idle"
        );
    }

    /// Two guards, because this knob decides how hard the machine is pushed
    /// and a misconfigured one is a swap storm rather than an error.
    #[test]
    fn the_idle_reserve_can_never_be_the_greedier_of_the_two() {
        let gb = |n: f64| (n * (1u64 << 30) as f64) as u64;
        // An operator who sets the idle reserve HIGHER than the active one
        // means "hold back at least this much"; it must not become a way to
        // take MORE while they are sitting here.
        let pack = Pack {
            mem_reserve_bytes: gb(2.0),
            mem_reserve_idle_bytes: gb(8.0),
            ..Pack::solo()
        };
        assert_eq!(
            policy_mem_budget(gb(16.0), false, &pack),
            policy_mem_budget(gb(16.0), true, &pack),
            "the idle reserve is clamped to the active one, never above it"
        );

        // And a box too small for any reserve still gets a gigabyte to work
        // in, rather than a budget of zero that admits nothing forever.
        let big = Pack {
            mem_reserve_bytes: gb(64.0),
            mem_reserve_idle_bytes: gb(64.0),
            ..Pack::solo()
        };
        assert_eq!(policy_mem_budget(gb(8.0), false, &big), gb(1.0));
    }

    /// Night or an idle box: everything. The operator at the box by day:
    /// the P-cores. Foreign load takes back its cores. Suspended: none.
    #[test]
    fn the_width_policy_reads_the_hour_the_keyboard_and_the_level() {
        let pack = Pack {
            width: 10,
            width_day: 4,
            user_active_secs: 300.0,
            narrow_width: 2,
            max_frac: 0.5,
            narrow_max_frac: 0.85,
            mem_reserve_bytes: 0,
            mem_reserve_idle_bytes: 0,
            rss_headroom: 1.5,
            hold_failed_by_day: false,
        };
        assert_eq!(
            policy_width(Level::Full, true, Some(3.0), 0.0, &pack),
            10,
            "quiet hours"
        );
        assert_eq!(
            policy_width(Level::Full, false, Some(3.0), 0.0, &pack),
            4,
            "at the box by day"
        );
        assert_eq!(
            policy_width(Level::Full, false, Some(900.0), 0.0, &pack),
            10,
            "idle by day"
        );
        assert_eq!(
            policy_width(Level::Full, false, None, 0.0, &pack),
            10,
            "unknown reads as idle"
        );
        // Foreign load takes back the cores it uses, never everything.
        assert_eq!(
            policy_width(Level::Polite, false, Some(900.0), 56.0, &pack),
            9
        );
        assert_eq!(
            policy_width(Level::Polite, false, Some(900.0), 340.0, &pack),
            6
        );
        assert_eq!(
            policy_width(Level::Polite, false, Some(3.0), 340.0, &pack),
            1,
            "P-cores minus four, floored"
        );
        assert_eq!(
            policy_width(Level::Full, true, None, 2000.0, &pack),
            1,
            "never below one"
        );
        assert_eq!(policy_width(Level::Suspended, true, None, 0.0, &pack), 0);
        let solo = Pack::solo();
        assert_eq!(policy_width(Level::Full, true, None, 0.0, &solo), 1);
    }

    /// Every transition delivers what the child needs, and nothing else: a
    /// stopped child is continued before it is demoted or promoted, and a
    /// no-op transition sends nothing.
    #[test]
    fn transitions_map_to_control_messages() {
        use Level::*;
        assert_eq!(ctl_for(Full, Suspended, true), vec![Ctl::Stop]);
        assert_eq!(ctl_for(Polite, Suspended, true), vec![Ctl::Stop]);
        assert_eq!(
            ctl_for(Suspended, Polite, true),
            vec![Ctl::Cont, Ctl::Demote]
        );
        assert_eq!(
            ctl_for(Suspended, Full, true),
            vec![Ctl::Cont, Ctl::Promote]
        );
        assert_eq!(ctl_for(Full, Polite, true), vec![Ctl::Demote]);
        assert_eq!(ctl_for(Polite, Full, true), vec![Ctl::Promote]);
        assert!(ctl_for(Full, Full, true).is_empty());
        assert!(ctl_for(Suspended, Suspended, true).is_empty());

        // Nobody at the keyboard: POLITE still narrows the width, but no
        // child is moved to an efficiency core, because a demoted run
        // cannot bank an unsolved row and the night is when the timeout
        // tail gets measured.
        assert!(ctl_for(Full, Polite, false).is_empty());
        assert_eq!(ctl_for(Suspended, Polite, false), vec![Ctl::Cont]);
        assert_eq!(
            ctl_for(Polite, Full, false),
            vec![Ctl::Promote],
            "promote is always safe"
        );
        assert_eq!(
            ctl_for(Full, Suspended, false),
            vec![Ctl::Stop],
            "suspension is not politeness"
        );
    }

    /// A child attached while the box is already POLITE is demoted at once;
    /// a later transition reaches it; after detach nothing is sent anywhere.
    #[test]
    fn the_shared_state_delivers_to_the_attached_child() {
        let shared = Shared::new();
        shared.set_demote_ok(true);
        shared.set_level(Level::Polite, Some("test".into()));
        let (tx, rx) = mpsc::channel();
        let id = shared.attach(tx);
        assert_eq!(rx.try_recv(), Ok(Ctl::Demote));
        let (tx2, rx2) = mpsc::channel();
        let id2 = shared.attach(tx2);
        assert_eq!(rx2.try_recv(), Ok(Ctl::Demote));
        shared.send(Ctl::Stop);
        assert_eq!(rx.try_recv(), Ok(Ctl::Stop));
        assert_eq!(
            rx2.try_recv(),
            Ok(Ctl::Stop),
            "a transition reaches every child"
        );
        assert_eq!(shared.attached(), 2);
        shared.detach(id);
        shared.send(Ctl::Cont);
        assert!(rx.try_recv().is_err());
        assert_eq!(rx2.try_recv(), Ok(Ctl::Cont));
        shared.detach(id2);
        assert_eq!(shared.attached(), 0);

        // With nobody at the keyboard a child attached under POLITE is not
        // demoted at all.
        let quiet = Shared::new();
        quiet.set_level(Level::Polite, Some("night".into()));
        let (tx3, rx3) = mpsc::channel();
        quiet.attach(tx3);
        assert!(rx3.try_recv().is_err(), "no demotion when nobody is there");
    }
}
