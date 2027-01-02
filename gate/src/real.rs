//! The production [`World`]: git, the helper scripts, lib.sh, flock, the filesystem.

use crate::compose::{self, Changed};
use crate::ports::{BuildsFor, Conflict, Ctx, Merge, RoundBuild, TargetOutcome, World};
use crate::recording::called;
use crate::recording::Called;
use crate::telemetry::{BuildDir, BuilderMiss, PoolMiss};
use spira_config::bounded::Counted as _;
use spira_config::fact_kind;
use spira_config::scratch_tree;
use spira_config::GateMode;
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::io::{AsRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// The yield record follows the verdict row; a stall there must not outlive the gate's own cap.
const YIELD_DEADLINE_SECS: &str = "60";

static SIGNALLED: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_: libc::c_int) {
    SIGNALLED.store(true, Ordering::SeqCst);
}

/// TERM/INT/HUP set a flag the trial polls, so a killed gate still meters and cleans up.
pub fn install_signal_handlers() {
    for s in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
        unsafe {
            libc::signal(
                s,
                on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t,
            );
        }
    }
}

/// Close every fd ≥ 3 in the child before it execs (same primitive as testenv's own
/// `detach`, testenv/src/testdb.rs), so a descendant this command starts that outlives it
/// — podman's conmon, a cargo build's auto-started sccache server — never inherits a
/// caller's lock fd this process did not open itself and so could not mark CLOEXEC
/// (sp-ohwg7). `close_range` is the fast path; a kernel too old for it (< 5.9) falls back
/// to `fcntl(F_SETFD)` per fd. Only async-signal-safe calls run between fork and exec.
fn close_inherited_fds(cmd: &mut Command) {
    unsafe {
        cmd.pre_exec(|| {
            spira_provider_sdk::host::cloexec_above_stderr();
            Ok(())
        });
    }
}

/// The variables read after `. lib.sh` (DESIGN.md "Environment it reads"). Every name here
/// has NO `spira/conf.d/<KEY>` entry — a per-invocation value the gate's own caller sets
/// (SPIRA_GATE_BEAD, SPIRA_GATE_CALLER, ...) or an
/// ambient launcher var (SPIRA_RELEASE, HOME) — so these stay read straight out of the
/// `CONTEXT` bash subprocess's own environment.
///
/// UNTIL WAVE 4.8 ("retire conf re-import seams in Rust") this list also carried every
/// `conf.d`-registry-backed name (SPIRA_REPO_MAP, SPIRA_RUN, SPIRA_VERDICT_TTL,
/// SPIRA_GATE_TIMEOUT, SPIRA_GATE_LOCK_WAIT, SPIRA_CERTIFY_PAR,
/// SPIRA_GATE_BUDGET, SPIRA_BATCH_MAXPAR, SPIRA_PATH — kept as
/// [`RETIRED_VARS`] for a parity diff): `Real::context` read each one back out of the bash
/// process that had just sourced `lib.sh`/conf.sh, a second, bash-shaped derivation of
/// values `spira_config::resolve()` already computes in-process. `. "$HERE/lib.sh"` still
/// runs (the fixed VARS list below is all this script still echoes back),
/// but the retired names are no longer echoed through the NUL-framed dump;
/// `merge_resolved_config` (below) computes them afterward and merges them into the same
/// `kv` map. `repo_root`/`spira_landref`/`repo_gate`/`spira_home_repo` are ALSO no longer
/// this script's job (sp-k6lku, "wave 4.13", family U/W): `Real::context` resolves them
/// in-process through `spira_config::repos::Registry::from_env`, built from this same
/// `kv`/`merge_resolved_config` snapshot.
pub(crate) const VARS: &[&str] = &[
    "SPIRA_GATE_LOG",
    "SPIRA_VERDICTS",
    "SPIRA_GATE_BEAD",
    spira_config::admission::CALLER_ENV,
    "SPIRA_GATE_ALL",
    // The hand-over, stated by the gate's caller: no config key holds it.
    spira_config::shares::JOBS_ENV,
    spira_config::shares::TESTS_ENV,
    "SPIRA_VERDICT_REPEAT_CONSIDERED",
    "SPIRA_TESTENV_SETUP_SHARE",
    "SPIRA_TESTENV_WARM_SLOTS",
    "SPIRA_BUILD_CACHE",
    "SPIRA_GATE_TARGET_ROOT",
    "SPIRA_GATE_TARGET_CAP_MIB",
    // sp-s8v5r: the free-space floor below which idle gate targets are evicted.
    "SPIRA_TMPFS_SHED_FREE_MIB",
    "SPIRA_RELEASE",
    // The one source of config (per Ryan 2026-10-05): every Spira tool a step runs — testenv
    // above all — refuses without it, so a suites composition was a harness fault on every
    // branch (2026-10-06: "batch: SPIRA_TOML is not set … refusing", reason=settings-refused).
    "SPIRA_TOML",
    "HOME",
    "XDG_RUNTIME_DIR",
    "DBUS_SESSION_BUS_ADDRESS",
];

/// Every `VARS` name wave 4.8 retired from the bash dump, resolved in-process instead
/// (`merge_resolved_config`) — kept as its own list so a parity check can diff this
/// crate's old and new answers key by key.
pub const RETIRED_VARS: &[&str] = &[
    "SPIRA_REPO_MAP",
    "SPIRA_RUN",
    "SPIRA_VERDICT_TTL",
    "SPIRA_GATE_TIMEOUT",
    "SPIRA_GATE_LOCK_WAIT",
    "SPIRA_CERTIFY_PAR",
    "SPIRA_GATE_BUDGET",
    "SPIRA_GATE_DEADLINE",
    "SPIRA_GATE_JUDGE_DEADLINE_SECS",
    "SPIRA_GATE_JUDGE_MODEL",
    "SPIRA_GATE_BUILD_STALL",
    "SPIRA_GATE_BUILDER_DIR_WAIT_SECS",
    "SPIRA_GATE_REBUILD_EXPLAIN_SECS",
    "SPIRA_UNIT_TEST_DEADLINE_SECS",
    "SPIRA_UNIT_TEST_DEADLINE_PERIODS",
    "SPIRA_INTEGRATION_TEST_DEADLINE_SECS",
    "SPIRA_INTEGRATION_TEST_DEADLINE_PERIODS",
    "SPIRA_PATH",
    // sp-xtdqi: the shared compilation cache's own address — a config-file-only setting
    // (no default) must reach the gate's build the same way `SPIRA_RUN` etc. do, never only
    // when an operator's shell happened to export it first.
    "SPIRA_SCCACHE_DAV_ADDR",
    "SPIRA_CARGO_HOME",
];

/// ONE SOURCE (per Ryan 2026-10-05): `spira_config::process::cfg` — the same per-process
/// `$SPIRA_TOML` resolution every other binary now goes through, in place of this crate's own
/// `resolve_for_process`/`derive_home_repo` call (which duplicated `cfg`'s resolution without
/// its cache). Every [`RETIRED_VARS`] name is a registered key; a key that does not resolve is
/// a refusal naming it — never a value `kv` quietly lacks, and never a reason for an `ctx.var_or`
/// fallback deeper in `engine.rs` to fire. Plain `insert`, not `entry().or_insert()`: `VARS`
/// and `RETIRED_VARS` are disjoint lists, so there is nothing here to avoid overriding.
fn merge_resolved_config(kv: &mut HashMap<String, String>) -> Result<(), String> {
    for name in RETIRED_VARS {
        let v = spira_config::process::cfg(name)?;
        kv.insert((*name).to_string(), v);
    }
    Ok(())
}

const CONTEXT: &str = r#"set -uo pipefail
HERE="$1"; RN="$2"; shift 2
. "$HERE/lib.sh" >/dev/null || exit 96
__kv() { printf '%s=%s\0' "$1" "$2"; }
__kv repo_name "$RN"
for __v in "$@"; do __kv "$__v" "${!__v-}"; done
exit 0
"#;

/// The `(tip, dir)` of the last `build-dir` fact in `spira-lc fact list` output (oldest first).
fn newest_build_dir(json: &str) -> Option<(String, PathBuf)> {
    let rows: Vec<serde_json::Value> = serde_json::from_str(json.trim()).ok()?;
    let (tip, dir) = rows.last()?.get("new_value")?.as_str()?.split_once('\t')?;
    (!tip.is_empty() && !dir.is_empty()).then(|| (tip.to_string(), PathBuf::from(dir)))
}

pub use spira_config::process::HOME_ENV;

pub struct Real {
    pub home: PathBuf,
    admission: RefCell<Vec<File>>,
    tree_lock: RefCell<Option<(File, PathBuf)>>,
    cancel: RefCell<Option<PathBuf>>,
    /// The pool directory each gate tree builds in, held until the tree is released.
    leases: RefCell<
        std::collections::HashMap<PathBuf, (spira_config::build_dir::Lease, String, String)>,
    >,
    /// The gate trees whose own build directory carries the selective clean's record, with the
    /// PATH it ran under: only such a directory is handed on.
    recorded: RefCell<std::collections::HashMap<PathBuf, String>>,
    /// The target root of each gate tree building in a builder's directory.
    pooled: RefCell<std::collections::HashMap<PathBuf, PathBuf>>,
    /// [`crate::warm::compiled_hashes`] of each gate tree's builder directory, as it was built.
    ran: RefCell<std::collections::HashMap<PathBuf, String>>,
    /// The prebuild lock, once claimed: held until the process ends.
    prebuilding: RefCell<Option<spira_config::admission::Mutex>>,
    /// Stands in for the configured build bases.
    pub bases: Option<Vec<PathBuf>>,
}

pub(crate) fn base_red_tune(e: &mut incident::intake::Env, repo: &str, test: &str) {
    e.reference = Some(crate::ports::base_red_reference(repo, test));
    e.cause = "test-base-red".into();
    e.repo = Some(repo.into());
    e.actor = Some("gate".into());
    e.clear = incident::clear::no_clear();
}

