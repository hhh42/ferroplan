//! Which planner is being measured, and how to get another one.
//!
//! THE ENGINE'S IDENTITY IS ITS HASH, NOT ITS VERSION STRING. This is the one
//! place crucible deliberately does something the Python does not.
//! `PER-INSTANCE-RETRY.md` names the risk exactly -- "a stitched board must
//! never mix rows from two different `ff` builds" -- and then gates reuse on
//! the `ff --version` string, adding "probably also the git SHA if the binary
//! carries one". It does not. Every dev build of a cycle reports `ff 0.25.0`,
//! so today two different 0.25.0 builds stitch together silently. Under a
//! candidate-driven trigger, where the working-tree binary is rebuilt many
//! times a day, that is the likeliest way this harness would produce a
//! chimeric board. So the resume gate compares BLAKE3, and `ver` is still
//! written into every row for artifact compatibility.
//!
//! THE TRIGGER RUNS THE OTHER WAY FROM THE SPEC. `crucible-spec.md` §4 polls
//! for new tags and sweeps them. But this project sweeps the cut CANDIDATE --
//! an unreleased 0.N.0 working-tree build -- and tags only afterwards, at
//! publish. `cut25-sweeps.sh` refuses to start unless `ff --version` already
//! reports the candidate version. A tag-triggered harness could only ever
//! re-verify history, never gate a cut. So the candidate is the primary
//! trigger and tags are the BACKFILL path.

use std::path::{Path, PathBuf};

/// A specific planner binary, identified by content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Engine {
    pub path: PathBuf,
    /// Exactly `ff --version`, trimmed. NOT unique across dev builds.
    pub ver: String,
    /// The identity the resume gate actually compares.
    pub blake3: String,
    /// The CONTENT hash (0.30 Phase 0.4): blake3 of the file with the Mach-O
    /// `LC_UUID` payload and the code-signature blob zeroed. Two builds of
    /// one commit with one toolchain differ in exactly those bytes (ld64
    /// derives the UUID from its inputs, the ad-hoc signature covers the
    /// UUID page): the `v0.29.0` rebuild of 2026-10-15 differed from the
    /// board's `7fdf185b91e6` in 47 bytes of 3,250,336, all there. `blake3`
    /// stays the identity the database keys on; this answers "is that
    /// rebuilt binary the board's engine?" without a diff. Equal to
    /// `blake3` on a file that is not a 64-bit Mach-O.
    pub content: String,
    /// Which `--mode` values this build accepts. An old tag that predates
    /// `Mode::Optimal` must SKIP the proof boards, not record zero coverage --
    /// "the feature does not exist, and recording a zero would be a lie the
    /// standings would then average."
    pub modes: Vec<String>,
    pub tag: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum RepoError {
    #[error("no planner at {0}; build it with `cargo build --release -p ferroplan-cli`")]
    NoBinary(PathBuf),
    #[error("{path} did not report a version: {detail}")]
    NoVersion { path: PathBuf, detail: String },
    #[error(
        "binary reports {found:?} but this sweep is for {want:?} -- build the \
         cut candidate first"
    )]
    WrongVersion { found: String, want: String },
    #[error("cargo build --release -p ferroplan-cli failed in {dir}: {detail}")]
    BuildFailed { dir: PathBuf, detail: String },
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
}

impl Engine {
    /// Identify the binary at `path`.
    pub fn probe(path: &Path) -> Result<Engine, RepoError> {
        if !path.exists() {
            return Err(RepoError::NoBinary(path.to_path_buf()));
        }
        let out = std::process::Command::new(path).arg("--version").output()?;
        let ver = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if ver.is_empty() {
            return Err(RepoError::NoVersion {
                path: path.to_path_buf(),
                detail: String::from_utf8_lossy(&out.stderr).trim().to_string(),
            });
        }
        let bytes = std::fs::read(path)?;
        let blake3 = blake3::hash(&bytes).to_hex().to_string();
        let content = content_hash(&bytes);
        Ok(Engine {
            path: path.to_path_buf(),
            ver,
            blake3,
            content,
            modes: probe_modes(path),
            tag: None,
        })
    }

