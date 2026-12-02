//! Where the sweep's narration goes.
//!
//! Headless, `say!` is `println!`. Under the dashboard the alternate screen
//! owns stdout, so the same lines land in a ring the UI thread renders as the
//! log -- and are flushed to stdout when the screen is given back, so a
//! transcript still ends with the same text a headless run prints.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

static QUIET: AtomicBool = AtomicBool::new(false);
static RING: Mutex<VecDeque<(String, String)>> = Mutex::new(VecDeque::new());
const KEEP: usize = 2000;

/// Route `say!` into the ring instead of stdout.
pub fn quiet(on: bool) {
    QUIET.store(on, Ordering::Relaxed);
}

pub fn is_quiet() -> bool {
    QUIET.load(Ordering::Relaxed)
}

fn stamp() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // Local time without a dependency: the offset the platform reports.
    let local = now as i64 + crate::out::tz_offset_secs();
    let s = local.rem_euclid(86_400);
    format!("{:02}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
}

/// The local UTC offset, in seconds, via `localtime_r`.
pub fn tz_offset_secs() -> i64 {
    let t: libc::time_t = 0;
    // SAFETY: a zeroed tm is a valid out-buffer for localtime_r.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: localtime_r with valid pointers (it consults TZ itself).
    unsafe {
        libc::localtime_r(&t, &mut tm);
    }
    tm.tm_gmtoff
}

pub fn say(line: String) {
    if is_quiet() {
        let mut r = RING.lock().unwrap();
        r.push_back((stamp(), line));
        while r.len() > KEEP {
            r.pop_front();
        }
    } else {
        use std::io::Write;
        let mut out = std::io::stdout().lock();
        if writeln!(out, "{line}").and_then(|()| out.flush()).is_err() {
            die_log_gone("stdout refused a line");
        }
    }
}

/// The exit a supervisor restarts on (`EX_IOERR`): the place this process
/// narrates to is gone. cut31's pid 46667 lost its log when the USB volume
/// dropped and came back (stdout and the cwd "revoked"); `println!` panicked
/// its threads one by one and what was left spun for 22 hours as a live
/// process banking nothing (`probes-0.31/cut31/hang-46667.txt`). A sweep
/// that cannot say what it does stops, and launchd starts one that can.
pub const EXIT_LOG_GONE: i32 = 74;

fn die_log_gone(why: &str) -> ! {
    // stderr is usually the same dead file; ignore what it says.
    let _ = std::io::Write::write_all(
        &mut std::io::stderr(),
        format!("!! {why} -- exiting {EXIT_LOG_GONE} so the supervisor restarts the sweep\n")
            .as_bytes(),
    );
    std::process::exit(EXIT_LOG_GONE)
}

/// What is wrong with the ground this process stands on, if anything: a
/// stdout that takes no write, a working directory that no longer resolves,
/// or a repo that is not there. Each is what a dropped volume leaves.
pub fn ground_fault(repo: &std::path::Path) -> Option<String> {
    // SAFETY: fstat on fd 1 with a valid out-buffer; a zero-length write
    // moves nothing and still reaches the file's write op.
    let dead_stdout = unsafe {
        let mut st: libc::stat = std::mem::zeroed();
        libc::fstat(1, &mut st) != 0 || libc::write(1, [0u8; 0].as_ptr().cast(), 0) < 0
    };
    if dead_stdout {
        return Some(format!(
            "stdout is gone ({})",
            std::io::Error::last_os_error()
        ));
    }
    if let Err(e) = std::env::current_dir() {
        return Some(format!("the working directory is gone ({e})"));
    }
    if let Err(e) = std::fs::metadata(repo) {
        return Some(format!("{} is gone ({e})", repo.display()));
    }
    None
}

/// The heartbeat (0.32 Phase 0.2 / 0.7): every `every`, write
/// `<epoch> <pid> <set>` to `path` (on the internal disk, beside the
/// database) and check the ground. A fault that holds for three beats is
/// fatal; a heartbeat that stops is what the agent's watchdog reads -- and
/// what the next session reads instead of a pid.
pub fn spawn_heartbeat(
    path: std::path::PathBuf,
    repo: std::path::PathBuf,
    set: String,
    every: std::time::Duration,
) {
    std::thread::spawn(move || {
        let mut faults = 0u32;
        loop {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let _ = std::fs::write(&path, format!("{now} {} {set}\n", std::process::id()));
            match ground_fault(&repo) {
                Some(why) => {
                    faults += 1;
                    if faults >= 3 {
                        die_log_gone(&why);
                    }
                }
                None => faults = 0,
            }
            std::thread::sleep(every);
        }
    });
}

/// The last `n` lines, oldest first.
pub fn recent(n: usize) -> Vec<(String, String)> {
    let r = RING.lock().unwrap();
    r.iter().rev().take(n).rev().cloned().collect()
}

/// Print everything the ring holds and empty it -- when the dashboard exits.
pub fn flush_to_stdout() {
    let mut r = RING.lock().unwrap();
    for (at, line) in r.drain(..) {
        println!("{at}  {line}");
    }
}

#[macro_export]
macro_rules! say {
    () => {
        $crate::out::say(String::new())
    };
    ($($arg:tt)*) => {
        $crate::out::say(format!($($arg)*))
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 0.32 Phase 0.7(a): healthy ground reads clean; a repo that is not
    /// there is named. (A dead stdout is the receipt in the roadmap -- a
    /// closed pipe ends a headless sweep with `EXIT_LOG_GONE`.)
    #[test]
    fn the_ground_fault_names_a_missing_repo() {
        let here = std::env::current_dir().unwrap();
        assert_eq!(ground_fault(&here), None);
        let gone = here.join("no-such-volume-0.32");
        assert!(ground_fault(&gone).unwrap().contains("is gone"));
    }
}