impl Real {
    /// `timeout <secs> bash -c <cmd>`; with `stall`, the phase is also ended when it shows no progress.
    fn run_watched(
        &self,
        tree: &Path,
        env: &[(String, String)],
        timeout: &str,
        stall: Option<StallWatch>,
        deadline: Option<u64>,
        cmd: &str,
    ) -> (i32, String) {
        let stall_ms = stall.as_ref().map(|w| w.bound_ms);
        let mut cpu_unreadable = false;
        let Ok((r, wr)) = std::io::pipe() else {
            return (
                NOVERDICT_RC,
                "gate: cannot open a pipe for the gate command".into(),
            );
        };
        let (r, wr) = (File::from(OwnedFd::from(r)), File::from(OwnedFd::from(wr)));
        let Ok(wr2) = wr.try_clone() else {
            return (NOVERDICT_RC, "gate: cannot duplicate the pipe".into());
        };
        let mut stall_note = String::new();
        let mut c = spira_config::bounded::timeout();
        if stall_ms.is_some() || deadline.is_some() {
            c.process_group(0);
        }
        c.arg(timeout)
            .arg("bash")
            .arg("-c")
            .arg(crate::compose::run_all(cmd))
            .current_dir(tree)
            .env_clear();
        c.envs(spira_config::vtime::passthrough());
        for (k, v) in env {
            c.env(k, v);
        }
        if let Some((k, home)) = tree_home_env(tree) {
            c.env(k, home);
        }
        // The gate reads deps-lint's sources; a rule a boxed check left to it really runs.
        c.env_remove(system_paths::boxed::KEPT_ANSWERS_ENV);
        c.stdout(Stdio::from(wr)).stderr(Stdio::from(wr2));
        // Caught signals reset to their default at exec, so the trial does not inherit the
        // handler; every descriptor THIS PROCESS opened is close-on-exec (DESIGN.md). That
        // claim does not cover a descriptor this process never opened — one inherited from
        // whatever spawned it (a bash lander's `exec 9>…` lock with no O_CLOEXEC, surviving
        // this binary's own `exec -a` from gate.sh) — and the trial started here can run
        // testenv, which starts podman, whose conmon daemonizes and outlives the trial,
        // holding that fd (and the lock it names) forever (sp-ohwg7). close_inherited_fds
        // drops every fd ≥ 3 right before exec so none of them reach the trial at all.
        close_inherited_fds(&mut c);
        let mut child = match c.counted().spawn() {
            Ok(ch) => ch,
            Err(e) => return (127, format!("gate: cannot run the gate command: {e}")),
        };
        drop(c);
        let (tx, rx) = std::sync::mpsc::channel();
        let seen = std::sync::Arc::new(std::sync::Mutex::new((Instant::now(), String::new())));
        let reader_seen = seen.clone();
        let compiles =
            std::sync::Arc::new(std::sync::Mutex::new(crate::stall::Compiles::default()));
        let reader_compiles = compiles.clone();
        let mut r = r;
        let began = Instant::now();
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let mut chunk = [0u8; 8192];
            while let Ok(n) = r.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
                reader_compiles.lock().unwrap().feed(
                    began.elapsed().as_secs_f64(),
                    &String::from_utf8_lossy(&chunk[..n]),
                );
                if let Some(line) = String::from_utf8_lossy(&chunk[..n])
                    .lines()
                    .rev()
                    .find(|l| !l.trim().is_empty())
                {
                    *reader_seen.lock().unwrap() = (Instant::now(), line.to_string());
                }
            }
            let _ = tx.send(buf);
        });
        let mut watch = stall_ms.map(|b| crate::stall::Watch::new(b, 0));
        let mut stalled = false;
        let mut cut = false;
        let mut termed = false;
        let mut last_sample = Duration::ZERO;
        let status = loop {
            match child.try_wait() {
                Ok(Some(s)) => break s.code().unwrap_or(-1),
                Ok(None) => {}
                Err(_) => break -1,
            }
            if self.signalled() && !termed {
                unsafe {
                    libc::kill(child.id() as i32, libc::SIGTERM);
                }
                termed = true;
            }
            let (compiling, compiled_secs, own, own_secs) = {
                let c = compiles.lock().unwrap();
                (c.compiling(), c.finished_secs, c.own_clock(), c.own_secs)
            };
            if let Some(limit) = deadline.filter(|_| !cut && !compiling && !own) {
                let ran = began.elapsed().as_secs_f64() - compiled_secs - own_secs;
                if ran >= limit as f64 {
                    cut = true;
                    end_group(child.id() as i32);
                }
            }
            if let Some(wt) = watch.as_mut().filter(|_| !stalled) {
                let at = began.elapsed();
                if at - last_sample
                    >= Duration::from_millis(stall.as_ref().map_or(0, |w| w.sample_ms))
                {
                    last_sample = at;
                    if own {
                        wt.line(at.as_millis() as u64, "");
                    }
                    if own || (deadline.is_some() && !compiling) {
                        std::thread::sleep(Duration::from_millis(100));
                        continue;
                    }
                    let (heard, line) = seen.lock().unwrap().clone();
                    if !line.is_empty() {
                        wt.line(
                            heard.saturating_duration_since(began).as_millis() as u64,
                            &line,
                        );
                    }
                    match stall.as_ref().and_then(|w| (w.cpu)()) {
                        Some(usec) => wt.cpu(at.as_millis() as u64, usec),
                        None => cpu_unreadable = true,
                    }
                    if wt.stalled(at.as_millis() as u64) {
                        stalled = true;
                        stall_note = wt.message(stall_ms.unwrap_or(0) / 1000);
                        end_group(child.id() as i32);
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(100));
        };
        // A leaked grandchild holding the pipe must not hold the verdict hostage forever.
        // batch-job: waits for a gate step's output pipe to close
        let buf = rx.recv_timeout(Duration::from_secs(30)).unwrap_or_default();
        let mut out = trim_nl(String::from_utf8_lossy(&buf).into_owned());
        if cpu_unreadable {
            out = format!("gate: CPU progress cannot be read (no cgroup v2); only compiler output counts as progress\n{out}");
        }
        if deadline.is_some() {
            let mut c = compiles.lock().unwrap();
            c.close(began.elapsed().as_secs_f64());
            c.close_own(began.elapsed().as_secs_f64());
            // Truncated, so a phase cut at its deadline never reads as under it.
            let secs = c.finished_secs as u64;
            if secs > 0 {
                out = format!("{out}\n{}{secs}", crate::stall::COMPILE_MARK);
            }
            let secs = c.own_secs as u64;
            if secs > 0 {
                out = format!("{out}\n{}{secs}", crate::stall::OWN_MARK);
            }
        }
        if cut && !stalled {
            return (124, out);
        }
        if stalled {
            return (crate::stall::RC, format!("{out}\n{stall_note}"));
        }
        (status, out)
    }

    pub fn new(home: PathBuf) -> Real {
        Real {
            home,
            admission: RefCell::new(Vec::new()),
            tree_lock: RefCell::new(None),
            cancel: RefCell::new(None),
            leases: RefCell::new(std::collections::HashMap::new()),
            recorded: RefCell::new(std::collections::HashMap::new()),
            pooled: RefCell::new(std::collections::HashMap::new()),
            ran: RefCell::new(std::collections::HashMap::new()),
            prebuilding: RefCell::new(None),
            bases: None,
        }
    }

    /// The selective clean of the gate's own build directory `dir` for `tree`.
    fn clean_own(
        &self,
        tree: &Path,
        dir: &Path,
        path: &str,
        release: bool,
        repo: &str,
    ) -> Result<(), String> {
        use spira_config::build_dir as bd;
        let script = self.home.join(bd::CLEAN_SCRIPT);
        bd::clean(&script, tree, dir, path, release, "gate", Some(repo)).map(drop)
    }

    /// Lease the builder's directory, clean and age for this tree, and link `debug` into it. Any
    /// failure releases the lease and leaves the tree's own directory.
    fn build_in(
        &self,
        tree: &Path,
        b: &crate::ports::Builder,
    ) -> Result<String, (BuilderMiss, String)> {
        let configured;
        let bases = match &self.bases {
            Some(b) => b,
            None => {
                configured = spira_config::build_dir::configured_bases();
                &configured
            }
        };
        self.build_in_bases(tree, b, bases)
    }

    fn build_in_bases(
        &self,
        tree: &Path,
        b: &crate::ports::Builder,
        bases: &[PathBuf],
    ) -> Result<String, (BuilderMiss, String)> {
        self.build_in_bases_noting(tree, b, bases, || {})
    }

    fn build_in_bases_noting(
        &self,
        tree: &Path,
        b: &crate::ports::Builder,
        bases: &[PathBuf],
        on_wait: impl FnMut(),
    ) -> Result<String, (BuilderMiss, String)> {
        use spira_config::build_dir as bd;
        let mut lease = match bd::lease_dir_noting(
            bases,
            &b.dir,
            &format!("gate {}", b.bead),
            bd::HolderKind::Gate,
            &b.bead,
            b.wait,
            on_wait,
        )
        .map_err(|e| (BuilderMiss::Unusable, format!("cannot lease it: {e}")))?
        {
            Ok(l) => l,
            Err(bd::Refused::Held { holder }) => {
                let miss = if holder == b.bead {
                    BuilderMiss::Held
                } else {
                    BuilderMiss::Taken
                };
                return Err((miss, format!("it is held by {holder}")));
            }
            Err(bd::Refused::Gone) => return Err((BuilderMiss::Gone, "it is gone".into())),
            Err(bd::Refused::NotASlot) => {
                return Err((BuilderMiss::Gone, "it is not a pool directory".into()))
            }
        };
        let linked = (|| -> Result<usize, String> {
            // Aging comes first: a file made newer after the clean's record would have the
            // release drop every unit of its crate that this gate did not rebuild.
            let (_, newer) = crate::warm::normalize(tree, &b.tip)?;
            self.clean_leased(&mut lease, tree, b)?;
            for name in ["debug", crate::spawn_tally::TARGET] {
                let (link, dir) = (tree.join("target").join(name), lease.dir().join(name));
                fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
                let units = match name {
                    "debug" => dir.clone(),
                    _ => dir.join("debug"),
                };
                crate::warm::purge_foreign_tree_units(&units, tree);
                let own = fs::read_link(&link).ok();
                let next = tree.join("target").join(format!(".{name}.builder"));
                let _ = fs::remove_file(&next);
                std::os::unix::fs::symlink(&dir, &next)
                    .map_err(|e| format!("cannot link {}: {e}", next.display()))?;
                fs::rename(&next, &link).map_err(|e| {
                    let _ = fs::remove_file(&next);
                    format!("cannot link {}: {e}", link.display())
                })?;
                if let Some(own) = own {
                    let _ = fs::remove_dir_all(own);
                }
            }
            Ok(newer)
        })();
        let newer = match linked {
            Ok(n) => n,
            Err(e) => {
                self.release_lease(lease, &b.bead);
                return Err((BuilderMiss::Unusable, e));
            }
        };
        let line = format!(
            "{}{} (leased from {}'s builder at {}, {newer} changed files made newer)",
            crate::warm::BUILDER_IN,
            lease.dir().display(),
            b.bead,
            b.tip
        );
        self.leases
            .borrow_mut()
            .insert(tree.to_path_buf(), (lease, b.path.clone(), b.bead.clone()));
        Ok(line)
    }

    /// Take and give back a builder's folder this gate will not build in, so it is not kept
    /// reserved for it. A folder that cannot be taken at once is somebody else's.
    fn drop_reservation(&self, b: &crate::ports::Builder) {
        use spira_config::build_dir as bd;
        let configured;
        let bases = match &self.bases {
            Some(b) => b,
            None => {
                configured = bd::configured_bases();
                &configured
            }
        };
        let holder = format!("gate {}", b.bead);
        let _ = bd::lease_dir_noting(
            bases,
            &b.dir,
            &holder,
            bd::HolderKind::Gate,
            &b.bead,
            Duration::ZERO,
            || {},
        );
    }

    /// The lease-time clean of `tree` in the leased folder. A failed clean still reports what it
    /// removed, and the gate does not empty the folder.
    fn clean_leased(
        &self,
        lease: &mut spira_config::build_dir::Lease,
        tree: &Path,
        b: &crate::ports::Builder,
    ) -> Result<(), String> {
        use spira_config::build_dir as bd;
        let cleaned = bd::clean(
            &self.home.join(bd::CLEAN_SCRIPT),
            tree,
            lease.dir(),
            &b.path,
            false,
            &b.bead,
            None,
        );
        if let Some(report) = bd::clean_report(lease.dir()) {
            lease.note_cleaned(tree, &report);
        }
        cleaned.map(drop)
    }

    /// Release a pool lease and send its one report.
    fn release_lease(&self, lease: spira_config::build_dir::Lease, bead: &str) {
        let report = lease.report(bead);
        lease.release();
        eprintln!("{report}");
        spira_config::build_dir::meter_report(&report);
    }

    fn git(&self, repo: &Path) -> Command {
        let mut c = Command::new("git");
        c.arg("-C").arg(repo).stdin(Stdio::null());
        c
    }

    /// Ok(stdout) on 0, Err((status, stdout+stderr)) otherwise.
    fn out(c: &mut Command) -> Result<String, (i32, String)> {
        match c.counted().output() {
            Ok(o) if o.status.success() => Ok(String::from_utf8_lossy(&o.stdout).into_owned()),
            Ok(o) => Err((
                o.status.code().unwrap_or(-1),
                format!(
                    "{}{}",
                    String::from_utf8_lossy(&o.stdout),
                    String::from_utf8_lossy(&o.stderr)
                ),
            )),
            Err(e) => Err((-1, e.to_string())),
        }
    }

    /// `bash -c '. lib.sh >/dev/null 2>&1; <body>' <args…>`.
    fn lib(&self, body: &str, args: &[&str]) {
        let script = format!(". \"$0\" >/dev/null 2>&1 || exit 97\n{body}");
        let envs = match spira_config::release_env::child_path_env_for_process() {
            Ok(e) => e,
            Err(e) => return eprintln!("gate: {e}"),
        };
        // batch-job: runs a gate, build or forge script that takes as long as its work
        let _ = Command::new("bash")
            .arg("-c")
            .arg(script)
            .arg(self.home.join("lib.sh"))
            .args(args)
            .envs(envs)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .counted()
            .status();
    }

    fn flock_nb(f: &File) -> bool {
        unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) == 0 }
    }
}

fn trim_nl(s: String) -> String {
    s.trim_end_matches('\n').to_string()
}

/// An unreadable key sends nothing, as an empty one does.
pub fn collector_endpoint(read: impl FnOnce(&str) -> Result<String, String>) -> String {
    read("SPIRA_OTEL_COLLECTOR_ENDPOINT").unwrap_or_default()
}

/// `<test_registry> deny-list --at <at>`, under `env` alone when one is given.
pub fn deny_list_at(
    test_registry: &str,
    at: u64,
    env: Option<&[(String, String)]>,
) -> Result<String, String> {
    let mut cmd = spira_config::bounded::bounded(test_registry);
    cmd.args(["deny-list", "--at", &at.to_string()])
        .stdin(Stdio::null());
    if let Some(env) = env {
        cmd.env_clear().envs(env.iter().map(|(k, v)| (k, v)));
    }
    let o = cmd.output().map_err(|e| format!("test-registry: {e}"))?;
    if o.status.success() {
        return Ok(String::from_utf8_lossy(&o.stdout).into_owned());
    }
    Err(format!(
        "test-registry deny-list exited {}: {}{}",
        o.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    ))
}

impl World for Real {
    fn context(&self, repo_name: Option<&str>) -> Result<Ctx, String> {
        // batch-job: runs a gate, build or forge script that takes as long as its work
        let o = Command::new("bash")
            .arg("-c")
            .arg(CONTEXT)
            .arg("gate-context")
            .arg(&self.home)
            .arg(repo_name.unwrap_or(""))
            .args(VARS)
            // law-a-binary-resolves-the-config-it-reads (sp-kgzql): this binary's own
            // release's bin/+spira/ on the CHILD's PATH, never only inherited.
            .envs(spira_config::release_env::child_path_env_for_process()?)
            .stdin(Stdio::null())
            .stderr(Stdio::inherit())
            .counted()
            .output()
            .map_err(|e| format!("bash: {e}"))?;
        if !o.status.success() {
            return Err(format!(
                "the lib.sh context exited {}",
                o.status.code().unwrap_or(-1)
            ));
        }
        let mut kv: HashMap<String, String> = HashMap::new();
        for rec in String::from_utf8_lossy(&o.stdout).split('\0') {
            if let Some((k, v)) = rec.split_once('=') {
                kv.insert(k.to_string(), v.to_string());
            }
        }
        merge_resolved_config(&mut kv)?;
        if kv.get("XDG_RUNTIME_DIR").is_none_or(|v| v.is_empty()) {
            if let Some(dir) = crate::run_guard::user_runtime_dir() {
                kv.insert("XDG_RUNTIME_DIR".into(), dir);
            }
        }
        let mut take = |k: &str| kv.remove(k);
        let raw_repo_name = take("repo_name").unwrap_or_default();

        // spira_config::repos (sp-37rmg/sp-o88bx, in-process here since sp-k6lku, "wave
        // 4.13"): repo_root/spira_landref/repo_gate/spira_home_repo no longer a bash seam
        // call — the CONTEXT script above only sources lib.sh now for VARS.
        // Registry::from_env (sp-k6lku, following the Concierge's structural directive)
        // is the one door onto a registry built from a bare env map — `kv` already carries
        // SPIRA_REPO_MAP if `merge_resolved_config` just resolved it, and `from_env` fills
        // whatever it did not.
        let snap: std::collections::BTreeMap<String, String> =
            kv.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        let reg = spira_config::repos::Registry::from_env(snap, &self.home);
        let repo_name = if raw_repo_name.is_empty() {
            reg.home_repo().to_string()
        } else {
            raw_repo_name
        };
        let declared_base = reg.base(&repo_name).unwrap_or_default();
        let (repo_root, landref, gate_cmd) = match reg.root(&repo_name) {
            Some(root) => {
                let landref = spira_config::repos::landref(&reg, &root);
                (
                    Some(root),
                    landref,
                    reg.gate(&repo_name).unwrap_or_default(),
                )
            }
            None => (None, None, String::new()),
        };

        let land = reg.land(&repo_name);
        Ok(Ctx {
            repo_name,
            vars: kv,
            repo_root,
            landref,
            declared_base,
            gate_cmd,
            land,
        })
    }