    /// The version gate every sweep driver opens with: `case "$V" in *0.25*)`.
    /// A substring test, deliberately -- the binary reports `ff 0.25.0` and the
    /// cycle is named `0.25`.
    pub fn require_version(&self, want: &str) -> Result<(), RepoError> {
        if self.ver.contains(want) {
            Ok(())
        } else {
            Err(RepoError::WrongVersion {
                found: self.ver.clone(),
                want: want.to_string(),
            })
        }
    }

    /// Can this build run the board at all?
    ///
    /// Returning false must lead to a board recorded as `feature-absent` with
    /// ZERO rows written -- never a board of zeroes.
    pub fn supports_mode(&self, mode: &str) -> bool {
        if mode.is_empty() || mode == "auto" {
            return true;
        }
        // An empty probe means `--help` told us nothing; assume support rather
        // than silently skipping every board on an unfamiliar build.
        self.modes.is_empty() || self.modes.iter().any(|m| m == mode)
    }

    pub fn short_hash(&self) -> String {
        self.blake3.chars().take(12).collect()
    }
}

/// Read the accepted `--mode` values out of the binary's own help text, which
/// clap renders as a value list. Reading the binary rather than the source is
/// what makes this work against a tag whose tree is not checked out.
fn probe_modes(path: &Path) -> Vec<String> {
    let Ok(out) = std::process::Command::new(path).arg("--help").output() else {
        return Vec::new();
    };
    modes_from_help(&String::from_utf8_lossy(&out.stdout))
}

/// The three shapes clap renders a value enum in, all read (0.26 F6 Part 4:
/// the cut26 enumeration gate found the 0.26 binary "without --mode optimal"
/// because a variant doc comment had switched `--help` to the long form,
/// and every proof board was skipped):
/// - `--mode <auto|ff|optimal>` — the inline placeholder;
/// - `--mode <MODE> ... [possible values: auto, ff, optimal]` — short help;
/// - `--mode <MODE>` followed by a `Possible values:` block of `- name` /
///   `- name: doc` bullets — long help, once any variant carries a doc.
fn modes_from_help(help: &str) -> Vec<String> {
    let mut lines = help.lines();
    let Some(line) = lines.find(|l| l.contains("--mode")) else {
        return Vec::new();
    };
    let words = |s: &str, sep: char| -> Vec<String> {
        s.split(sep)
            .map(|w| w.trim().to_string())
            .filter(|w| !w.is_empty())
            .collect()
    };
    if let Some(rest) = line.split("[possible values:").nth(1) {
        if let Some(end) = rest.find(']') {
            return words(&rest[..end], ',');
        }
    }
    if let (Some(a), Some(b)) = (line.find('<'), line.rfind('>')) {
        let inner = &line[a + 1..b];
        if b > a && inner.contains('|') {
            return words(inner, '|');
        }
    }
    // Long help: the block starts at "Possible values:" and ends at the
    // first line that is neither blank nor a bullet.
    let mut modes = Vec::new();
    let mut in_block = false;
    for l in lines {
        let t = l.trim();
        if !in_block {
            if t.starts_with("Possible values:") {
                in_block = true;
            } else if t.starts_with("--") || t.starts_with('-') && t.len() == 2 {
                break; // the next option: no block for --mode
            }
            continue;
        }
        if t.is_empty() {
            continue;
        }
        let Some(item) = t.strip_prefix("- ") else {
            break;
        };
        let name = item.split(':').next().unwrap_or("").trim();
        if !name.is_empty() {
            modes.push(name.to_string());
        }
    }
    modes
}

/// Where the candidate binary lives in a ferroplan checkout.
pub fn candidate_path(repo: &Path) -> PathBuf {
    repo.join("target/release/ff")
}