    fn deny_list(&self, at: u64) -> Result<String, String> {
        deny_list_at(&spira_config::release_env::tool("test-registry")?, at, None)
    }
    fn readable(&self, p: &Path) -> bool {
        File::open(p).is_ok()
    }
    fn which(&self, name: &str) -> Option<PathBuf> {
        let path = std::env::var_os("PATH")?;
        std::env::split_paths(&path)
            .map(|d| d.join(name))
            .find(|p| self.runnable(p))
    }
    fn runnable(&self, p: &Path) -> bool {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
    fn exists(&self, p: &Path) -> bool {
        p.exists()
    }
    fn read(&self, p: &Path) -> Option<String> {
        fs::read(p)
            .ok()
            .map(|b| String::from_utf8_lossy(&b).into_owned())
    }
    fn mkdir_p(&self, p: &Path) {
        let _ = fs::create_dir_all(p);
    }
    fn reset_dir(&self, p: &Path) -> Result<(), String> {
        match fs::remove_dir_all(p) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.to_string()),
        }
        fs::create_dir_all(p).map_err(|e| e.to_string())
    }
    fn remove_dir_all(&self, p: &Path) {
        let _ = fs::remove_dir_all(p);
    }
    fn write_atomic(&self, dir: &Path, name: &str, content: &str) {
        let tmp = dir.join(format!(".{name}.{}", std::process::id()));
        if fs::write(&tmp, content).is_ok() && fs::rename(&tmp, dir.join(name)).is_err() {
            let _ = fs::remove_file(&tmp);
        }
    }
    fn append(&self, p: &Path, line: &str) {
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(p) {
            let _ = f.write_all(line.as_bytes());
        }
    }
    fn remove(&self, p: &Path) {
        let _ = fs::remove_file(p);
    }
    fn list_dir(&self, dir: &Path) -> Vec<String> {
        fs::read_dir(dir)
            .map(|d| {
                d.flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default()
    }
    fn temp_file(&self, content: &str) -> Option<PathBuf> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0);
        let p =
            std::env::temp_dir().join(format!("spira-gate-files-{}-{nanos}", std::process::id()));
        fs::write(&p, content).ok().map(|_| p)
    }

    fn rev_parse(&self, repo: &Path, rev: &str) -> Option<String> {
        Self::out(self.git(repo).args(["rev-parse", "--verify", "-q", rev]))
            .ok()
            .map(trim_nl)
            .filter(|s| !s.is_empty())
    }
    fn diff_names(&self, repo: &Path, range: &str) -> Result<String, String> {
        Self::out(self.git(repo).args(["diff", "--name-only", range]))
            .map(trim_nl)
            .map_err(|(_, e)| trim_nl(e))
    }
    fn diff_name_status(&self, repo: &Path, range: &str) -> String {
        Self::out(self.git(repo).args(["diff", "--name-status", range]))
            .map(trim_nl)
            .unwrap_or_default()
    }
    fn diff_raw(&self, repo: &Path, base: &str, rev: &str) -> Result<Vec<Changed>, String> {
        let o = self
            .git(repo)
            .args([
                "diff",
                "--raw",
                "-z",
                "--no-renames",
                "--no-abbrev",
                base,
                rev,
            ])
            .counted()
            .output()
            .map_err(|e| format!("git: {e}"))?;
        if !o.status.success() {
            return Err(String::from_utf8_lossy(&o.stderr).into_owned());
        }
        Ok(compose::parse_diff_raw(&o.stdout))
    }
    fn gate_mode(&self, repo_name: &str) -> Result<GateMode, String> {
        // law-config-through-the-cli-only: the library finds and validates the document.
        match spira_config::discover(None) {
            None => Ok(GateMode::Suites),
            Some(p) => {
                spira_config::load(&p).and_then(|doc| spira_config::repo_gate_mode(&doc, repo_name))
            }
        }
    }
    fn check_policy(
        &self,
        repo_name: &str,
    ) -> Result<Option<spira_config::check_policy::CheckPolicy>, String> {
        spira_config::check_policy::read(repo_name)
    }
    fn certify_par_live(&self) -> Option<u64> {
        let p = spira_config::discover(None)?;
        let doc = spira_config::load(&p).ok()?;
        spira_config::said(doc.spira.as_ref()?.get_u32("SPIRA_CERTIFY_PAR")).map(u64::from)
    }
    fn cargo_metadata(&self, tree: &Path, path: &str, home: &str) -> Result<String, String> {
        // batch-job: cargo runs for as long as its work does
        let o = Command::new("cargo")
            .args([
                "metadata",
                "--format-version",
                "1",
                "--no-deps",
                "--offline",
            ])
            .current_dir(tree)
            .env_clear()
            .env("PATH", path)
            .env("HOME", home)
            .stdin(Stdio::null())
            .counted()
            .output()
            .map_err(|e| format!("cargo: {e}"))?;
        if !o.status.success() {
            return Err(String::from_utf8_lossy(&o.stderr).into_owned());
        }
        Ok(String::from_utf8_lossy(&o.stdout).into_owned())
    }
    fn merge_tree(&self, repo: &Path, base: &str, branch: &str) -> Merge {
        let o = self
            .git(repo)
            .args([
                "-c",
                &format!("attr.tree={base}"),
                "merge-tree",
                "--write-tree",
                "--name-only",
                "--no-messages",
                base,
                branch,
            ])
            .counted()
            .output();
        let Ok(o) = o else {
            return Merge::Failed("git merge-tree could not run".into());
        };
        let so = String::from_utf8_lossy(&o.stdout).into_owned();
        let mut lines = so.lines();
        let tree = lines.next().unwrap_or("").trim().to_string();
        match o.status.code() {
            Some(0) if !tree.is_empty() => Merge::Clean(tree),
            Some(1) => {
                let mut paths: Vec<String> = Vec::new();
                for l in lines.filter(|l| !l.is_empty()) {
                    if !paths.iter().any(|p| p == l) {
                        paths.push(l.to_string());
                    }
                }
                Merge::Conflict(paths)
            }
            c => Merge::Failed(format!(
                "git merge-tree exited {c:?}: {}",
                String::from_utf8_lossy(&o.stderr).trim()
            )),
        }
    }
    fn resolve_conflict(
        &self,
        repo: &Path,
        job: &Conflict,
    ) -> Result<rebase_stale::merge_into::Outcome, String> {
        use rebase_stale::merge_into::{self, Outcome};
        let git = rebase_stale::git::Git::new(repo, "spira-gate", "gate@spira.invalid");
        let j = merge_into::Job {
            id: job.id,
            certified_tip: job.branch_tip,
            onto: job.base_rev,
            onto_label: job.base_label,
            batch: "gate",
            scratch: job.scratch,
        };
        let rules = rebase_stale::resolve::Rules::standard(Some(job.target.to_path_buf()));
        match merge_into::resolve_into(&git, &j, &rules) {
            Outcome::Unresolved(files)
                if files
                    .iter()
                    .all(|f| f.path.is_empty() && f.quoted.is_empty()) =>
            {
                Err(files
                    .into_iter()
                    .map(|f| f.reason)
                    .collect::<Vec<_>>()
                    .join("; "))
            }
            o => Ok(o),
        }
    }
    fn round_merge_parents(&self, repo: &Path, rev: &str) -> Option<Vec<String>> {
        let shown = Self::out(self.git(repo).args(["log", "-1", "--format=%P%x1f%s", rev])).ok()?;
        let (parents, subject) = shown.trim_end().split_once('\x1f')?;
        let parents: Vec<String> = parents.split_whitespace().map(String::from).collect();
        (parents.len() == 2 && rebase_stale::merge_into::is_resolution_subject_of_any(subject))
            .then_some(parents)
    }
    fn is_ancestor(&self, repo: &Path, a: &str, b: &str) -> bool {
        self.git(repo)
            .args(["merge-base", "--is-ancestor", a, b])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .counted()
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }
    fn commit_merge(&self, repo: &Path, tree: &str, base: &str, branch: &str) -> Option<String> {
        let b = self.rev_parse(repo, &format!("{base}^{{commit}}"))?;
        let r = self.rev_parse(repo, &format!("{branch}^{{commit}}"))?;
        let mut c = self.git(repo);
        c.args([
            "commit-tree",
            tree,
            "-p",
            &b,
            "-p",
            &r,
            "-m",
            &format!("spira gate: {branch} merged onto {base}"),
        ]);
        for (k, v) in [
            ("GIT_AUTHOR_NAME", "spira-gate"),
            ("GIT_AUTHOR_EMAIL", "gate@spira.invalid"),
            ("GIT_COMMITTER_NAME", "spira-gate"),
            ("GIT_COMMITTER_EMAIL", "gate@spira.invalid"),
            ("GIT_AUTHOR_DATE", "1000000000 +0000"),
            ("GIT_COMMITTER_DATE", "1000000000 +0000"),
        ] {
            c.env(k, v);
        }
        Self::out(&mut c)
            .ok()
            .map(trim_nl)
            .filter(|s| !s.is_empty())
    }
    fn show_blob(&self, repo: &Path, rev: &str, path: &str) -> Option<Vec<u8>> {
        let o = self
            .git(repo)
            .args(["show", &format!("{rev}:{path}")])
            .stderr(Stdio::null())
            .counted()
            .output()
            .ok()?;
        o.status.success().then_some(o.stdout)
    }
    fn ls_tree_all(&self, repo: &Path, rev: &str) -> String {
        Self::out(self.git(repo).args(["ls-tree", "-r", "--name-only", rev])).unwrap_or_default()
    }
    fn input_trees(&self, repo: &Path, tree: &str) -> Result<String, String> {
        let list = |args: &[&str]| {
            Self::out(self.git(repo).args(args).arg(tree))
                .map_err(|(rc, e)| format!("git ls-tree {tree}: exit {rc}: {e}"))
        };
        Ok(list(&["ls-tree", "-r", "-d"])? + &list(&["ls-tree"])?)
    }
    fn ls_tree_has(&self, repo: &Path, rev: &str, path: &str) -> bool {
        Self::out(self.git(repo).args(["ls-tree", "--name-only", rev, path]))
            .map(|s| s.lines().any(|l| l.contains(path)))
            .unwrap_or(false)
    }

    fn bash_n(&self, content: &[u8]) -> Result<(), String> {
        let p = std::env::temp_dir().join(format!("spira-gate-{}.sh", std::process::id()));
        if fs::write(&p, content).is_err() {
            return Ok(());
        }
        let o = spira_config::bounded::bounded("bash")
            .arg("-n")
            .arg(&p)
            .stdin(Stdio::null())
            .output();
        let _ = fs::remove_file(&p);
        match o {
            Ok(o) if !o.status.success() => Err(trim_nl(format!(
                "{}{}",
                String::from_utf8_lossy(&o.stdout),
                String::from_utf8_lossy(&o.stderr)
            ))),
            _ => Ok(()),
        }
    }
    fn exclude_filter(&self, exclude: &Path, names: &str) -> String {
        let Ok(mut child) = spira_config::bounded::bounded("bash")
            .arg(exclude)
            .arg("filter")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        else {
            return String::new();
        };
        if let Some(mut si) = child.stdin.take() {
            let n = names.to_string();
            std::thread::spawn(move || {
                let _ = si.write_all(n.as_bytes());
            });
        }
        child
            .wait_with_output()
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default()
    }
    fn commit_cite(&self, spira_lc: &Path, repo: &Path, base: &str, branch: &str) -> (i32, String) {
        // batch-job: runs a gate, build or forge script that takes as long as its work
        let o = Command::new(spira_lc)
            .arg("cite-check")
            .arg("--repo")
            .arg(repo)
            .arg("--base")
            .arg(base)
            .arg("--branch")
            .arg(branch)
            .env("SPIRA_HOME", &self.home)
            .stdin(Stdio::null())
            .counted()
            .output();
        match o {
            Ok(o) => (
                o.status.code().unwrap_or(-1),
                trim_nl(format!(
                    "{}{}",
                    String::from_utf8_lossy(&o.stdout),
                    String::from_utf8_lossy(&o.stderr)
                )),
            ),
            Err(e) => (2, e.to_string()),
        }
    }
    fn skew_foreign(&self, skew: &Path, repo: &Path, base: &str, branch: &str) -> (i32, String) {
        // `skew` is a compiled binary now (sp-yyk47), executed directly — never wrapped in
        // `bash`, unlike the retired `skew.sh`. skew.sh found lib.sh beside its OWN script
        // ($(dirname "$0")); `skew` does the release-relative equivalent from its own
        // `current_exe()`, which — resolved through a symlinked release `bin/`, as every
        // gate fixture builds one — can canonicalize to a path with no `../spira` sibling
        // at all. SPIRA_HOME is passed explicitly, the same value `--home` gave this
        // process, so `skew` finds lib.sh regardless of how its own binary was reached.
        // batch-job: this runs whatever its caller names, as long as that takes
        let o = Command::new(skew)
            .arg("foreign")
            .arg(repo)
            .arg(base)
            .arg(branch)
            .env("SPIRA_HOME", &self.home)
            .stdin(Stdio::null())
            .counted()
            .output();
        match o {
            Ok(o) => (
                o.status.code().unwrap_or(-1),
                trim_nl(format!(
                    "{}{}",
                    String::from_utf8_lossy(&o.stdout),
                    String::from_utf8_lossy(&o.stderr)
                )),
            ),
            Err(e) => (3, e.to_string()),
        }
    }
    fn sweep(&self, sweep: &Path, repo: &Path) {
        // batch-job: runs a gate, build or forge script that takes as long as its work
        let _ = Command::new("bash")
            .arg(sweep)
            .arg(repo)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .counted()
            .status();
    }
    fn push_metrics(&self, run: &crate::telemetry::GateRun) {
        crate::telemetry::push_metrics(&crate::telemetry::metrics_sink(), run);
    }
    fn publish(&self, messages: &[(String, serde_json::Value)]) {
        crate::publish::send(spira_pub::Publisher::new("gate"), messages);
    }
    fn otlp_endpoint(&self) -> String {
        collector_endpoint(spira_config::process::cfg)
    }
    fn cgroup_mark(&self) -> Option<spira_otel::cgroup::Mark> {
        spira_otel::cgroup::Mark::own()
    }
    fn build_mark(&self, tree: &Path) -> Option<std::time::SystemTime> {
        let mark = tree.join("target").join(".build-mark");
        fs::write(&mark, "").ok()?;
        fs::metadata(&mark).ok()?.modified().ok()
    }
    fn written_before(
        &self,
        tree: &Path,
        paths: &[&str],
        mark: std::time::SystemTime,
    ) -> Option<u64> {
        let mut older = 0;
        for p in paths {
            older += u64::from(fs::metadata(tree.join(p)).ok()?.modified().ok()? < mark);
        }
        Some(older)
    }
    fn written_bytes(&self) -> Option<u64> {
        let m = spira_otel::cgroup::Mark::own()?;
        (!m.counters.io.is_empty()).then(|| m.counters.io.iter().map(|d| d.write_bytes).sum())
    }
    fn dir_bytes(&self, p: &Path) -> Option<u64> {
        match fs::canonicalize(p) {
            Ok(d) => Some(crate::target::size_of(&d)),
            Err(e)
                if e.kind() == std::io::ErrorKind::NotFound && fs::symlink_metadata(p).is_err() =>
            {
                Some(0)
            }
            Err(_) => None,
        }
    }
    fn emit_op(&self, op: &spira_otel::ops::Op) {
        spira_otel::ops::emit(&self.otlp_endpoint(), "spira-gate", op);
    }
    fn yield_sh(&self, y: &Path, run: &str, args: &[&str]) -> String {
        spira_config::bounded::timeout()
            .arg(YIELD_DEADLINE_SECS)
            .arg("bash")
            .arg(y)
            .args(args)
            .env("SPIRA_RUN", run)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .counted()
            .output()
            .map_or_else(
                |e| format!("yield: the recorder did not run: {e}"),
                |o| String::from_utf8_lossy(&o.stderr).trim().to_string(),
            )
    }
    fn lc_certify(
        &self,
        bead: &str,
        tip: &str,
        outcome: &str,
        detail: &str,
        step: &str,
        message: &str,
        deny: &str,
        started: &str,
    ) -> Called {
        called(
            spira_config::bounded::bounded("spira-lc")
                .args([
                    "certify", bead, tip, outcome, detail, "gate", step, message, deny, started,
                ])
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .stdout(Stdio::piped())
                .output(),
        )
    }
    fn lc_row(&self, bead: &str) -> Called {
        called(
            spira_config::bounded::bounded("spira-lc")
                .args(["show", bead])
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .stdout(Stdio::piped())
                .output(),
        )
    }
    fn lc_failure(
        &self,
        bead: &str,
        tip: &str,
        files: &[String],
        output: &str,
        inherited: &[String],
        full: Option<&str>,
    ) {
        let (why, steps) = spira_config::ejection::charged_steps(output, inherited);
        let _ = spira_config::ejection::record(
            &spira_config::ejection::cli,
            bead,
            tip,
            files,
            &why,
            &steps,
            "gate",
            full,
        );
    }
    fn keep_logs(&self, beads: &[&str], files: &[(String, Vec<u8>)]) -> Option<String> {
        let kept = spira_config::process::cfg("SPIRA_RUN")
            .and_then(|run| {
                spira_config::process::cfg_parse::<u32>("SPIRA_SENDBACK_KEEP_DAYS")
                    .map(|days| (run, days))
            })
            .and_then(|(run, days)| {
                spira_config::ejection::keep_and_reference(
                    &spira_config::ejection::cli,
                    Path::new(&run),
                    beads,
                    "gate",
                    files,
                    days,
                )
            });
        kept.map_err(|e| eprintln!("gate: send-back logs not kept: {e}"))
            .ok()
    }

    fn lc_prior_failures(&self, since: i64) -> Result<Vec<(String, String)>, String> {
        spira_config::ejection::prior(&spira_config::ejection::cli, since)
    }
    fn file_base_red(&self, repo: &str, test: &str, title: &str, body: &str) -> Result<(), String> {
        incident::intake::file_payload_with(title, body.as_bytes(), |e| {
            base_red_tune(e, repo, test)
        })
    }
    fn file_flip_fix(
        &self,
        bead: &str,
        repo: &str,
        test: &str,
        title: &str,
        body: &str,
    ) -> Result<String, String> {
        let run = spira_config::process::cfg("SPIRA_RUN")?;
        crate::flip::file_flip(
            &spira_config::bounded::Bounded::output,
            &Path::new(&run).join("tmp"),
            repo,
            title,
            body,
            Some(bead),
            &crate::ports::flip_test_id(test).unwrap_or_else(|| test.to_string()),
        )
    }
    fn gate_judge(&self, ask: &crate::ports::JudgeAsk) -> Result<crate::ports::Judged, String> {
        let cfg = |k: &str| spira_config::process::cfg(k);
        let (agent, model, run) = (
            cfg("SPIRA_AGENT")?,
            cfg("SPIRA_GATE_JUDGE_MODEL")?,
            cfg("SPIRA_RUN")?,
        );
        crate::judge::ask(&agent, &model, &Path::new(&run).join("gate-judge"), ask)
    }
    fn judge_flip(&self, ask: &crate::ports::FlipAsk) -> Result<crate::ports::FlipJudged, String> {
        let cfg = |k: &str| spira_config::process::cfg(k);
        let (agent, model, run) = (
            cfg("SPIRA_AGENT")?,
            cfg("SPIRA_GATE_JUDGE_MODEL")?,
            cfg("SPIRA_RUN")?,
        );
        crate::judge::ask_flip(&agent, &model, &Path::new(&run).join("gate-judge"), ask)
    }
    fn diff_text(&self, repo: &Path, base: &str, rev: &str) -> Result<String, String> {
        let o = self
            .git(repo)
            .args(["diff", "--no-color", base, rev])
            .counted()
            .output()
            .map_err(|e| format!("git: {e}"))?;
        if !o.status.success() {
            return Err(String::from_utf8_lossy(&o.stderr).into_owned());
        }
        Ok(String::from_utf8_lossy(&o.stdout).into_owned())
    }
    fn registry_history(&self, test: &str) -> Result<String, String> {
        let bin = spira_config::release_env::tool("test-registry")?;
        crate::flip::registry_history(&bin, &self.home, test)
    }
    fn fix_records(&self) -> Box<dyn crate::flip::FixRecords + '_> {
        Box::new(crate::flip::StoreRecords::new(self.home.clone()))
    }
    fn registry_disable(
        &self,
        test: &str,
        bead: &str,
        reason: &str,
    ) -> Result<crate::flip::DisabledRow, String> {
        let bin = spira_config::release_env::tool("test-registry")?;
        crate::flip::registry_disable(&bin, &self.home, test, bead, reason, "gate")
    }
    fn lc_gate_start(&self, bead: &str) {
        let _ = spira_config::bounded::bounded("spira-lc")
            .args([
                "fact",
                "add",
                bead,
                "--kind",
                fact_kind::GATE_START.as_str(),
                "--actor",
                "gate",
            ])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .stdout(Stdio::null())
            .status();
    }
    fn harness_hash(&self) -> Option<String> {
        let mut buf = Vec::new();
        // The release is immutable, so its identity covers every composer, fence and tool it
        // carries — not only the gate binary a change may leave byte-identical.
        if let Some(rel) =
            std::env::var_os(spira_config::RELEASE_ENV).and_then(|r| fs::canonicalize(r).ok())
        {
            buf.extend(rel.as_os_str().as_encoded_bytes());
        }
        for f in ["gate.sh", "exclude.sh"] {
            if let Ok(mut h) = File::open(self.home.join(f)) {
                let _ = h.read_to_end(&mut buf);
            }
        }
        // `skew` is a compiled binary now (sp-yyk47), resolved on PATH like every other
        // release tool (sp-gypjk) rather than found beside gate.sh/exclude.sh in `home`.
        if let Some(skew) = self.which("skew") {
            if let Ok(mut h) = File::open(skew) {
                let _ = h.read_to_end(&mut buf);
            }
        }
        if let Ok(exe) = std::env::current_exe() {
            buf.extend(fs::read(exe).ok()?);
        }
        Some(crate::key::sha256_hex(&buf))
    }

    fn admission_try(&self, dir: &Path, slot: u64, who: &str) -> bool {
        let Ok(f) = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(dir.join(format!("slot.{slot}.lock")))
        else {
            return false;
        };
        if Self::flock_nb(&f) {
            self.admission.borrow_mut().push(f);
            use spira_config::admission as adm;
            let me = std::process::id();
            let start = adm::Procs::start_of(&adm::RealProcs, me).unwrap_or(0);
            let _ = fs::write(
                dir.join(format!("slot.{slot}.holder")),
                adm::gate_holder_line(me, start, who, adm::now_epoch()),
            );
            return true;
        }
        false
    }
    fn admission_wait_line(&self, run: &str, par: u64) -> String {
        use spira_config::admission as adm;
        let o = adm::gate_occupancy(Path::new(run), par);
        adm::wait_line(adm::Pool::Gate, par, &o.holders, adm::now_epoch())
    }
    fn tree_lock_open(&self, lock: &Path) -> bool {
        match OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(lock)
        {
            Ok(f) => {
                *self.tree_lock.borrow_mut() = Some((f, lock.to_path_buf()));
                true
            }
            Err(_) => false,
        }
    }
    fn tree_lock_try(&self) -> bool {
        use std::os::unix::fs::MetadataExt;
        let mut slot = self.tree_lock.borrow_mut();
        let Some((f, path)) = slot.as_mut() else {
            return false;
        };
        if !Self::flock_nb(f) {
            return false;
        }
        let same = match (f.metadata(), fs::metadata(&*path)) {
            (Ok(held), Ok(at)) => (held.dev(), held.ino()) == (at.dev(), at.ino()),
            _ => false,
        };
        if same {
            return true;
        }
        match OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&*path)
        {
            Ok(n) => *f = n,
            Err(_) => return false,
        }
        false
    }
    fn write_holder(&self, p: &Path) {
        let pgid = unsafe { libc::getpgid(0) };
        let _ = fs::write(p, format!("{} {}\n", std::process::id(), pgid));
    }
    fn checkout(&self, repo: &Path, tree: &Path, rev: &str, want: &str) -> Result<(), String> {
        let mut git =
            |args: &[&OsStr]| scratch_tree::answer(self.git(repo).args(args).counted().output());
        let cannot = |why: String| {
            format!(
                "gate: cannot create a gate worktree at {}: {why}",
                tree.display()
            )
        };
        if scratch_tree::half_made(tree) {
            scratch_tree::clear_broken(&mut git, tree).map_err(cannot)?;
        }
        let mut add = || {
            self.lib(
                r#"spira_prune_worktrees "$1" >/dev/null 2>&1"#,
                &[&repo.to_string_lossy()],
            );
            scratch_tree::add(&mut git, &["-q", "--detach"], tree, rev).map_err(cannot)
        };
        let quiet = |c: &mut Command| {
            c.stdout(Stdio::null())
                .stderr(Stdio::null())
                .counted()
                .status()
                .map(|s| s.success())
                .unwrap_or(false)
        };
        if !tree.join(".git").exists() {
            add()?;
        } else {
            if !quiet(
                self.git(tree)
                    .args(["checkout", "-q", "--force", "--detach", rev]),
            ) {
                eprintln!("gate: reuse checkout failed; recreating worktree");
                quiet(
                    self.git(repo)
                        .args(["worktree", "remove", "--force"])
                        .arg(tree),
                );
                add()?;
            }
            quiet(self.git(tree).args(["clean", "-xdff", "-e", "target"]));
            let _ = File::open(tree).and_then(|d| d.set_modified(SystemTime::now()));
        }
        let have = Self::out(self.git(tree).args(["rev-parse", "HEAD"]))
            .map(trim_nl)
            .unwrap_or_default();
        if have == want {
            return Ok(());
        }
        Err(format!(
            "gate: {} is at {}, not {rev} ({want}) — refusing to judge a tree it cannot identify",
            tree.display(),
            if have.is_empty() { "nothing" } else { &have }
        ))
    }
    fn install_tools(
        &self,
        tree: &Path,
        pkgs: &[String],
        dir: &Path,
        tree_id: &str,
    ) -> Result<(), String> {
        install_tools_at(tree, pkgs, dir, tree_id)
    }
    fn build_wrapper(
        &self,
        path: &str,
        setting: &str,
    ) -> Result<spira_config::build::Wrapper, String> {
        spira_config::build::wrapper(path, Some(setting))
    }
    fn target_on_tmpfs(
        &self,
        tree: &Path,
        explicit_root: &str,
        run: &str,
        lim: &crate::target::Limits,
        builder: Option<&crate::ports::Builder>,
        of: BuildsFor<'_>,
    ) -> Result<TargetOutcome, String> {
        use crate::target;
        let BuildsFor { repo, path } = of;
        let Some(root) = target::root(
            explicit_root,
            run,
            target::on_tmpfs(Path::new(system_paths::TMP)),
        ) else {
            return Ok(TargetOutcome {
                line: format!("gate: no tmpfs for the build (/tmp is not one and SPIRA_GATE_TARGET_ROOT is unset) — {} builds in the tree", tree.display()),
                build_dir: BuildDir::Cold { builder: BuilderMiss::None, pool: PoolMiss::NoTmpfs },
                prebuild_wait_secs: None,
                builder_unused: builder.map(|_| "no-tmpfs".to_string()),
            });
        };
        let trees = tree.parent().unwrap_or(Path::new("/"));
        let held = |name: &str| target::held_by_gate(Path::new(run), name);
        let p = target::prepare(&root, trees, tree, lim, &target::free_mib, &held)?;
        let mut line = format!("gate: build on {}", p.dir.display());
        let waiting = Instant::now();
        let mut prebuild_wait_secs = None;
        if let Some(commit) = crate::warm::await_prebuild(&root, repo, tree) {
            prebuild_wait_secs = Some(waiting.elapsed().as_secs());
            line.push_str(&format!("\ngate: waited for the prebuild of {commit}"));
        }
        let mut builder_unused = None;
        // At the tip it tested, the builder's folder holds this branch's own programs.
        let builder = builder.filter(|b| {
            let past = (!b.tested)
                .then(|| crate::warm::landed_past(&root, repo, tree, &b.tip))
                .flatten();
            let Some(commit) = past else {
                return true;
            };
            let short: String = commit.chars().take(12).collect();
            builder_unused = Some(format!("built-without-{short}"));
            line.push_str(&format!(
                "\ngate: builder directory {} not used (it was built without {commit}, which the pool holds)",
                b.dir.display()
            ));
            self.drop_reservation(b);
            false
        });
        let mut miss = BuilderMiss::None;
        let build_dir = match builder.map(|b| self.build_in(tree, b)) {
            Some(Ok(l)) => {
                line.push_str(&format!("\n{l}"));
                self.pooled
                    .borrow_mut()
                    .insert(tree.to_path_buf(), root.clone());
                BuildDir::Builder
            }
            tried => {
                if let (Some(Err((m, why))), Some(b)) = (tried, builder) {
                    miss = m;
                    builder_unused = Some(m.word().to_string());
                    line.push_str(&format!(
                        "\ngate: builder directory {} not used ({why}) — building as without one",
                        b.dir.display()
                    ));
                }
                let clean = |dir: &Path| self.clean_own(tree, dir, path, false, repo);
                let debug = p.dir.join("debug");
                let started = crate::warm::warm_start(&root, repo, &debug, tree, &clean);
                let adopted = matches!(&started, Some((crate::warm::Adopted::From(_), _)));
                let recorded = if adopted {
                    Ok(())
                } else {
                    for f in crate::warm::RECORD {
                        let _ = fs::remove_file(p.dir.join(f));
                    }
                    clean(&p.dir)
                };
                match recorded {
                    Ok(()) => {
                        self.recorded
                            .borrow_mut()
                            .insert(tree.to_path_buf(), path.to_string());
                    }
                    Err(e) => line.push_str(&format!(
                        "\ngate: the build directory is not recorded and will not be handed on ({e})"
                    )),
                }
                match started {
                    Some((adopted, warm)) => {
                        line.push_str(&format!("\n{warm}"));
                        match adopted {
                            crate::warm::Adopted::From(from) => BuildDir::Warm { from },
                            crate::warm::Adopted::Discarded => BuildDir::Cold {
                                builder: miss,
                                pool: PoolMiss::Discarded,
                            },
                            crate::warm::Adopted::Failed => BuildDir::Cold {
                                builder: miss,
                                pool: PoolMiss::Failed,
                            },
                        }
                    }
                    None => BuildDir::Cold {
                        builder: miss,
                        pool: if p.pool_shed {
                            PoolMiss::Shed
                        } else {
                            PoolMiss::Empty
                        },
                    },
                }
            }
        };
        if p.disk_freed_mib > 0 {
            line.push_str(&format!(
                " ({} MiB of build output moved off the disk)",
                p.disk_freed_mib
            ));
        }
        if !p.orphans.is_empty() || !p.evicted.is_empty() {
            line.push_str(&format!(
                "; removed {} orphaned and evicted {} least recently used target(s)",
                p.orphans.len(),
                p.evicted.len()
            ));
        }
        Ok(TargetOutcome {
            line,
            build_dir,
            prebuild_wait_secs,
            builder_unused,
        })
    }
    fn prebuild_claim(
        &self,
        explicit_root: &str,
        run: &str,
        repo: &str,
        landref: &dyn Fn() -> Option<String>,
    ) -> Result<Option<String>, String> {
        use crate::target;
        let root = target::root(
            explicit_root,
            run,
            target::on_tmpfs(Path::new(system_paths::TMP)),
        )
        .ok_or("there is no tmpfs to hold a build for the next gate")?;
        let lock = crate::warm::prebuild_lock(&root, repo).map_err(|e| e.to_string())?;
        // Read under the lock: landings that queued behind it are one build.
        let commit = landref().ok_or("the landing ref does not resolve to a commit")?;
        if crate::warm::landed(&root, repo).as_deref() == Some(commit.as_str()) {
            return Ok(None);
        }
        crate::warm::announce_prebuild(&root, repo, &commit).map_err(|e| e.to_string())?;
        *self.prebuilding.borrow_mut() = Some(lock);
        Ok(Some(commit))
    }
    fn prebuild_take_round(&self, of: &RoundBuild<'_>) -> Result<(), String> {
        use crate::target;
        let root = target::root(
            of.explicit_root,
            of.run,
            target::on_tmpfs(Path::new(system_paths::TMP)),
        )
        .ok_or("there is no tmpfs to hold a build for the next gate")?;
        let asked = spira_config::bounded::bounded("rustc")
            .arg("-vV")
            .env("PATH", of.path)
            .current_dir(of.repo_path)
            .output()
            .map_err(|e| format!("rustc -vV: {e}"))?;
        if !asked.status.success() {
            return Err("rustc -vV failed, so the round's compiler cannot be compared".into());
        }
        let rustc = crate::handoff::rustc_id(&String::from_utf8_lossy(&asked.stdout));
        crate::handoff::promote(&root, of.repo, of.commit, of.tree, &rustc)?;
        self.eprint(&crate::warm::bound(&root, of.repo, of.cap_mib << 20));
        Ok(())
    }
    fn target_room(&self, explicit_root: &str, run: &str) -> String {
        use crate::target;
        let Some(root) = target::root(
            explicit_root,
            run,
            target::on_tmpfs(Path::new(system_paths::TMP)),
        ) else {
            return "gate: the build ran in its tree (no target root)".into();
        };
        let held = target::size_of(&root) / (1024 * 1024);
        let free =
            |p: &Path| target::free_mib(p).map_or("unreadable".to_string(), |m| format!("{m} MiB"));
        format!(
            "gate: target root {}: {} writable by this user (quota or filesystem, whichever is less), gate targets hold {held} MiB there",
            root.display(),
            free(&root)
        )
    }
    fn target_intact(&self, tree: &Path) -> bool {
        crate::target::intact(tree)
    }
    fn absent_bins(&self, tree: &Path, bins: &[String]) -> Vec<String> {
        let debug = tree.join("target/debug");
        bins.iter()
            .filter(|b| !debug.join(b).is_file())
            .cloned()
            .collect()
    }
    fn note_first_build(&self, profile_dir: &Path, secs: u64) {
        spira_config::build_dir::note_first_build(profile_dir, Duration::from_secs(secs));
    }
    fn note_built(&self, tree: &Path) {
        if let Some((lease, _, _)) = self.leases.borrow().get(tree) {
            match crate::warm::compiled_hashes(lease.dir()) {
                Ok(ran) => {
                    self.ran.borrow_mut().insert(tree.to_path_buf(), ran);
                }
                Err(e) => self.eprint(&format!(
                    "gate: the builder's directory will not join the warm pool ({e})"
                )),
            }
        }
    }
    fn release_target(
        &self,
        tree: &Path,
        keep_release: bool,
        hand_on: bool,
        cap_mib: u64,
        repo: &str,
    ) {
        let recorded = self.recorded.borrow_mut().remove(tree);
        if let (true, Some(path)) = (hand_on, recorded) {
            let own = fs::read_link(tree.join("target").join("debug")).ok();
            if let Some(dir) = own.as_deref().and_then(Path::parent) {
                match self.clean_own(tree, dir, &path, true, repo) {
                    Ok(()) => {
                        if let Some(line) = crate::warm::donate_tree(tree, repo, cap_mib) {
                            self.eprint(&line);
                        }
                    }
                    Err(e) => self.eprint(&format!(
                        "gate: could not record the tree {} holds ({e}) — not handed on",
                        dir.display()
                    )),
                }
            }
        }
        crate::target::release_tree(tree, keep_release);
        let ran = self.ran.borrow_mut().remove(tree);
        let pooled = self.pooled.borrow_mut().remove(tree);
        if let Some((mut lease, path, bead)) = self.leases.borrow_mut().remove(tree) {
            lease.note_root(tree);
            if let Err(e) = spira_config::build_dir::clean(
                &self.home.join(spira_config::build_dir::CLEAN_SCRIPT),
                tree,
                lease.dir(),
                &path,
                true,
                &bead,
                Some(repo),
            ) {
                self.eprint(&format!("gate: could not record the tree {} holds ({e}) — the next lease cleans its workspace crates", lease.dir().display()));
            } else if let (true, Some(root), Some(ran)) = (hand_on, pooled, ran) {
                let dir = lease.dir();
                if let Some(line) =
                    crate::warm::donate_shared(&root, repo, dir, tree, &ran, cap_mib)
                {
                    self.eprint(&line);
                }
            }
            self.release_lease(lease, &bead);
        }
    }
    fn lc_build_dir(&self, bead: &str) -> Option<(String, PathBuf)> {
        let out = spira_config::bounded::bounded("spira-lc")
            .args([
                "fact",
                "list",
                "--ids",
                bead,
                "--kinds",
                fact_kind::BUILD_DIR.as_str(),
            ])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()
            .filter(|o| o.status.success())?;
        newest_build_dir(&String::from_utf8_lossy(&out.stdout))
    }
    fn remove_worktree(&self, repo: &Path, tree: &Path) {
        let _ = self
            .git(repo)
            .args(["worktree", "remove", "--force"])
            .arg(tree)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .counted()
            .status();
    }

    fn run_gate(
        &self,
        tree: &Path,
        env: &[(String, String)],
        timeout: &str,
        cmd: &str,
    ) -> (i32, String) {
        self.run_watched(tree, env, timeout, None, None, cmd)
    }

    fn probe(&self, dir: &Path, env: &[(String, String)], argv: &[String]) -> Option<String> {
        let (program, args) = argv.split_first()?;
        let mut c = spira_config::bounded::bounded_for(program, "60");
        c.current_dir(dir).env_clear().stdin(Stdio::null());
        for arg in args {
            c.arg(arg);
        }
        for (k, v) in spira_config::vtime::passthrough() {
            c.env(k, v);
        }
        for (k, v) in env {
            c.env(k, v);
        }
        if let Some((k, home)) = tree_home_env(dir) {
            c.env(k, home);
        }
        let out = c.output().ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    }

    fn run_build(
        &self,
        tree: &Path,
        env: &[(String, String)],
        timeout: &str,
        stall: u64,
        cmd: &str,
    ) -> (i32, String) {
        self.run_watched(
            tree,
            env,
            timeout,
            Some(StallWatch {
                bound_ms: stall * 1000,
                sample_ms: SAMPLE_MS,
                cpu: &own_cgroup_cpu_usec,
            }),
            None,
            cmd,
        )
    }

    fn run_clocked(
        &self,
        tree: &Path,
        env: &[(String, String)],
        timeout: &str,
        deadline: u64,
        stall: u64,
        cmd: &str,
    ) -> (i32, String) {
        self.run_watched(
            tree,
            env,
            timeout,
            Some(StallWatch {
                bound_ms: stall * 1000,
                sample_ms: SAMPLE_MS,
                cpu: &own_cgroup_cpu_usec,
            }),
            Some(deadline),
            cmd,
        )
    }

    fn now(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    }
    fn now_ms(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    }
    fn stamp(&self) -> u64 {
        spira_config::vtime::now_epoch()
    }
    fn utc(&self) -> String {
        utc_of(self.now())
    }
    fn sleep_ms(&self, ms: u64) {
        std::thread::sleep(Duration::from_millis(ms));
    }
    fn pid(&self) -> u32 {
        std::process::id()
    }
    fn signalled(&self) -> bool {
        SIGNALLED.load(Ordering::SeqCst)
            || self.cancel.borrow().as_ref().is_some_and(|p| p.is_file())
    }
    fn machine_save(&self, run: &Path, r: &crate::machine::Run) -> Result<(), String> {
        *self.cancel.borrow_mut() = Some(crate::machine::cancel_path(run, &r.id));
        crate::machine::save(run, r)
    }
    fn machine_cancelled(&self, run: &Path, id: &str) -> Option<&'static str> {
        crate::machine::cancel_cause(run, id)
    }
    fn machine_clear_cancel(&self, run: &Path, id: &str) {
        crate::machine::clear_cancel(run, id)
    }
    fn eprint(&self, s: &str) {
        eprintln!("{s}");
    }
}

const NOVERDICT_RC: i32 = crate::engine::NOVERDICT;

/// The tree's own `spira/` when it carries a key registry: the tools a trial builds from the tree
/// read the registry of the tree they were built from, so a branch that adds a key and a reader
/// of it passes its own gate. A tree with no registry (another repository's) keeps the release's.
fn tree_home(tree: &Path) -> Option<PathBuf> {
    let home = tree.join("spira");
    home.join("conf.d").is_dir().then_some(home)
}

/// The variable that points a tool at the harness a tree carries.
fn tree_home_env(tree: &Path) -> Option<(&'static str, PathBuf)> {
    tree_home(tree).map(|home| ("SPIRA_HOME", home))
}

/// [`World::install_tools`] on the filesystem (sp-g9f3t). Copies, never links: a hard link
/// into `target/debug` would change under the next build of a different tree.
pub fn install_tools_at(
    tree: &Path,
    pkgs: &[String],
    dir: &Path,
    tree_id: &str,
) -> Result<(), String> {
    install_from(&tree.join("target").join("debug"), pkgs, dir, tree_id)
}

/// [`install_tools_at`] from any directory of built binaries (`<src>/<pkg>`).
pub fn install_from(
    src_dir: &Path,
    pkgs: &[String],
    dir: &Path,
    tree_id: &str,
) -> Result<(), String> {
    let parent = dir
        .parent()
        .ok_or_else(|| format!("gate: {} has no parent directory", dir.display()))?;
    fs::create_dir_all(parent)
        .map_err(|e| format!("gate: cannot create {}: {e}", parent.display()))?;
    // Every other keyed directory goes first: the tree is locked for this trial, so nothing
    // else reads them, and none of them may be mistaken for this tree's.
    if let Ok(rd) = fs::read_dir(parent) {
        for e in rd.flatten() {
            if e.path() != dir {
                let p = e.path();
                let _ = if p.is_dir() {
                    fs::remove_dir_all(&p)
                } else {
                    fs::remove_file(&p)
                };
            }
        }
    }
    let _ = fs::remove_dir_all(dir);
    let tmp = PathBuf::from(format!("{}.tmp", dir.display()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).map_err(|e| format!("gate: cannot create {}: {e}", tmp.display()))?;
    for p in pkgs {
        let src = src_dir.join(p);
        fs::copy(&src, tmp.join(p)).map_err(|e| {
            let _ = fs::remove_dir_all(&tmp);
            format!(
                "gate: cannot install {} into {}: {e}",
                src.display(),
                tmp.display()
            )
        })?;
    }
    fs::write(tmp.join(crate::def::TOOLS_STAMP), format!("{tree_id}\n"))
        .and_then(|_| fs::rename(&tmp, dir))
        .map_err(|e| {
            let _ = fs::remove_dir_all(&tmp);
            format!(
                "gate: cannot stamp {} for tree {tree_id}: {e}",
                dir.display()
            )
        })
}

/// `date -u +%Y-%m-%dT%H:%M:%SZ` for an epoch.
pub fn utc_of(t: u64) -> String {
    let days = (t / 86400) as i64;
    let rem = t % 86400;
    // civil_from_days (Howard Hinnant).
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

const SAMPLE_MS: u64 = 2000;

struct StallWatch<'a> {
    bound_ms: u64,
    sample_ms: u64,
    cpu: &'a dyn Fn() -> Option<u64>,
}

/// A Mac's coalition stands in for the cgroup: both are the unit this process runs in.
#[cfg(target_os = "macos")]
fn own_cgroup_cpu_usec() -> Option<u64> {
    use spira_provider_sdk::process::{coalition, coalition_cpu_usec};
    coalition_cpu_usec(coalition(std::process::id())?)
}

#[cfg(not(target_os = "macos"))]
fn own_cgroup_cpu_usec() -> Option<u64> {
    spira_otel::cgroup::Mark::own().map(|m| m.counters.cpu_usec)
}

fn end_group(pgid: i32) {
    unsafe {
        libc::kill(-pgid, libc::SIGTERM);
    }
    for _ in 0..20 {
        if unsafe { libc::kill(-pgid, 0) } != 0 {
            return;
        }
        // waits-on: the process group's exit; cap 2s
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = spira_provider_sdk::process::kill_group(pgid);
}

#[cfg(test)]
mod tests {
    #[test_id(tpb6x1c)]
    #[test]
    fn a_probe_finds_its_program_on_the_handed_path_and_answers_only_on_success() {
        let d = testkit::TempDir::new("gate-probe");
        testkit::git(d.path(), &["init", "-q", "-b", "main"]);
        testkit::git(d.path(), &["commit", "-q", "--allow-empty", "-m", "base"]);
        testkit::git(d.path(), &["tag", "v1"]);
        let w = crate::real::Real::new(d.path().to_path_buf());
        let env = [("PATH".to_string(), std::env::var("PATH").unwrap())];
        let ask = |argv: &[&str]| {
            let argv: Vec<String> = argv.iter().map(|a| a.to_string()).collect();
            crate::ports::World::probe(&w, d.path(), &env, &argv)
        };
        assert_eq!(ask(&["git", "tag", "--list"]).as_deref(), Some("v1\n"));
        assert_eq!(ask(&["git", "no-such-verb"]), None);
        assert_eq!(ask(&["no-such-program"]), None);
    }

    #[test_id(t7jto19)]
    #[test]
    fn a_base_red_incident_declares_it_has_no_clear_and_keeps_its_reference() {
        let mut declared = None;
        let got = incident::intake::declaration_of(|e| {
            crate::real::base_red_tune(e, "spira", "t::x::t0aaaaa");
            declared = e.reference.clone();
        });
        assert_eq!(got, incident::clear::no_clear());
        assert_eq!(
            declared,
            Some(crate::ports::base_red_reference("spira", "t::x::t0aaaaa"))
        );
    }

    use crate::ports::World;
    use crate::telemetry::{BuildDir, BuilderMiss, PoolMiss};

    #[test_id(ts0ten9)]
    #[test]
    fn the_test_result_endpoint_is_the_collector_key_and_an_unreadable_one_sends_nothing() {
        assert_eq!(
            crate::real::collector_endpoint(|k| Ok(format!("{k}:1"))),
            "SPIRA_OTEL_COLLECTOR_ENDPOINT:1"
        );
        assert_eq!(
            crate::real::collector_endpoint(|k| Err(format!("{k} is not declared"))),
            ""
        );
    }

    #[test_id(tywtqsg)]
    #[test]
    fn a_tree_lock_unlinked_under_its_holder_is_not_held_and_the_next_try_locks_the_new_file() {
        let d = testkit::TempDir::new("gate-real-lock");
        let lock = d.path().join(".gate.h.x.lock");
        let w = crate::real::Real::new(d.path().to_path_buf());
        assert!(w.tree_lock_open(&lock));
        std::fs::remove_file(&lock).unwrap();
        std::fs::write(&lock, "").unwrap();
        assert!(
            !w.tree_lock_try(),
            "the descriptor names an inode the path no longer does"
        );
        assert!(
            w.tree_lock_try(),
            "the reopened file is the one at the path"
        );
    }

    #[test_id(tk7p3wd)]
    #[test]
    fn a_gate_tree_a_killed_worktree_add_left_locked_is_replaced_and_a_refused_one_says_why() {
        use crate::ports::World;
        let d = testkit::TempDir::new("gate-real-killed-add");
        let repo = d.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        testkit::git(&repo, &["init", "-q", "-b", "main"]);
        testkit::git(&repo, &["commit", "-q", "--allow-empty", "-m", "base"]);
        let head = testkit::git(&repo, &["rev-parse", "HEAD"]);
        let head = head.trim();
        let tree = d.path().join("trees/.gate.r.b");
        let w = crate::real::Real::new(d.path().to_path_buf());

        for keep_dir in [false, true] {
            w.checkout(&repo, &tree, head, head).unwrap();
            let link = std::fs::read_to_string(tree.join(".git")).unwrap();
            let admin = std::path::PathBuf::from(link.trim().strip_prefix("gitdir: ").unwrap());
            std::fs::write(admin.join("locked"), "initializing").unwrap();
            if !keep_dir {
                std::fs::remove_dir_all(&tree).unwrap();
            }
            w.checkout(&repo, &tree, head, head).unwrap();
            assert!(!admin.join("locked").exists(), "keep_dir {keep_dir}");
            std::fs::remove_dir_all(&tree).unwrap();
            testkit::git(&repo, &["worktree", "prune"]);
        }

        let said = w.checkout(&repo, &tree, "no-such-rev", head).unwrap_err();
        assert!(said.contains("invalid reference: no-such-rev"), "{said}");
    }

    #[test_id(t0db818)]
    #[test]
    fn every_retired_var_the_gate_resolves_is_a_registered_key() {
        let home = testkit::manifest_dir().join("../spira");
        let missing: Vec<&str> = crate::real::RETIRED_VARS
            .iter()
            .copied()
            .filter(|k| !spira_config::registry::declares_key(&home, k))
            .collect();
        assert!(
            missing.is_empty(),
            "RETIRED_VARS names keys the registry no longer declares: {missing:?}"
        );
    }

    #[test_id(tzhn31l)]
    #[test]
    fn every_per_test_deadline_key_the_engine_reads_is_resolved_into_the_gates_context() {
        for tier in ["UNIT", "INTEGRATION"] {
            for part in ["SECS", "PERIODS"] {
                let key = format!("SPIRA_{tier}_TEST_DEADLINE_{part}");
                assert!(
                    crate::real::RETIRED_VARS.contains(&key.as_str()),
                    "{key} never reaches ctx, so every unit gate is NOVERDICT config"
                );
            }
        }
    }

    fn builds_for(repo: &'static str) -> crate::ports::BuildsFor<'static> {
        static PATH: std::sync::LazyLock<String> =
            std::sync::LazyLock::new(|| std::env::var("PATH").unwrap_or_default());
        crate::ports::BuildsFor { repo, path: &PATH }
    }

    struct Pool {
        t: testkit::TempDir,
        bases: Vec<std::path::PathBuf>,
        tree: std::path::PathBuf,
        own: std::path::PathBuf,
        tip: String,
        slot: std::path::PathBuf,
        real: super::Real,
    }

    fn pool(clean: &str) -> Pool {
        use std::process::Command;
        let t = testkit::TempDir::new("gate-builder-dir");
        let home = t.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join("target-clean.sh"), clean).unwrap();
        let tree = t.path().join("trees/.gate.r.b");
        let own = t.path().join("root/.gate.r.b/debug");
        std::fs::create_dir_all(&own).unwrap();
        std::fs::create_dir_all(tree.join("target")).unwrap();
        std::os::unix::fs::symlink(&own, tree.join("target/debug")).unwrap();
        std::fs::write(tree.join("f"), "1").unwrap();
        let git = |a: &[&str]| {
            let o = Command::new("git")
                .arg("-C")
                .arg(&tree)
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(a)
                .output()
                .unwrap();
            assert!(o.status.success(), "{a:?}");
            String::from_utf8_lossy(&o.stdout).trim().to_string()
        };
        git(&["init", "-q"]);
        git(&["add", "f"]);
        git(&["commit", "-qm", "tip"]);
        let tip = git(&["rev-parse", "HEAD"]);
        let bases = vec![t.path().join("pool")];
        let first = spira_config::build_dir::lease_for(
            &bases,
            "builder",
            "r",
            1,
            spira_config::build_dir::HolderKind::Hand,
        )
        .unwrap();
        let slot = first.dir().to_path_buf();
        first.release();
        Pool {
            real: super::Real::new(home),
            t,
            bases,
            tree,
            own,
            tip,
            slot,
        }
    }

    fn builder(p: &Pool) -> crate::ports::Builder {
        crate::ports::Builder {
            tested: false,
            bead: "sp-a".into(),
            tip: p.tip.clone(),
            dir: p.slot.clone(),
            wait: std::time::Duration::ZERO,
            path: std::env::var("PATH").unwrap_or_default(),
        }
    }

    fn lockable(p: &Pool) -> bool {
        spira_config::build_dir::lease_dir(
            &p.bases,
            &p.slot,
            "probe",
            spira_config::build_dir::HolderKind::Gate,
            "",
            std::time::Duration::ZERO,
        )
        .unwrap()
        .is_ok()
    }

    #[test_id(ttz0y7q)]
    #[test]
    fn a_failed_lease_clean_that_reports_its_step_leaves_the_gate_lease_clean_failed_and_the_builder_missed(
    ) {
        use spira_config::build_dir as bd;
        let failing = "printf '{\"at\":\"2026-01-01T00:00:00.000000000Z\",\"rc\":2,\"acts\":[],\"failed\":{\"step\":\"per-crate-clean\",\"error\":\"rm: stub\"}}' > \"$CARGO_TARGET_DIR/.target-clean-report.json\"\nexit 2\n";
        let p = pool(failing);
        let mut lease = bd::lease_dir(
            &p.bases,
            &p.slot,
            "gate sp-a",
            bd::HolderKind::Gate,
            "sp-a",
            std::time::Duration::ZERO,
        )
        .unwrap()
        .ok()
        .unwrap();
        assert!(p
            .real
            .clean_leased(&mut lease, &p.tree, &builder(&p))
            .is_err());
        assert_eq!(
            lease.report("sp-a").state,
            bd::LeaseState::CleanFailed {
                step: "per-crate-clean".into(),
                error: "rm: stub".into()
            }
        );
        drop(lease);
        let (miss, why) = p
            .real
            .build_in_bases(&p.tree, &builder(&p), &p.bases)
            .unwrap_err();
        assert_eq!(miss, BuilderMiss::Unusable, "{why}");
        assert!(lockable(&p), "the failed lease is released");
    }

    #[test_id(t1jwthh)]
    #[test]
    fn a_gate_links_debug_into_the_leased_builder_directory_and_releases_it_with_the_tree() {
        let p = pool("exit 0\n");
        let line = p
            .real
            .build_in_bases(&p.tree, &builder(&p), &p.bases)
            .unwrap();
        assert!(
            line.starts_with(&format!("{}{}", crate::warm::BUILDER_IN, p.slot.display())),
            "{line}"
        );
        assert_eq!(
            std::fs::read_link(p.tree.join("target/debug")).unwrap(),
            p.slot.join("debug")
        );
        assert!(!p.own.exists(), "the gate's own directory is dropped");
        assert_eq!(
            std::fs::read_link(p.tree.join("target/spawn-tally")).unwrap(),
            p.slot.join("spawn-tally"),
            "the builder's own spawn-tally build is the gate's"
        );
        assert!(!lockable(&p), "the lease is held for the gate");
        std::fs::write(p.slot.join("debug/built"), "x").unwrap();
        p.real.release_target(&p.tree, false, true, 1 << 10, "r");
        assert!(
            p.slot.join("debug/built").is_file(),
            "release leaves the builder's output"
        );
        assert!(std::fs::symlink_metadata(p.tree.join("target/debug")).is_err());
        assert!(lockable(&p), "the lease is released");
        let _ = &p.t;
    }

    #[test_id(tb5e9mz)]
    #[test]
    fn a_file_the_tree_changed_since_the_builders_tip_is_newer_than_every_output_in_the_leased_directory(
    ) {
        let p = pool("exit 0\n");
        std::fs::write(p.tree.join("f"), "2").unwrap();
        let git = |a: &[&str]| {
            let o = std::process::Command::new("git")
                .arg("-C")
                .arg(&p.tree)
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(a)
                .output()
                .unwrap();
            assert!(o.status.success(), "{a:?}");
        };
        git(&["commit", "-qam", "change"]);
        let out = p.slot.join("debug/deps/libx.rlib");
        std::fs::create_dir_all(out.parent().unwrap()).unwrap();
        std::fs::write(&out, "x").unwrap();
        let built = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
        std::fs::File::open(&out)
            .unwrap()
            .set_modified(built)
            .unwrap();
        std::fs::File::open(p.tree.join("f"))
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(5000))
            .unwrap();
        let line = p
            .real
            .build_in_bases(&p.tree, &builder(&p), &p.bases)
            .unwrap();
        assert!(line.contains("1 changed files made newer"), "{line}");
        let at = |f: &std::path::Path| std::fs::metadata(f).unwrap().modified().unwrap();
        assert!(at(&p.tree.join("f")) > at(&out));
    }

    // Exception to the no-binary unit rule: only a real lease from `pool()`, which runs git, can show what its report reads.
    #[test_id(tdnkade)]
    #[test]
    fn a_first_build_a_gate_notes_is_in_the_leased_folders_report_and_not_in_the_next_leases() {
        use crate::ports::World;
        let p = pool("exit 0\n");
        let debug = p.tree.join("target/debug");
        let held = |p: &Pool| {
            p.real
                .leases
                .borrow()
                .get(&p.tree)
                .map(|(l, _, _)| l.report("sp-a").first_build_secs)
        };
        p.real
            .build_in_bases(&p.tree, &builder(&p), &p.bases)
            .unwrap();
        p.real.note_first_build(&debug, 12);
        assert!(p
            .slot
            .join("debug")
            .join(spira_config::build_dir::FIRST_BUILD)
            .is_file());
        assert_eq!(held(&p), Some(Some(12)));
        p.real.release_target(&p.tree, false, false, 1 << 10, "r");
        std::fs::create_dir_all(p.tree.join("target")).unwrap();
        p.real
            .build_in_bases(&p.tree, &builder(&p), &p.bases)
            .unwrap();
        assert_eq!(held(&p), Some(None));
    }

    #[test_id(tm9nehh)]
    #[test]
    fn a_first_build_noted_without_a_lease_stays_in_the_trees_own_directory() {
        use crate::ports::World;
        let t = testkit::TempDir::new("gate-no-lease");
        let (tree, own) = (t.path().join("tree"), t.path().join("own"));
        std::fs::create_dir_all(tree.join("target")).unwrap();
        std::fs::create_dir_all(&own).unwrap();
        std::os::unix::fs::symlink(&own, tree.join("target/debug")).unwrap();
        let real = super::super::Real::new(t.path().to_path_buf());
        real.note_first_build(&tree.join("target/debug"), 12);
        assert!(own.join(spira_config::build_dir::FIRST_BUILD).is_file());
        assert!(real.leases.borrow().is_empty());
    }

    #[test_id(tplaceh)]
    #[test]
    fn a_slot_released_reserved_for_the_bead_is_leased_by_its_gate() {
        let p = pool("exit 0\n");
        spira_config::build_dir::lease_dir(
            &p.bases,
            &p.slot,
            "sp-a",
            spira_config::build_dir::HolderKind::Gate,
            "sp-a",
            std::time::Duration::ZERO,
        )
        .unwrap()
        .ok()
        .unwrap()
        .release_reserved("sp-a")
        .unwrap();
        let line = p
            .real
            .build_in_bases(&p.tree, &builder(&p), &p.bases)
            .unwrap();
        assert!(line.contains(&p.slot.display().to_string()), "{line}");
    }

    #[test_id(ty70twa)]
    #[test]
    fn a_builder_directory_another_lease_holds_is_taken_and_one_the_bead_holds_is_held() {
        let other = pool("exit 0\n");
        let _held = spira_config::build_dir::lease_dir(
            &other.bases,
            &other.slot,
            "sp-other",
            spira_config::build_dir::HolderKind::Gate,
            "",
            std::time::Duration::ZERO,
        )
        .unwrap()
        .ok()
        .unwrap();
        let (miss, why) = other
            .real
            .build_in_bases(&other.tree, &builder(&other), &other.bases)
            .unwrap_err();
        assert_eq!(miss, BuilderMiss::Taken, "{why}");

        let own = pool("exit 0\n");
        let _held = spira_config::build_dir::lease_dir(
            &own.bases,
            &own.slot,
            "sp-a",
            spira_config::build_dir::HolderKind::Gate,
            "sp-a",
            std::time::Duration::ZERO,
        )
        .unwrap()
        .ok()
        .unwrap();
        let (miss, why) = own
            .real
            .build_in_bases(&own.tree, &builder(&own), &own.bases)
            .unwrap_err();
        assert_eq!(miss, BuilderMiss::Held, "{why}");

        let gone = pool("exit 0\n");
        let b = crate::ports::Builder {
            dir: gone.t.path().join("pool/r/99"),
            ..builder(&gone)
        };
        assert_eq!(
            gone.real
                .build_in_bases(&gone.tree, &b, &gone.bases)
                .unwrap_err()
                .0,
            BuilderMiss::Gone
        );
    }

    // Exception to the no-binary unit rule: `pool()` runs git.
    #[test_id(tb7bl86)]
    #[test]
    fn a_gate_waits_for_the_beads_own_session_to_release_its_builder_directory() {
        let p = pool("exit 0\n");
        let held = std::cell::RefCell::new(Some(
            spira_config::build_dir::lease_dir(
                &p.bases,
                &p.slot,
                "sp-a",
                spira_config::build_dir::HolderKind::Gate,
                "sp-a",
                std::time::Duration::ZERO,
            )
            .unwrap()
            .ok()
            .unwrap(),
        ));
        let b = crate::ports::Builder {
            wait: std::time::Duration::from_secs(10),
            ..builder(&p)
        };
        let line = p
            .real
            .build_in_bases_noting(&p.tree, &b, &p.bases, || drop(held.borrow_mut().take()))
            .unwrap();
        assert!(line.contains(&p.slot.display().to_string()), "{line}");
        assert!(
            held.borrow().is_none(),
            "the lease was released only once the gate began to wait"
        );
    }

    #[test_id(tpf4epi)]
    #[test]
    fn a_failed_clean_or_aging_or_lease_keeps_the_gates_own_link_and_frees_the_slot() {
        let bad_clean = pool("exit 3\n");
        let (miss, e) = bad_clean
            .real
            .build_in_bases(&bad_clean.tree, &builder(&bad_clean), &bad_clean.bases)
            .unwrap_err();
        assert_eq!(miss, BuilderMiss::Unusable);
        assert!(e.contains("exited"), "{e}");
        assert_eq!(
            std::fs::read_link(bad_clean.tree.join("target/debug")).unwrap(),
            bad_clean.own
        );
        assert!(lockable(&bad_clean));

        let bad_tip = pool("exit 0\n");
        let b = crate::ports::Builder {
            tip: "0".repeat(40),
            ..builder(&bad_tip)
        };
        assert!(bad_tip
            .real
            .build_in_bases(&bad_tip.tree, &b, &bad_tip.bases)
            .is_err());
        assert_eq!(
            std::fs::read_link(bad_tip.tree.join("target/debug")).unwrap(),
            bad_tip.own
        );
        assert!(lockable(&bad_tip));

        let gone = pool("exit 0\n");
        let b = crate::ports::Builder {
            dir: gone.t.path().join("pool/r/99"),
            ..builder(&gone)
        };
        assert!(gone
            .real
            .build_in_bases(&gone.tree, &b, &gone.bases)
            .is_err());
        assert_eq!(
            std::fs::read_link(gone.tree.join("target/debug")).unwrap(),
            gone.own
        );
    }

    /// Another gate tree of `p`'s repository, at its HEAD.
    fn gate_tree(p: &Pool, name: &str) -> std::path::PathBuf {
        let tree = p.t.path().join("trees").join(name);
        git_in(
            &p.tree,
            &["worktree", "add", "-q", "--detach", tree.to_str().unwrap()],
        );
        tree
    }

    fn git_in(tree: &std::path::Path, a: &[&str]) -> String {
        let o = std::process::Command::new("git")
            .arg("-C")
            .arg(tree)
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(a)
            .output()
            .unwrap();
        assert!(o.status.success(), "{a:?}");
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    }

    /// The build-directory preparation of one gate over `tree`.
    fn prepare(p: &Pool, tree: &std::path::Path, b: Option<&crate::ports::Builder>) -> BuildDir {
        let lim = crate::target::Limits {
            cap_mib: 1 << 20,
            shed_free_mib: 0,
        };
        p.real
            .target_on_tmpfs(
                tree,
                p.t.path().join("root").to_str().unwrap(),
                p.t.path().to_str().unwrap(),
                &lim,
                b,
                builds_for("r"),
            )
            .unwrap()
            .build_dir
    }

    /// A gate that built something and finished.
    fn finished_gate(p: &Pool, name: &str) {
        let tree = gate_tree(p, name);
        prepare(p, &tree, None);
        std::fs::create_dir_all(tree.join("target/debug/deps")).unwrap();
        std::fs::write(tree.join("target/debug/deps/libx.rlib"), "x").unwrap();
        p.real.release_target(&tree, false, true, 1 << 20, "r");
    }

    /// `p` with its tree tracking a symlink, and the gate configured with `p`'s build bases.
    fn gated(link: bool) -> (Pool, crate::ports::Builder) {
        let mut p = pool("exit 0\n");
        if link {
            std::os::unix::fs::symlink("f", p.tree.join("link")).unwrap();
            git_in(&p.tree, &["add", "link"]);
            git_in(&p.tree, &["commit", "-qm", "link"]);
            p.tip = git_in(&p.tree, &["rev-parse", "HEAD"]);
        }
        p.real.bases = Some(p.bases.clone());
        let b = builder(&p);
        (p, b)
    }

    #[test_id(tuj80wa)]
    #[test]
    fn a_program_written_before_the_build_mark_is_reused_and_a_missing_one_is_unread() {
        let t = testkit::TempDir::new("gate-build-mark");
        let at = |secs| std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs);
        for (name, secs) in [("kept", 10), ("linked", 30)] {
            let f = std::fs::File::create(t.join(name)).unwrap();
            f.set_modified(at(secs)).unwrap();
        }
        let w = super::super::Real::new(t.to_path_buf());
        use crate::ports::World as _;
        assert_eq!(w.written_before(&t, &["kept", "linked"], at(20)), Some(1));
        assert_eq!(w.written_before(&t, &["kept", "gone"], at(20)), None);
    }

    // Exception to the no-binary unit rule, as for `pool()`: the preparation reads git.
    #[test_id(tvw76cb)]
    #[test]
    fn a_builder_directory_serves_a_tree_that_tracks_a_symlink() {
        let (p, b) = gated(true);
        assert_eq!(prepare(&p, &p.tree, Some(&b)), BuildDir::Builder);
    }

    #[test_id(tjhltap)]
    #[test]
    fn a_submitted_builders_directory_is_not_taken_by_the_next_session_before_its_gate() {
        use spira_config::build_dir as bd;
        let (p, b) = gated(false);
        bd::lease_for(&p.bases, "sp-a", "r", 4, bd::HolderKind::Hand)
            .unwrap()
            .release_reserved("sp-a")
            .unwrap();
        let _next = bd::lease_for(&p.bases, "sp-next", "r", 4, bd::HolderKind::Hand).unwrap();
        assert_eq!(prepare(&p, &p.tree, Some(&b)), BuildDir::Builder);
    }

    #[test_id(tug1g06)]
    #[test]
    fn a_gate_whose_beads_session_still_holds_its_directory_adopts_the_warm_one() {
        use spira_config::build_dir as bd;
        let (p, b) = gated(true);
        finished_gate(&p, ".gate.r.first");
        let _session = bd::lease_dir(
            &p.bases,
            &p.slot,
            "sp-a",
            bd::HolderKind::Gate,
            "sp-a",
            std::time::Duration::ZERO,
        )
        .unwrap()
        .ok()
        .unwrap();
        let got = prepare(&p, &p.tree, Some(&b));
        assert!(matches!(got, BuildDir::Warm { .. }), "{got:?}");
    }

    #[test_id(trp7wne)]
    #[test]
    fn a_gate_that_starts_while_another_uses_the_only_warm_directory_is_warm_too() {
        let (p, _) = gated(false);
        finished_gate(&p, ".gate.r.first");
        let running = gate_tree(&p, ".gate.r.running");
        let first = prepare(&p, &running, None);
        assert!(matches!(first, BuildDir::Warm { .. }), "{first:?}");
        let second = gate_tree(&p, ".gate.r.second");
        let got = prepare(&p, &second, None);
        assert!(matches!(got, BuildDir::Warm { .. }), "{got:?}");
    }

    #[test_id(tbibnea)]
    #[test]
    fn the_warm_directory_serves_a_tree_that_tracks_a_symlink() {
        let (p, _) = gated(true);
        finished_gate(&p, ".gate.r.first");
        let next = gate_tree(&p, ".gate.r.next");
        let got = prepare(&p, &next, None);
        assert!(matches!(got, BuildDir::Warm { .. }), "{got:?}");
    }

    #[test_id(ty37b5r)]
    #[test]
    fn a_warm_directory_whose_recorded_commit_cannot_be_read_or_resolved_is_discarded() {
        for recorded in ["", "0000000000000000000000000000000000000000"] {
            let (p, _) = gated(false);
            finished_gate(&p, ".gate.r.first");
            let repo_pool = p.t.path().join("root").join(crate::warm::POOL).join("r");
            let entry = std::fs::read_dir(&repo_pool)
                .unwrap()
                .flatten()
                .map(|e| e.path())
                .find(|e| e.is_dir())
                .unwrap();
            std::fs::write(entry.join("built-from"), recorded).unwrap();
            let next = gate_tree(&p, ".gate.r.next");
            assert_eq!(
                prepare(&p, &next, None),
                BuildDir::Cold {
                    builder: BuilderMiss::None,
                    pool: PoolMiss::Discarded
                },
                "{recorded:?}"
            );
            assert!(!entry.exists(), "the untrusted entry stays in the pool");
            assert!(!next.join("target/debug/deps").exists());
        }
    }

    #[test_id(tg8iivr)]
    #[test]
    fn a_builder_behind_the_landed_directory_is_passed_over_unless_it_tested_this_tip() {
        for (tested, want_builder) in [(false, false), (true, true)] {
            let (p, mut b) = gated(false);
            std::fs::write(p.tree.join("f"), "2").unwrap();
            git_in(&p.tree, &["commit", "-qam", "landed"]);
            let landed = p.t.path().join("root").join(crate::warm::POOL);
            let entry = landed.join("r/landed-test");
            std::fs::create_dir_all(entry.join("debug")).unwrap();
            let head = git_in(&p.tree, &["rev-parse", "HEAD"]);
            std::fs::write(entry.join("built-from"), head).unwrap();
            b.tested = tested;
            let lim = crate::target::Limits {
                cap_mib: 1 << 20,
                shed_free_mib: 0,
            };
            let out = p
                .real
                .target_on_tmpfs(
                    &p.tree,
                    p.t.path().join("root").to_str().unwrap(),
                    p.t.path().to_str().unwrap(),
                    &lim,
                    Some(&b),
                    builds_for("r"),
                )
                .unwrap();
            assert_eq!(out.build_dir == BuildDir::Builder, want_builder);
            let unused = out.builder_unused.unwrap_or_default();
            assert_eq!(unused.starts_with("built-without-"), !want_builder);
        }
    }

    #[test_id(t2sbyev)]
    #[test]
    fn a_gate_that_built_in_its_builders_directory_leaves_the_next_gate_a_warm_one() {
        let (p, b) = gated(false);
        assert_eq!(prepare(&p, &p.tree, Some(&b)), BuildDir::Builder);
        std::fs::create_dir_all(p.tree.join("target/debug/deps")).unwrap();
        std::fs::write(p.tree.join("target/debug/deps/libx.rlib"), "x").unwrap();
        p.real.note_built(&p.tree);
        p.real.release_target(&p.tree, false, true, 1 << 20, "r");
        assert!(
            p.slot.join("debug/deps/libx.rlib").is_file(),
            "the builder keeps its directory"
        );
        let next = gate_tree(&p, ".gate.r.next");
        let got = prepare(&p, &next, None);
        assert!(matches!(got, BuildDir::Warm { .. }), "{got:?}");
        assert!(next.join("target/debug/deps/libx.rlib").is_file());
    }

    #[test_id(t9h9786)]
    #[test]
    fn a_warm_directory_that_cannot_be_cloned_is_reported_failed_and_left_in_the_pool() {
        use std::os::unix::fs::PermissionsExt;
        let (p, _) = gated(false);
        finished_gate(&p, ".gate.r.first");
        let repo_pool = p.t.path().join("root").join(crate::warm::POOL).join("r");
        let entry = std::fs::read_dir(&repo_pool)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .find(|e| e.is_dir())
            .unwrap();
        let locked = entry.join("debug/deps/libx.d");
        std::fs::write(&locked, "x").unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o0)).unwrap();
        let next = gate_tree(&p, ".gate.r.next");
        assert_eq!(
            prepare(&p, &next, None),
            BuildDir::Cold {
                builder: BuilderMiss::None,
                pool: PoolMiss::Failed
            }
        );
        assert!(locked.exists());
    }

    #[test_id(ttbrvcg)]
    #[test]
    fn the_newest_build_dir_fact_names_the_tip_and_directory_of_the_last_submit() {
        let json = r#"[{"event_type":"build-dir","new_value":"aaa\tpool/dir.1"},{"event_type":"build-dir","new_value":"bbb\tpool/dir.2"}]"#;
        assert_eq!(
            super::super::newest_build_dir(json),
            Some(("bbb".into(), "pool/dir.2".into()))
        );
        assert_eq!(super::super::newest_build_dir("[]"), None);
        assert_eq!(
            super::super::newest_build_dir(r#"[{"new_value":"no-tab"}]"#),
            None
        );
    }

    #[test_id(teubo2x)]
    #[test]
    fn the_port_names_exactly_the_declared_binaries_missing_from_a_symlinked_debug_directory() {
        use crate::ports::World;
        let t = testkit::TempDir::new("gate-absent-bins");
        let tree = t.path().join("tree");
        let elsewhere = t.path().join("elsewhere");
        std::fs::create_dir_all(tree.join("target")).unwrap();
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::write(elsewhere.join("present"), "").unwrap();
        std::fs::create_dir(elsewhere.join("a-directory")).unwrap();
        std::os::unix::fs::symlink(&elsewhere, tree.join("target/debug")).unwrap();
        let r = super::super::Real::new(t.path().to_path_buf());
        let asked: Vec<String> = ["present", "gone", "a-directory"]
            .map(String::from)
            .to_vec();
        assert_eq!(r.absent_bins(&tree, &asked), ["gone", "a-directory"]);
        assert!(r.absent_bins(&tree, &[]).is_empty());
    }

    #[test_id(trf3nb0)]
    #[test]
    fn the_gate_builds_where_the_configured_target_root_says() {
        let t = testkit::TempDir::new("gate-root");
        let root = t.path().join("configured-root");
        let tree = t.path().join("trees/.gate.r.b");
        std::fs::create_dir_all(&tree).unwrap();
        let lim = crate::target::Limits {
            cap_mib: 1024,
            shed_free_mib: 0,
        };
        let line = super::super::Real::new(t.path().to_path_buf())
            .target_on_tmpfs(
                &tree,
                root.to_str().unwrap(),
                t.path().to_str().unwrap(),
                &lim,
                None,
                builds_for("r"),
            )
            .unwrap()
            .line;
        assert!(
            line.starts_with(&format!("gate: build on {}", root.display())),
            "{line}"
        );
        assert!(root.join(".gate.r.b").is_dir());
    }

    #[test_id(tp68vw5)]
    #[test]
    fn the_room_report_names_the_root_and_what_the_gates_targets_hold() {
        let t = testkit::TempDir::new("gate-room");
        let root = t.path().join("r");
        std::fs::create_dir_all(root.join(".gate.x/debug")).unwrap();
        std::fs::write(root.join(".gate.x/debug/f"), vec![1u8; 3 << 20]).unwrap();
        let line = super::super::Real::new(t.path().to_path_buf())
            .target_room(root.to_str().unwrap(), "run");
        assert!(line.contains(&root.display().to_string()), "{line}");
        assert!(line.contains("gate targets hold 3 MiB"), "{line}");
        assert!(line.contains("writable by this user"), "{line}");
    }
    #[test_id(tb3drpy)]
    #[test]
    fn a_silent_build_is_ended_as_a_stall_naming_its_last_line() {
        let (rc, out) = watched_cpu(
            3000,
            &|| Some(0),
            "echo Compiling last-crate; exec sleep 30",
        );
        assert!(crate::stall::is_stall(rc, &out), "{rc} {out}");
        assert!(
            out.contains("last compiler output: Compiling last-crate"),
            "{out}"
        );
    }

    fn watched_cpu(stall_ms: u64, cpu: &dyn Fn() -> Option<u64>, cmd: &str) -> (i32, String) {
        watched(
            Some(super::StallWatch {
                bound_ms: stall_ms,
                sample_ms: 20,
                cpu,
            }),
            cmd,
        )
    }

    fn tested_for(deadline: u64, cmd: &str) -> (i32, String) {
        clocked(30_000, deadline, cmd)
    }

    fn clocked(stall_ms: u64, deadline: u64, cmd: &str) -> (i32, String) {
        let t = testkit::TempDir::new("gate-test-deadline");
        let tmp = t.path().to_path_buf();
        super::Real::new(tmp.clone()).run_watched(
            &tmp,
            &[("PATH".into(), system_paths::SYSTEM_PATH_MIN.into())],
            "60",
            Some(super::StallWatch {
                bound_ms: stall_ms,
                sample_ms: 20,
                cpu: &|| Some(1),
            }),
            Some(deadline),
            cmd,
        )
    }

    const FINISHED_IN_2S: &str =
        "echo '   Compiling a v0.1'; echo '    Finished `test` profile [unoptimized] target(s) in 2.00s'";

    #[test_id(tqa7c02)]
    #[test]
    fn a_test_phase_is_cut_at_its_deadline_by_the_time_after_its_compile() {
        let (rc, out) = tested_for(1, &format!("{FINISHED_IN_2S}; exec sleep 30"));
        assert_eq!(rc, 124, "{out}");
        assert!(out.contains("Finished"), "{out}");
    }

    #[test_id(tqa7c03)]
    #[test]
    fn a_test_phase_whose_compile_ran_past_its_deadline_is_not_cut_for_it() {
        let (rc, out) = tested_for(1, &format!("{FINISHED_IN_2S}; sleep 2; echo tests-done"));
        assert_eq!(rc, 0, "{out}");
        assert!(out.contains("tests-done"), "{out}");
    }

    #[test_id(tqa7c04)]
    #[test]
    fn a_compile_in_progress_is_not_cut_at_the_deadline() {
        let (rc, out) = tested_for(1, "echo '   Compiling a v0.1'; sleep 2; echo built");
        assert_eq!(rc, 0, "{out}");
    }

    #[test_id(tn8k4qs)]
    #[test]
    fn a_step_that_checks_past_its_deadline_after_a_failed_compile_is_cut() {
        let (rc, out) = tested_for(
            1,
            "echo '   Compiling a v0.1'; echo 'gate-step RED rc=1 :: a'; exec sleep 30",
        );
        assert_eq!(rc, 124, "{out}");
    }

    #[test_id(tj2p9xe)]
    #[test]
    fn a_clocked_phase_says_how_long_it_compiled() {
        let (rc, out) = tested_for(5, "echo '   Checking a v0.1'; sleep 2");
        assert_eq!(rc, 0, "{out}");
        let secs = crate::parse::step_compile_secs(&out, 60);
        assert!(secs >= 2, "{out}");
    }

    #[test_id(tw5r1hd)]
    #[test]
    fn a_compile_in_a_clocked_phase_that_makes_no_progress_is_a_stall() {
        let (rc, out) = clocked(1_000, 30, "echo '   Compiling a v0.1'; exec sleep 30");
        assert!(crate::stall::is_stall(rc, &out), "{rc} {out}");
    }

    #[test_id(tmabhn0)]
    #[test]
    fn a_step_under_its_own_clock_outlasts_the_deadline_and_ends_in_its_own_status() {
        for rc in [0, 1] {
            let (got, out) = tested_for(
                1,
                &format!(
                    "echo 'gate-own-clock begin'; sleep 2; echo 'gate-own-clock end'; exit {rc}"
                ),
            );
            assert_eq!(got, rc, "{out}");
            assert!(crate::parse::step_own_secs(&out, 60) >= 2, "{out}");
        }
    }

    #[test_id(th12yo0)]
    #[test]
    fn the_deadline_runs_again_once_a_steps_own_clock_ends() {
        for end in ["gate-own-clock end", "gate-step RED rc=1 :: a"] {
            let (rc, out) = tested_for(
                1,
                &format!("echo 'gate-own-clock begin'; echo '{end}'; exec sleep 30"),
            );
            assert_eq!(rc, 124, "{end}: {out}");
        }
    }

    // The boxed check leaves a rule to the gate only if the gate's own lint step runs every rule
    // and is never told to judge from kept answers.
    #[test_id(tg5w7kn)]
    #[test]
    fn the_trees_lint_step_runs_every_rule_and_reads_sources_whatever_it_inherits() {
        let t = testkit::TempDir::new("gate-kept-answers");
        let tree = testkit::manifest_dir().join("..");
        let def = crate::def::parse(&std::fs::read_to_string(tree.join(crate::def::PATH)).unwrap())
            .unwrap();
        let step = def
            .steps
            .iter()
            .find(|s| s.contains("$SPIRA_LINT_BIN"))
            .expect("the tree's gate has a lint step");
        let name = system_paths::boxed::KEPT_ANSWERS_ENV;
        // lint-staged stages a config with `release` before it starts the linter.
        testkit::write_exe(t.join("release"), "#!/bin/sh\necho layer\n");
        testkit::write_exe(
            t.join("lint"),
            &format!("#!/bin/sh\necho \"kept=[${{{name}-unset}}] args: $*\"\n"),
        );
        let env = [
            (
                "PATH",
                format!("{}:{}", t.path().display(), system_paths::SYSTEM_PATH_MIN),
            ),
            ("SPIRA_LINT_BIN", t.join("lint").display().to_string()),
            ("SPIRA_TEST_DENY_LIST", "deny".to_string()),
            (name, "kept".to_string()),
        ]
        .map(|(k, v)| (k.to_string(), v));
        let (rc, out) = crate::real::Real::new(t.path().to_path_buf())
            .run_watched(&tree, &env, "60", None, None, step);
        assert_eq!(rc, 0, "{out}");
        assert!(out.contains("kept=[unset] args: --deny-list deny"), "{out}");
        assert!(!out.contains("--only"), "{out}");
    }

    #[test_id(t1he15f)]
    #[test]
    fn a_silent_step_under_its_own_clock_is_no_build_stall() {
        let (rc, out) = watched_cpu(
            500,
            &|| Some(0),
            "echo 'gate-own-clock begin'; sleep 2; echo 'gate-own-clock end'",
        );
        assert_eq!(rc, 0, "{out}");
    }

    fn watched(stall: Option<super::StallWatch>, cmd: &str) -> (i32, String) {
        let t = testkit::TempDir::new("gate-watch-cpu");
        let tmp = t.path().to_path_buf();
        super::Real::new(tmp.clone()).run_watched(
            &tmp,
            &[("PATH".into(), system_paths::SYSTEM_PATH_MIN.into())],
            "60",
            stall,
            None,
            cmd,
        )
    }

    fn read_calls_of<T>(f: impl FnOnce() -> T) -> (u64, T) {
        let before = runtime::ports::thread_read_calls().expect("syscr is readable");
        let out = f();
        let reads = runtime::ports::read_calls_since(before).expect("syscr is readable");
        (reads, out)
    }

    /// One read of each sampler input. Listed here rather than taken from the sampler, so that a
    /// sampler reading more than this is over the bound.
    #[cfg(target_os = "macos")]
    fn read_sampler_inputs_once() {
        use spira_provider_sdk::process::{coalition, coalition_cpu_usec};
        let _ = coalition(std::process::id()).and_then(coalition_cpu_usec);
    }

    #[cfg(not(target_os = "macos"))]
    fn read_sampler_inputs_once() {
        let own = std::path::Path::new(system_paths::PROC_SELF).join("cgroup");
        let text = std::fs::read_to_string(own).unwrap_or_default();
        let Some(path) = text.lines().find_map(|l| l.strip_prefix("0::")) else {
            return;
        };
        let dir = std::path::Path::new(system_paths::SYS_FS_CGROUP)
            .join(path.trim().trim_start_matches('/'));
        if dir.is_dir() {
            for f in ["cpu.stat", "io.stat", "pids.current", "pids.peak"] {
                let _ = std::fs::read_to_string(dir.join(f));
            }
        }
    }

    #[test_id(tijmgbt)]
    #[test]
    fn a_silent_step_is_not_ended_while_the_cgroup_cpu_grows() {
        let n = std::cell::Cell::new(0u64);
        let grow = || {
            n.set(n.get() + 1);
            Some(n.get())
        };
        let (rc, out) = watched_cpu(500, &grow, "sleep 2");
        assert_eq!(rc, 0, "{out}");
    }

    #[test_id(tjuxhvd)]
    #[test]
    fn a_silent_step_with_flat_cgroup_cpu_is_ended_naming_the_cgroup() {
        let (rc, out) = watched_cpu(500, &|| Some(7), "exec sleep 30");
        assert_eq!(rc, crate::stall::RC, "{out}");
        assert!(out.contains("no CPU time in the gate's cgroup"), "{out}");
    }

    #[test_id(tp7y5ho)]
    #[test]
    fn an_unreadable_cgroup_is_said_once_on_the_first_line_and_feeds_no_cpu() {
        let (rc, out) = watched_cpu(500, &|| None, "exec sleep 30");
        assert_eq!(rc, crate::stall::RC, "{out}");
        assert_eq!(
            out.matches("CPU progress cannot be read").count(),
            1,
            "{out}"
        );
        assert!(
            out.starts_with("gate: CPU progress cannot be read"),
            "{out}"
        );
    }

    #[test_id(t68qx1w)]
    #[test]
    fn a_watch_sample_reads_the_own_cgroup_files_and_no_process_table() {
        let samples = std::cell::Cell::new(0u64);
        let cpu = || {
            samples.set(samples.get() + 1);
            crate::real::own_cgroup_cpu_usec()
        };
        let (unsampled, (rc, out)) = read_calls_of(|| watched(None, "true"));
        assert_eq!(rc, 0, "{out}");
        let (pass_before, ()) = read_calls_of(read_sampler_inputs_once);
        let (reads, (rc, out)) = read_calls_of(|| watched_cpu(60_000, &cpu, "sleep 0.5"));
        // The counters only grow, so a pass after the run costs at least what any sample did.
        let (pass_after, ()) = read_calls_of(read_sampler_inputs_once);
        let pass = pass_before.max(pass_after);
        assert_eq!(rc, 0, "{out}");
        assert!(samples.get() >= 2, "{} samples", samples.get());
        assert!(
            reads <= unsampled + pass * samples.get(),
            "{reads} reads for {} samples at {pass} a pass and {unsampled} unsampled",
            samples.get()
        );
    }

    #[test_id(t3qwvgj)]
    #[test]
    fn a_finished_gate_hands_its_build_directory_to_the_next_through_the_world() {
        use crate::ports::World;
        use std::fs;
        use std::process::Command;
        let git = |d: &std::path::Path, a: &[&str]| {
            // Fixed dates: the two fixture repositories must hold the same commit, and a commit's
            // id includes its time.
            let o = Command::new("git")
                .arg("-C")
                .arg(d)
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(a)
                .env("GIT_AUTHOR_DATE", "2026-01-01T00:00:00Z")
                .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00Z")
                .output()
                .unwrap();
            assert!(o.status.success(), "{a:?}");
        };
        let t = testkit::TempDir::new("gate-world-warm");
        let (root, trees) = (t.path().join("root"), t.path().join("worktree"));
        let (a, b, c) = (
            trees.join(".gate.h.a"),
            trees.join(".gate.h.b"),
            trees.join(".gate.h.c"),
        );
        for tree in [&a, &b, &c] {
            fs::create_dir_all(tree).unwrap();
            git(tree, &["init", "-q"]);
            fs::write(tree.join("f"), "1").unwrap();
            git(tree, &["add", "."]);
            git(tree, &["commit", "-qm", "c"]);
        }
        let lim = crate::target::Limits {
            cap_mib: 1 << 20,
            shed_free_mib: 0,
        };
        fs::write(t.path().join("target-clean.sh"), "exit 0\n").unwrap();
        let r = super::super::Real::new(t.path().to_path_buf());
        let run = t.path().to_str().unwrap();
        r.target_on_tmpfs(&a, root.to_str().unwrap(), run, &lim, None, builds_for("r"))
            .unwrap();
        fs::create_dir_all(a.join("target/debug/deps")).unwrap();
        fs::write(a.join("target/debug/deps/libx.rlib"), "x").unwrap();
        let checked = "target/spawn-tally/debug/deps/liby.rmeta";
        fs::create_dir_all(a.join(checked).parent().unwrap()).unwrap();
        fs::write(a.join(checked), "y").unwrap();
        // What the selective clean leaves: the record the nested units are judged by.
        let beside = fs::read_link(a.join("target/debug")).unwrap();
        let record = beside.parent().unwrap().join(crate::warm::RECORD[0]);
        fs::write(record, "").unwrap();
        r.release_target(&a, false, true, 1 << 20, "r");
        let other = r
            .target_on_tmpfs(
                &c,
                root.to_str().unwrap(),
                run,
                &lim,
                None,
                builds_for("other"),
            )
            .unwrap();
        assert!(!other.line.contains("warm from"), "{}", other.line);
        assert_eq!(
            other.build_dir,
            BuildDir::Cold {
                builder: BuilderMiss::None,
                pool: PoolMiss::Empty
            }
        );
        let out = r
            .target_on_tmpfs(&b, root.to_str().unwrap(), run, &lim, None, builds_for("r"))
            .unwrap();
        assert!(out.line.contains("warm from"), "{}", out.line);
        assert!(
            matches!(out.build_dir, BuildDir::Warm { .. }),
            "{:?}",
            out.build_dir
        );
        assert!(b.join("target/debug/deps/libx.rlib").is_file());
        assert!(
            b.join(checked).is_file(),
            "the spawn-tally build is handed on with it"
        );
    }

    #[test_id(toit7cm)]
    #[test]
    fn a_gate_whose_prepare_shed_the_pool_builds_cold_with_the_pool_shed() {
        use crate::ports::World;
        let t = testkit::TempDir::new("gate-world-shed");
        let (root, trees) = (t.path().join("root"), t.path().join("worktree"));
        let tree = trees.join(".gate.h.a");
        std::fs::create_dir_all(&tree).unwrap();
        let stale = root.join(crate::warm::POOL).join("e1/debug/deps");
        std::fs::create_dir_all(&stale).unwrap();
        std::fs::write(stale.join("libz.rlib"), vec![1u8; 1 << 20]).unwrap();
        let lim = crate::target::Limits {
            cap_mib: 0,
            shed_free_mib: 0,
        };
        let out = super::super::Real::new(t.path().to_path_buf())
            .target_on_tmpfs(
                &tree,
                root.to_str().unwrap(),
                t.path().to_str().unwrap(),
                &lim,
                None,
                builds_for("r"),
            )
            .unwrap();
        assert_eq!(
            out.build_dir,
            BuildDir::Cold {
                builder: BuilderMiss::None,
                pool: PoolMiss::Shed
            }
        );
    }

    #[test_id(t9zif9w)]
    #[test]
    fn a_finished_gate_leaves_the_warm_directory_under_the_cap() {
        use crate::ports::World;
        use std::fs;
        let t = testkit::TempDir::new("gate-world-warm-cap");
        let (root, trees) = (t.path().join("root"), t.path().join("worktree"));
        let a = trees.join(".gate.h.a");
        fs::create_dir_all(&a).unwrap();
        for args in [
            &["init", "-q"][..],
            &["add", "."],
            &["commit", "-qm", "c", "--allow-empty"],
        ] {
            let o = std::process::Command::new("git")
                .arg("-C")
                .arg(&a)
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(args)
                .output()
                .unwrap();
            assert!(o.status.success());
        }
        let lim = crate::target::Limits {
            cap_mib: 3,
            shed_free_mib: 0,
        };
        fs::write(t.path().join("target-clean.sh"), "exit 0\n").unwrap();
        let r = super::super::Real::new(t.path().to_path_buf());
        r.target_on_tmpfs(
            &a,
            root.to_str().unwrap(),
            t.path().to_str().unwrap(),
            &lim,
            None,
            builds_for("r"),
        )
        .unwrap();
        fs::create_dir_all(a.join("target/debug/deps")).unwrap();
        fs::write(a.join("target/debug/deps/libbig.rlib"), vec![7u8; 5 << 20]).unwrap();
        r.release_target(&a, false, true, lim.cap_mib, "r");
        let held = crate::warm::size(&root);
        assert!(
            held <= lim.cap_mib << 20,
            "the warm directory holds {held} bytes over a {} MiB cap",
            lim.cap_mib
        );
    }

    #[test_id(t76jkc0)]
    #[test]
    fn a_recorded_stamp_is_on_the_virtual_clock_and_a_wait_is_not() {
        use crate::ports::World;
        let r =
            super::super::Real::new(testkit::TempDir::new("gate-real-stamp").join("nonexistent"));
        let (stamp, now) =
            spira_config::vtime::with_now_for_test(1_900_000_000, || (r.stamp(), r.now()));
        assert_eq!(stamp, 1_900_000_000);
        assert_ne!(
            now, 1_900_000_000,
            "now times waits and deadlines; a frozen virtual clock would hang them"
        );
    }
    #[test_id(t7ce5ql)]
    #[test]
    fn install_tools_copies_stamps_and_clears_every_other_tree() {
        use std::fs;
        let t = testkit::TempDir::new("tree-tools");
        let tree = t.path();
        fs::create_dir_all(tree.join("target/debug")).unwrap();
        fs::write(tree.join("target/debug/spira-lint"), "built-from-A").unwrap();
        let root = tree.join(crate::def::TOOLS_DIR);
        fs::create_dir_all(root.join("B")).unwrap();
        fs::write(root.join("B/spira-lint"), "built-from-B").unwrap();
        let dir = root.join("A");
        super::super::install_tools_at(tree, &["spira-lint".into()], &dir, "A").unwrap();
        assert_eq!(
            fs::read_to_string(dir.join("spira-lint")).unwrap(),
            "built-from-A"
        );
        assert_eq!(fs::read_to_string(dir.join("TREE")).unwrap(), "A\n");
        assert!(!root.join("B").exists(), "another tree's tools survived");
        // A later build of the tree does not reach into the installed copy.
        fs::write(tree.join("target/debug/spira-lint"), "built-from-C").unwrap();
        assert_eq!(
            fs::read_to_string(dir.join("spira-lint")).unwrap(),
            "built-from-A"
        );
        // A package the build did not produce: Err, and nothing left at the keyed path.
        let e = super::super::install_tools_at(tree, &["nope".into()], &root.join("D"), "D")
            .unwrap_err();
        assert!(e.contains("cannot install"), "{e}");
        assert!(!root.join("D").exists() && !root.join("D.tmp").exists());
    }

    #[test_id(tpbxbz1)]
    #[test]
    fn utc_of_formats_like_date() {
        assert_eq!(super::super::utc_of(0), "1970-01-01T00:00:00Z");
        assert_eq!(super::super::utc_of(1790700000), "2026-09-29T16:40:00Z");
        assert_eq!(super::super::utc_of(951782400), "2000-02-29T00:00:00Z");
    }
}