/// BUILD THE PLANNER IN `dir` (0.28), returning its path.
///
/// The tag lane has always been able to do this -- `backfill` builds a tag's
/// worktree before measuring it -- while the candidate lane could not, so a
/// missing `target/release/ff` was a permanent stop that only a human could
/// clear. That asymmetry is what made a disk cleanup on 2026-09-07 cost
/// eleven hours: the binary was gone, the sweep died, and nothing in the
/// system was able to produce another one.
///
/// This never decides WHETHER to build; callers do. It exists so both lanes
/// build the same way.
pub fn build_planner(dir: &Path) -> Result<PathBuf, RepoError> {
    let status = std::process::Command::new("cargo")
        .args(["build", "--release", "-p", "ferroplan-cli"])
        .current_dir(dir)
        .status()?;
    if !status.success() {
        return Err(RepoError::BuildFailed {
            dir: dir.to_path_buf(),
            detail: status.to_string(),
        });
    }
    let bin = candidate_path(dir);
    if !bin.exists() {
        return Err(RepoError::NoBinary(bin));
    }
    Ok(bin)
}

/// The instrument is ALWAYS the working tree's; only the ENGINE comes from the
/// tag.
///
/// NOT YET DRIVEN: `crucible backfill` is unbuilt. The rule and its test live
/// here because the rule is the load-bearing part and it must not be
/// rediscovered when the command is written.
///
/// `backfill-air.sh` states the rule and it is right: checking out the old
/// `benchmarks/` too "would vary the INSTRUMENT as well as the engine, and then
/// the delta means nothing." So a backfill builds an old binary in a detached
/// worktree and points the CURRENT harness at it -- which is exactly what
/// `$FERROPLAN_FF` does today.
#[allow(dead_code)] // backfill is not built yet; see the note above
pub fn worktree_for(worktree_dir: &Path, tag: &str) -> PathBuf {
    // A distinct prefix from the operator's hand-made `~/ferroplan-backfill-*`
    // checkouts, so worktree garbage collection can never eat one of those.
    worktree_dir.join(tag)
}

/// blake3 of `bytes` with the two regions a rebuild legitimately differs in
/// zeroed: the 16-byte `LC_UUID` payload and the `LC_CODE_SIGNATURE` blob
/// of a 64-bit Mach-O (0.30 Phase 0.4). Anything else -- an ELF, a fat
/// binary, a truncated header -- hashes as it is. Only the load commands
/// are parsed, bounds-checked; a malformed table falls back to the plain
/// hash rather than panicking on a planner binary.
pub fn content_hash(bytes: &[u8]) -> String {
    const MH_MAGIC_64: u32 = 0xfeed_facf;
    const LC_UUID: u32 = 0x1b;
    const LC_CODE_SIGNATURE: u32 = 0x1d;
    let u32_at = |b: &[u8], o: usize| -> Option<u32> {
        b.get(o..o + 4)
            .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    };
    let masked = (|| -> Option<Vec<u8>> {
        if u32_at(bytes, 0)? != MH_MAGIC_64 {
            return None;
        }
        let ncmds = u32_at(bytes, 16)? as usize;
        let mut out = bytes.to_vec();
        let mut off = 32usize;
        for _ in 0..ncmds {
            let cmd = u32_at(bytes, off)?;
            let size = u32_at(bytes, off + 4)? as usize;
            if size < 8 {
                return None;
            }
            match cmd {
                LC_UUID => {
                    out.get_mut(off + 8..off + 24)?.fill(0);
                }
                LC_CODE_SIGNATURE => {
                    let data_off = u32_at(bytes, off + 8)? as usize;
                    let data_size = u32_at(bytes, off + 12)? as usize;
                    out.get_mut(data_off..data_off + data_size)?.fill(0);
                }
                _ => {}
            }
            off += size;
        }
        Some(out)
    })();
    match masked {
        Some(m) => blake3::hash(&m).to_hex().to_string(),
        None => blake3::hash(bytes).to_hex().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn engine(ver: &str, modes: &[&str]) -> Engine {
        Engine {
            path: PathBuf::from("/x/ff"),
            ver: ver.into(),
            blake3: "a".repeat(64),
            content: "a".repeat(64),
            modes: modes.iter().map(|s| s.to_string()).collect(),
            tag: None,
        }
    }

    /// A synthetic 64-bit Mach-O: a header, an `LC_UUID`, an
    /// `LC_CODE_SIGNATURE` pointing at a blob, some "code" between. Two
    /// copies that differ only in the UUID and the signature blob share a
    /// content hash and not a blake3; a copy that differs in the code
    /// shares neither; a non-Mach-O file's content hash is its blake3.
    #[test]
    fn the_content_hash_ignores_the_uuid_and_the_signature() {
        fn mach(uuid: u8, sig: u8, code: u8) -> Vec<u8> {
            let mut b = vec![0u8; 32];
            b[0..4].copy_from_slice(&0xfeed_facfu32.to_le_bytes());
            b[16..20].copy_from_slice(&2u32.to_le_bytes()); // ncmds
                                                            // LC_UUID: cmd, size 24, 16 bytes of uuid
            b.extend_from_slice(&0x1bu32.to_le_bytes());
            b.extend_from_slice(&24u32.to_le_bytes());
            b.extend_from_slice(&[uuid; 16]);
            // LC_CODE_SIGNATURE: cmd, size 16, dataoff, datasize
            let data_off = 32 + 24 + 16 + 8; // after the "code" below
            b.extend_from_slice(&0x1du32.to_le_bytes());
            b.extend_from_slice(&16u32.to_le_bytes());
            b.extend_from_slice(&(data_off as u32).to_le_bytes());
            b.extend_from_slice(&4u32.to_le_bytes());
            b.extend_from_slice(&[code; 8]); // the code
            b.extend_from_slice(&[sig; 4]); // the signature blob
            b
        }
        let a = mach(1, 1, 7);
        let b = mach(2, 2, 7);
        let c = mach(1, 1, 8);
        assert_ne!(blake3::hash(&a), blake3::hash(&b));
        assert_eq!(content_hash(&a), content_hash(&b));
        assert_ne!(content_hash(&a), content_hash(&c));
        let elf = b"\x7fELF not a mach-o at all".to_vec();
        assert_eq!(content_hash(&elf), blake3::hash(&elf).to_hex().to_string());
    }

    /// 0.32 Phase 0.3: a pinned canary is labelled by the SAME hash an
    /// engine row carries -- on a Mach-O, where the content hash differs
    /// from the raw one, the pin follows the raw one, so the history the
    /// binary wrote as an engine is the history its pin reads.
    #[test]
    fn the_canary_pin_and_the_engine_row_share_one_hash() {
        let mut b = vec![0u8; 32];
        b[0..4].copy_from_slice(&0xfeed_facfu32.to_le_bytes());
        b[16..20].copy_from_slice(&1u32.to_le_bytes());
        b.extend_from_slice(&0x1bu32.to_le_bytes());
        b.extend_from_slice(&24u32.to_le_bytes());
        b.extend_from_slice(&[9u8; 16]);
        let mut e = engine("ff 0.32.0", &[]);
        e.blake3 = blake3::hash(&b).to_hex().to_string();
        e.content = content_hash(&b);
        let pin = crate::sweep::pin_hash(&b);
        assert_eq!(pin, e.short_hash());
        assert_ne!(pin, e.content.chars().take(12).collect::<String>());
    }

    /// The gate every sweep driver opens with.
    #[test]
    fn the_version_gate_is_a_substring_test() {
        let e = engine("ff 0.25.0", &[]);
        assert!(e.require_version("0.25").is_ok());
        assert!(e.require_version("0.24").is_err());
    }

    /// THE POINT OF THIS MODULE: two builds of the same version are NOT the
    /// same engine, and only the hash can tell them apart.
    #[test]
    fn two_builds_of_one_version_are_different_engines() {
        let mut a = engine("ff 0.25.0", &[]);
        let mut b = engine("ff 0.25.0", &[]);
        b.blake3 = "b".repeat(64);
        assert_eq!(a.ver, b.ver, "the version string cannot tell them apart");
        assert_ne!(a.blake3, b.blake3, "the hash can");
        a.blake3 = b.blake3.clone();
        assert_eq!(a, b);
    }

    /// A tag that predates Mode::Optimal must SKIP its proof boards. Recording
    /// zero coverage would be a lie the standings would then average.
    #[test]
    fn an_old_engine_without_optimal_does_not_claim_zero() {
        let old = engine("ff 0.18.0", &["auto", "ff", "temporal"]);
        assert!(!old.supports_mode("optimal"));
        assert!(old.supports_mode("auto"));
        let new = engine("ff 0.25.0", &["auto", "optimal", "sat"]);
        assert!(new.supports_mode("optimal"));
    }

    /// All three clap shapes read the same list — the long-help block is the
    /// one the 0.26 binary renders, and the one the first probe missed.
    #[test]
    fn every_clap_help_shape_yields_the_modes() {
        let inline = "Options:\n      --mode <auto|ff|optimal>  Planning mode\n";
        let short = "      --mode <MODE>          Planning mode [default: auto] \
                     [possible values: auto, ff, optimal, sat]\n      --search <SEARCH>\n";
        let long = concat!(
            "      --mode <MODE>\n",
            "          Planning mode (`auto` routes)\n",
            "\n",
            "          Possible values:\n",
            "          - auto\n",
            "          - ff\n",
            "          - optimal:   Sequential-optimal: A* + admissible h^max\n",
            "          - sat:       Bounded-layer SAT compilation\n",
            "\n",
            "      --search <SEARCH>\n",
            "          Search strategy\n",
        );
        assert_eq!(modes_from_help(inline), ["auto", "ff", "optimal"]);
        assert_eq!(modes_from_help(short), ["auto", "ff", "optimal", "sat"]);
        assert_eq!(modes_from_help(long), ["auto", "ff", "optimal", "sat"]);
        assert!(modes_from_help("no such flag here\n").is_empty());
    }

    /// An unreadable help text must not silently skip every board.
    #[test]
    fn an_unprobeable_engine_is_assumed_capable() {
        assert!(engine("ff 0.9.0", &[]).supports_mode("optimal"));
    }

    /// Crucible's worktrees must never collide with the operator's hand-made
    /// `~/ferroplan-backfill-*` checkouts, or garbage collection eats one.
    #[test]
    fn worktrees_live_under_their_own_prefix() {
        let p = worktree_for(Path::new("/home/h/.crucible/worktrees"), "v0.19.0");
        assert!(p.starts_with("/home/h/.crucible/worktrees"));
        assert!(!p.to_string_lossy().contains("ferroplan-backfill"));
    }

    /// Probing a real binary end to end: any executable that answers
    /// --version will do, and /bin/echo is guaranteed present.
    #[test]
    fn probing_a_real_binary_yields_a_content_hash() {
        let e = Engine::probe(Path::new("/bin/echo")).unwrap();
        assert_eq!(e.blake3.len(), 64);
        assert_eq!(e.short_hash().len(), 12);
        // Same bytes, same identity -- the property the resume gate rests on.
        let again = Engine::probe(Path::new("/bin/echo")).unwrap();
        assert_eq!(e.blake3, again.blake3);
    }

    #[test]
    fn a_missing_binary_is_a_named_error() {
        let err = Engine::probe(Path::new("/nonexistent/ff")).unwrap_err();
        assert!(matches!(err, RepoError::NoBinary(_)));
    }
}
