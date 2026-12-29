//! The model session and what watches it: the launch (its own process group, stdin from the
//! task file, stdout+stderr appended to the trace), the liveness lease / thrash heartbeat,
//! and the dwarf's own TERM/INT.
//!
//! PROCESS MODEL (DESIGN.md §8.3). dwarf.sh's heartbeat killed its own process group
//! (`kill -TERM -$$`), which also delivered TERM to dwarf.sh and ran its EXIT trap. Here the
//! session runs in a group of its own; a trip signals THAT group and records the signal on
//! `Stop`, and the main thread goes straight to teardown with rc 143 — the same outcome.

use spira_config::bounded::Counted as _;
use spira_config::compile_clock;
use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use spira_config::admission::{Procs, RealProcs};

use crate::decide::{hb_tick, HbTick};
use crate::session_feed::{Renewal, SessionFeed};
use crate::util;

/// Shared between the main thread, the heartbeat and the signal watcher.
#[derive(Default)]
pub struct Stop {
    /// The signal that ended this dwarf (0: none). 15 for a heartbeat trip.
    pub sig: AtomicI32,
    /// The running session's process group (0: none running).
    pub pgid: AtomicI32,
    /// Epoch at which a wait on a harness-owned slot began (0: not waiting).
    pub harness_wait: AtomicI64,
    sent_back: std::sync::Mutex<Option<String>>,
    executor_failure: std::sync::Mutex<Option<String>>,
    usage_refusal: std::sync::Mutex<Option<spira_config::tool_usage::Gate>>,
    result_pending: std::sync::Mutex<Option<String>>,
    result_synced: AtomicBool,
    signaller: Signaller,
    first_line: std::sync::Mutex<Option<FirstLine>>,
    silent: std::sync::Mutex<Option<Silent>>,
}

/// How long a launched agent has to write its first line. A healthy one takes under a second.
pub const FIRST_LINE_SECS: u64 = 60;

/// How long a silent process has to end on TERM before it is killed.
const SILENT_KILL_AFTER: Duration = Duration::from_secs(10);

/// Where the launch about to run shows its first line.
#[derive(Debug, Clone)]
pub struct FirstLine {
    pub path: PathBuf,
    /// The file's length before the launch; what stood there already is no sign of this one.
    pub from: u64,
    pub within: Duration,
}

impl FirstLine {
    pub fn of(path: PathBuf) -> Self {
        let from = std::fs::metadata(&path).map_or(0, |m| m.len());
        FirstLine {
            path,
            from,
            within: Duration::from_secs(FIRST_LINE_SECS),
        }
    }

    /// Whether the agent has written one: its lines are JSON objects, and its stderr is not.
    pub fn spoken(&self) -> bool {
        self.written()
            .split(|&b| b == b'\n')
            .any(|l| l.first() == Some(&b'{'))
    }

    /// What the file gained since the launch.
    pub fn written(&self) -> Vec<u8> {
        use std::io::{Read, Seek, SeekFrom};
        let mut out = Vec::new();
        if let Ok(mut f) = std::fs::File::open(&self.path) {
            if f.seek(SeekFrom::Start(self.from)).is_ok() {
                let _ = f.take(1 << 20).read_to_end(&mut out);
            }
        }
        out
    }
}

/// A launch that was ended for never writing its first line, as it stood when it was ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Silent {
    pub waited_s: u64,
    /// The processes of the launch still alive: how far its start had got.
    pub procs: Vec<String>,
}

struct Signaller(fn(libc::pid_t, libc::c_int) -> libc::c_int);

impl Default for Signaller {
    fn default() -> Self {
        Signaller(real_kill)
    }
}

fn real_kill(pid: libc::pid_t, sig: libc::c_int) -> libc::c_int {
    // SAFETY: kill takes two integers and touches no memory of ours.
    unsafe { libc::kill(pid, sig) }
}

impl Stop {
    #[cfg(test)]
    fn with_signaller(f: fn(libc::pid_t, libc::c_int) -> libc::c_int) -> Self {
        Stop {
            signaller: Signaller(f),
            ..Default::default()
        }
    }

    /// Marks a harness wait until the guard drops, on every return path.
    pub fn harness_waiting(&self, since: i64) -> HarnessWait<'_> {
        self.harness_wait.store(since.max(1), Ordering::SeqCst);
        HarnessWait(self)
    }
    pub fn mark_sent_back(&self, why: &str) {
        *self.sent_back.lock().unwrap_or_else(|e| e.into_inner()) = Some(why.to_string());
    }
    /// The state and reason the heartbeat saw when it stopped the session.
    pub fn sent_back_why(&self) -> Option<String> {
        self.sent_back
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
    /// The executor could not place the session, or lost it: its own message, first one kept.
    pub fn fail_executor(&self, why: &str) {
        self.executor_failure
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert_with(|| why.to_string());
    }
    /// The box ended before its tool started: the sign-in's usage is used up or unreadable.
    pub fn refuse_usage(&self, why: spira_config::tool_usage::Gate) {
        *self.usage_refusal.lock().unwrap_or_else(|e| e.into_inner()) = Some(why);
    }
    pub fn usage_refusal(&self) -> Option<spira_config::tool_usage::Gate> {
        self.usage_refusal
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
    /// The session's completed result could not be synced to Home: the attempt waits as pending.
    pub fn hold_result_pending(&self, why: &str) {
        self.result_pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert_with(|| why.to_string());
    }
    /// The session's result reached Home and its submit is not yet applied: the attempt waits as
    /// pending with the ask still unapplied.
    pub fn hold_submit_pending(&self, why: &str) {
        self.result_synced.store(true, Ordering::SeqCst);
        self.hold_result_pending(why);
    }
    /// Whether the result pending is one that reached Home, only its submit unapplied.
    pub fn result_synced(&self) -> bool {
        self.result_synced.load(Ordering::SeqCst)
    }
    pub fn result_pending(&self) -> Option<String> {
        self.result_pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
    pub fn executor_failure(&self) -> Option<String> {
        self.executor_failure
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
    pub fn trip(&self, sig: i32) {
        let _ = self
            .sig
            .compare_exchange(0, sig, Ordering::SeqCst, Ordering::SeqCst);
        self.kill_session();
    }
    /// Arms the first-line bound for the next launch.
    pub fn expect_first_line(&self, watch: FirstLine) {
        *self.first_line.lock().unwrap_or_else(|e| e.into_inner()) = Some(watch);
        *self.silent.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
    pub fn first_line(&self) -> Option<FirstLine> {
        self.first_line
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
    /// The launch was ended for its silence.
    pub fn silent(&self) -> Option<Silent> {
        self.silent
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
    pub(crate) fn mark_silent(&self, s: Silent) {
        *self.silent.lock().unwrap_or_else(|e| e.into_inner()) = Some(s);
    }
    fn kill_session_hard(&self) {
        let g = self.pgid.load(Ordering::SeqCst);
        if g > 1 {
            (self.signaller.0)(-g, libc::SIGKILL);
        }
    }
    /// Records the signal without touching the session: the launcher decides when it dies.
    pub fn record(&self, sig: i32) {
        let _ = self
            .sig
            .compare_exchange(0, sig, Ordering::SeqCst, Ordering::SeqCst);
    }
    pub fn kill_session(&self) {
        let g = self.pgid.load(Ordering::SeqCst);
        if g > 1 {
            // Only above 1: `kill(-1, ..)` signals every process we may signal, and -0 our own group.
            (self.signaller.0)(-g, libc::SIGTERM);
        } else if g != 0 {
            eprintln!("dwarf: refused to signal process group {g}");
        }
    }
    pub fn signalled(&self) -> Option<i32> {
        match self.sig.load(Ordering::SeqCst) {
            0 => None,
            s => Some(s),
        }
    }
}

pub struct HarnessWait<'a>(&'a Stop);

impl Drop for HarnessWait<'_> {
    fn drop(&mut self) {
        self.0.harness_wait.store(0, Ordering::SeqCst);
    }
}

/// Everything one session launch needs.
#[derive(Debug, Clone)]
pub struct SessionSpec {
    pub prog: String,
    pub args: Vec<String>,
    pub stdin_file: PathBuf,
    pub log: PathBuf,
    pub cwd: PathBuf,
    pub env: BTreeMap<String, String>,
    /// RUNE_TIMEOUT_SECONDS: killed after this much time not spent compiling, rc 124
    /// (`timeout`'s code).
    pub timeout: Option<u64>,
    /// The world-halted stamp: while it exists, a signal waits for a turn boundary first.
    pub halted: Option<PathBuf>,
    /// The box the session runs in; `None` runs it on the host.
    pub boxed: Option<crate::boxed::BoxSpec>,
}

pub trait Launcher: Send + Sync {
    /// Runs the session to its end; its exit code (124 on timeout, 128+sig when signalled).
    fn run(&self, spec: &SessionSpec, stop: &Stop) -> i32;
}

/// One line of the launcher's own in the session's log.
pub(crate) fn note(log: &Path, line: &str) {
    use std::io::Write;
    if let Ok(mut f) = OpenOptions::new().append(true).open(log) {
        let _ = writeln!(f, "dwarf: {line}");
    }
}

/// The time a session's cap is measured against, and whether a compile is running now.
pub trait SessionClock {
    fn now(&self) -> Duration;
    fn compiling(&self, marks: &Path) -> bool;
    fn pause(&self, d: Duration);
}

pub struct WallClock(Instant);

impl Default for WallClock {
    fn default() -> Self {
        WallClock(Instant::now())
    }
}

impl SessionClock for WallClock {
    fn now(&self) -> Duration {
        self.0.elapsed()
    }
    fn compiling(&self, marks: &Path) -> bool {
        compile_clock::any_running(marks, &|pid| RealProcs.running_start_of(pid))
    }
    fn pause(&self, d: Duration) {
        std::thread::sleep(d);
    }
}

pub struct RealLauncher;

impl Launcher for RealLauncher {
    fn run(&self, spec: &SessionSpec, stop: &Stop) -> i32 {
        self.run_on(spec, stop, &WallClock::default())
    }
}

impl RealLauncher {
    pub fn run_on(&self, spec: &SessionSpec, stop: &Stop, clock: &dyn SessionClock) -> i32 {
        use std::os::unix::process::CommandExt;
        if let Some(bx) = &spec.boxed {
            return crate::boxed::run(spec, bx, stop, clock);
        }
        let Ok(stdin) = std::fs::File::open(&spec.stdin_file) else {
            return 1;
        };
        let Ok(out) = OpenOptions::new().create(true).append(true).open(&spec.log) else {
            return 1;
        };
        let Ok(err) = out.try_clone() else { return 1 };
        let mut cmd = std::process::Command::new(&spec.prog);
        cmd.args(&spec.args)
            .env_clear()
            .envs(spec.env.iter())
            .current_dir(&spec.cwd)
            .stdin(stdin)
            .stdout(out)
            .stderr(err)
            .process_group(0);
        let marks = spec.timeout.map(|_| spec.log.with_extension("compiling"));
        cmd.env_remove(compile_clock::DIR_ENV);
        if let Some(marks) = &marks {
            match std::fs::create_dir_all(marks) {
                Ok(()) => {
                    cmd.env(compile_clock::DIR_ENV, marks);
                }
                Err(e) => note(
                    &spec.log,
                    &format!("compile time will count against the session cap: {e}"),
                ),
            }
        }
        supervise(spec, stop, clock, cmd, marks)
    }
}

/// Runs `cmd` as the session in a group of its own until it ends, counting the cap against the
/// time `clock` says is not spent compiling; its exit code (124 at the cap).
pub fn supervise(
    spec: &SessionSpec,
    stop: &Stop,
    clock: &dyn SessionClock,
    mut cmd: std::process::Command,
    marks: Option<PathBuf>,
) -> i32 {
    let mut child = match cmd.counted().spawn() {
        Ok(c) => c,
        Err(e) => {
            note(&spec.log, &format!("cannot start {}: {e}", spec.prog));
            return 127;
        }
    };
    stop.pgid.store(child.id() as i32, Ordering::SeqCst);
    if stop.signalled().is_some() {
        stop.kill_session();
    }
    let start = clock.now();
    let mut last = start;
    let mut compiled = Duration::ZERO;
    let mut timed_out = false;
    let mut forwarded = false;
    let mut signalled_at: Option<Instant> = None;
    let mut awaited = stop.first_line();
    let mut silenced: Option<Duration> = None;
    let code = loop {
        match child.try_wait() {
            Ok(Some(s)) => break util::exit_code(s),
            Ok(None) => {}
            Err(_) => break 1,
        }
        let now = clock.now();
        if let Some(m) = marks.as_deref().filter(|m| clock.compiling(m)) {
            let before = compiled.as_secs();
            compiled += now - last;
            if compiled.as_secs() != before {
                let _ = util::write_atomic(
                    &m.join(compile_clock::COMPILED_SECS_FILE),
                    compiled.as_secs().to_string().as_bytes(),
                );
            }
        }
        last = now;
        let elapsed = now - start;
        if let Some(w) = &awaited {
            if w.spoken() {
                awaited = None;
            } else if elapsed >= w.within {
                let pid = child.id();
                let procs = read_proc(pid)
                    .into_iter()
                    .chain(descendants(pid as i32))
                    .map(|p| format!("pid {} wrote {:?} bytes: {}", p.pid, p.wchar, p.argv))
                    .collect();
                stop.mark_silent(Silent {
                    waited_s: elapsed.as_secs(),
                    procs,
                });
                note(
                    &spec.log,
                    &format!("no first line in {}s — ending it", elapsed.as_secs()),
                );
                stop.kill_session();
                silenced = Some(now);
                awaited = None;
            }
        }
        if silenced.is_some_and(|at| now - at >= SILENT_KILL_AFTER) {
            stop.kill_session_hard();
        }
        if let Some(cap) = spec.timeout.filter(|_| !timed_out) {
            if elapsed - compiled >= Duration::from_secs(cap) {
                timed_out = true;
                note(
                    &spec.log,
                    &format!(
                        "session cap of {cap}s reached: {}s elapsed, {}s of them compiling",
                        elapsed.as_secs(),
                        compiled.as_secs()
                    ),
                );
                stop.kill_session();
            }
        }
        if !forwarded && stop.signalled().is_some() {
            let at = *signalled_at.get_or_insert_with(Instant::now);
            let halted = spec.halted.as_ref().is_some_and(|h| h.exists());
            let waiting = halted
                && at.elapsed() < Duration::from_secs(crate::checkpoint::BOUNDARY_WAIT_SECS)
                && !at_boundary(&spec.log);
            if !waiting {
                forwarded = true;
                stop.kill_session();
            }
        }
        clock.pause(Duration::from_millis(100));
    };
    stop.pgid.store(0, Ordering::SeqCst);
    if let Some(marks) = &marks {
        let _ = std::fs::remove_dir_all(marks);
    }
    if timed_out {
        124
    } else {
        code
    }
}

/// [`crate::checkpoint::at_boundary`] of the saga beside `log`; a refused saga has no boundary to
/// wait for, and says so in the log.
fn at_boundary(log: &Path) -> bool {
    crate::checkpoint::at_boundary(&saga::saga_path(log)).unwrap_or_else(|refusal| {
        note(log, &refusal.to_string());
        true
    })
}

/// Watch TERM and INT on the dwarf itself: record the signal and pass TERM to the session.
pub fn watch_signals(stop: Arc<Stop>) {
    let term = Arc::new(AtomicBool::new(false));
    let int = Arc::new(AtomicBool::new(false));
    let _ = signal_hook::flag::register(signal_hook::consts::SIGTERM, Arc::clone(&term));
    let _ = signal_hook::flag::register(signal_hook::consts::SIGINT, Arc::clone(&int));
    std::thread::spawn(move || loop {
        if term.swap(false, Ordering::SeqCst) {
            stop.record(libc::SIGTERM);
        }
        if int.swap(false, Ordering::SeqCst) {
            stop.record(libc::SIGINT);
        }
        std::thread::sleep(Duration::from_millis(50));
    });
}

// ---- the heartbeat -------------------------------------------------------------------

/// What one beat needs from outside (so a test can drive it).
pub trait Beat: Send + Sync {
    fn now(&self) -> i64;
    fn trace_mtime(&self) -> i64;
    /// Takes in what the trace gained since the last call as the account's usage reading.
    fn usage(&self, _now: i64, _last: bool) {}
    /// The byte offset where the trace's last line that is not a client heartbeat ends.
    fn trace_progress(&self) -> u64;
    /// `dwarf_fuse_minutes` (an integer, or `?`).
    fn fuse(&self) -> String;
    /// `trace_last`, first `n` bytes.
    fn trace_last(&self, n: usize) -> String;
    /// The session's agent process, whose descendants are its commands; 0: none running.
    fn agent(&self, stop: &Stop) -> i32 {
        stop.pgid.load(Ordering::SeqCst)
    }
    /// The descendants of `agent` (not `agent` itself).
    fn descendants(&self, agent: i32) -> Vec<Proc> {
        descendants(agent)
    }
    /// How long `p` has been running at beat `now`, in seconds; `None` when unreadable.
    fn age_secs(&self, p: &Proc, _now: i64) -> Option<i64> {
        local_age_secs(p)
    }
    /// Renew the claim's lease to `lease_until` (epoch seconds), once per beat while the
    /// session runs: the lifecycle row's `spira-lc renew` (sp-2jf0a). False ends the
    /// heartbeat.
    fn renew(&self, lease_until: i64) -> bool;
    /// The row's state and reason when the bead is claimable again (READY or REWORK) after
    /// the last renewal; `None` while this session still holds it or the row cannot be read.
    fn sent_back(&self) -> Option<String>;
    /// What the last renewal said about the row.
    fn renewal_outcome(&self) -> Renewal {
        Renewal::Unjudged
    }
    /// Tells the session what changed among the unlanded items overlapping its branch; a
    /// session that writes no branch code does nothing.
    fn overlaps(&self) {}
    /// The session's published facts, evaluated on each beat.
    fn feed(&self) -> Option<&SessionFeed> {
        None
    }
    /// Record how this session was cut short on the bead's lifecycle row (`spira-lc
    /// disposition`); the teardown reads it from there.
    fn disposition(&self, status: &str, note: &str);
    fn log(&self, msg: &str);
}

/// An identity lease outlives a missed beat or two, and no more: a dead dwarf's name and
/// capacity slot free within this window.
const IDENTITY_TTL_FLOOR: i64 = 90;

/// One process under the agent, as the kernel tells it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proc {
    pub pid: u32,
    /// [`spira_config::proc_table::Info::start`]. With `pid`, names the process across reuse.
    pub start: u64,
    /// [`spira_config::proc_table::written`]; `None` when unreadable.
    pub wchar: Option<u64>,
    pub argv: String,
}

const ARGV_MAX: usize = 200;

/// `None` when the process is gone.
pub(crate) fn read_proc(pid: u32) -> Option<Proc> {
    let start = RealProcs.start_of(pid)?;
    let wchar = spira_config::proc_table::written(pid);
    let cmdline = spira_config::proc_table::cmdline(pid).unwrap_or_default();
    let mut argv: String = String::from_utf8_lossy(&cmdline)
        .trim_end_matches('\0')
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let mut cut = ARGV_MAX.min(argv.len());
    while !argv.is_char_boundary(cut) {
        cut -= 1;
    }
    argv.truncate(cut);
    Some(Proc {
        pid,
        start,
        wchar,
        argv,
    })
}

pub fn descendants(agent: i32) -> Vec<Proc> {
    fn walk(pid: u32, out: &mut Vec<Proc>) {
        for c in spira_config::bounded::children(pid) {
            out.extend(read_proc(c));
            walk(c, out);
        }
    }
    let mut out = Vec::new();
    if let Ok(pid) = u32::try_from(agent) {
        walk(pid, &mut out);
    }
    out
}

/// How long a process of this host has been running, in seconds.
pub fn local_age_secs(p: &Proc) -> Option<i64> {
    spira_config::proc_table::age_secs(p.start)
}

/// Whether the reading shows a new process, or output from one that was there before.
pub(crate) fn tree_moved(before: &[Proc], now: &[Proc]) -> bool {
    let (mut was, mut is) = (0u64, 0u64);
    for p in now {
        let Some(old) = before.iter().find(|o| (o.pid, o.start) == (p.pid, p.start)) else {
            return true;
        };
        if let (Some(a), Some(b)) = (old.wchar, p.wchar) {
            was = was.saturating_add(a);
            is = is.saturating_add(b);
        }
    }
    is > was
}

/// `sleep <N>`, whole seconds.
fn declared_sleep(argv: &str) -> Option<i64> {
    let (prog, secs) = argv.split_once(' ')?;
    (Path::new(prog).file_name()? == "sleep").then(|| secs.parse().ok())?
}

/// Whether a `sleep <N>` among `procs` is still within its seconds, its age read `slack` high.
pub(crate) fn sleeping(procs: &[Proc], age: &dyn Fn(&Proc) -> Option<i64>, slack: i64) -> bool {
    procs
        .iter()
        .any(|p| declared_sleep(&p.argv).is_some_and(|n| age(p).is_some_and(|a| a < n + slack)))
}

/// What the previous beat saw, to tell a still session from a quiet one.
struct Seen {
    procs: Vec<Proc>,
    progress: u64,
    since: Option<i64>,
}

/// Removes the still file on every way out of the heartbeat.
struct StillFile(PathBuf);

impl Drop for StillFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// A watch under way: what the next beat is judged against.
pub struct Watch {
    prev: i64,
    session_start: i64,
    deadline: i64,
    seen: Seen,
    _still: StillFile,
}

pub struct Heartbeat {
    pub bead: String,
    pub rune: String,
    pub run: PathBuf,
    pub lease_s: i64,
    pub every: Duration,
    pub wall_min: i64,
}

impl Heartbeat {
    fn lease_file(&self) -> PathBuf {
        self.run.join("dwarf").join(format!("{}.lease", self.bead))
    }

    fn still_file(&self) -> PathBuf {
        self.run.join("dwarf").join(format!("{}.still", self.bead))
    }

    /// The session is still when its descendants exist and, since the last beat, none is new,
    /// none has written, the transcript has gained only client heartbeats, none is inside a
    /// declared sleep and it is not in a harness wait. CPU is not an input: a hung test can spin
    /// and a healthy wait can idle. Not the mtime: the client's heartbeats move it while a
    /// command hangs.
    fn watch_still(&self, b: &dyn Beat, stop: &Stop, now: i64, seen: &mut Seen) {
        let progress = b.trace_progress();
        let agent = b.agent(stop);
        let procs = if agent > 0 {
            b.descendants(agent)
        } else {
            Vec::new()
        };
        let moved = progress != seen.progress || tree_moved(&seen.procs, &procs);
        let sleeping = sleeping(&procs, &|p| b.age_secs(p, now), 0);
        // The newest process is the one the command is waiting on: the test binary, not its shell.
        let newest = procs
            .iter()
            .max_by_key(|p| (!p.argv.is_empty(), p.start, p.pid));
        let still =
            newest.filter(|_| !moved && !sleeping && stop.harness_wait.load(Ordering::SeqCst) == 0);
        let since = still.map(|_| seen.since.unwrap_or(now));
        let file = self.still_file();
        match (still, since) {
            (Some(p), Some(since)) => {
                let doc = serde_json::json!({ "since": since, "at": now, "command": p.argv, "command_secs": b.age_secs(p, now) });
                if let Some(dir) = file.parent() {
                    let _ = std::fs::create_dir_all(dir);
                }
                let _ = util::write_atomic(&file, doc.to_string().as_bytes());
            }
            _ => {
                let _ = std::fs::remove_file(&file);
            }
        }
        *seen = Seen {
            procs,
            progress,
            since,
        };
    }

    fn identity_pidfile(&self) -> PathBuf {
        self.run
            .join(format!("dwarf-{}-{}.pid", self.rune, self.bead))
    }

    fn is_another_session(&self, owner: Option<&str>) -> bool {
        let mine = std::fs::read_to_string(self.identity_pidfile()).unwrap_or_default();
        matches!(owner, Some(o) if !mine.trim().is_empty() && o != mine.trim())
    }

    fn renew_identity(&self, now: i64) {
        if self.identity_pidfile().is_file() {
            strand::probe::write_lease(
                &self.identity_pidfile(),
                now + IDENTITY_TTL_FLOOR.max(3 * self.every.as_secs() as i64),
            );
        }
    }

    fn write_lease(&self, deadline: i64) {
        let f = self.lease_file();
        if let Some(p) = f.parent() {
            let _ = std::fs::create_dir_all(p);
        }
        let _ = util::write_atomic(&f, deadline.to_string().as_bytes());
    }

    /// Opens the watch on a session that starts now.
    pub fn watch(&self, b: &dyn Beat) -> Watch {
        let prev = b.trace_mtime();
        let session_start = b.now();
        let deadline = session_start + self.lease_s;
        self.write_lease(deadline);
        self.renew_identity(session_start);
        Watch {
            prev,
            session_start,
            deadline,
            seen: Seen {
                procs: Vec::new(),
                progress: b.trace_progress(),
                since: None,
            },
            _still: StillFile(self.still_file()),
        }
    }

    /// The loop. Returns when told to shut down, when a renewal ends it, or after a trip.
    pub fn run(&self, b: &dyn Beat, stop: &Stop, shutdown: &AtomicBool) -> Option<HbTick> {
        let mut watch = self.watch(b);
        loop {
            let t = Instant::now();
            while t.elapsed() < self.every {
                if shutdown.load(Ordering::SeqCst) {
                    b.usage(b.now(), true);
                    return None;
                }
                std::thread::sleep(Duration::from_millis(20).min(self.every));
            }
            if shutdown.load(Ordering::SeqCst) {
                b.usage(b.now(), true);
                return None;
            }
            if let ControlFlow::Break(ended) = self.beat(b, stop, &mut watch) {
                return ended;
            }
        }
    }

    /// One beat, at the time and on the activity `b` answers with. `Break` ends the watch, with
    /// the trip that ended it if one did.
    pub fn beat(&self, b: &dyn Beat, stop: &Stop, w: &mut Watch) -> ControlFlow<Option<HbTick>> {
        let cur = b.trace_mtime();
        let now = b.now();
        b.usage(now, false);
        let fuse = b.fuse();
        self.renew_identity(now);
        if let Some(feed) = b.feed() {
            feed.beat(now);
        }
        if crate::stop::requested(&self.run, &self.bead) {
            let (owner, why) = crate::stop::parsed(&self.run, &self.bead);
            crate::stop::clear(&self.run, &self.bead);
            if self.is_another_session(owner.as_deref()) {
                b.log(&format!(
                    "{}: {} dropped a stop request made for an earlier session",
                    self.rune, self.bead
                ));
            } else {
                b.disposition("slain", &why);
                b.log(&format!(
                    "{}: {} stop requested — stopping the session",
                    self.rune, self.bead
                ));
                stop.trip(libc::SIGTERM);
                return ControlFlow::Break(None);
            }
        }
        match hb_tick(
            w.prev,
            cur,
            now,
            w.deadline,
            stop.harness_wait.load(Ordering::SeqCst) != 0,
            if fuse.is_empty() { "?" } else { &fuse },
            self.wall_min,
            w.session_start,
        ) {
            HbTick::Renew => {
                w.prev = cur;
                w.deadline = now + self.lease_s;
                self.write_lease(w.deadline);
            }
            HbTick::Lapse => {
                let last = b.trace_last(200);
                let quiet = now - cur;
                let last = if last.is_empty() {
                    "?".to_string()
                } else {
                    last
                };
                b.disposition("lapsed", &format!("{quiet}\t{last}"));
                b.log(&format!(
                    "{}: {} lease lapsed (trace quiet {quiet}s, last: {last}) — killing",
                    self.rune, self.bead
                ));
                stop.trip(libc::SIGTERM);
                return ControlFlow::Break(Some(HbTick::Lapse));
            }
            HbTick::Thrash => {
                let dsess = (now - w.session_start) / 60;
                let last = b.trace_last(300);
                let last = if last.is_empty() {
                    "no last action".to_string()
                } else {
                    last
                };
                b.disposition("thrash", &last);
                b.log(&format!(
                        "{}: {} deliverable stalled {fuse}m session {dsess}m (wall {}m) — requeueing for thrash",
                        self.rune, self.bead, self.wall_min
                    ));
                stop.trip(libc::SIGTERM);
                return ControlFlow::Break(Some(HbTick::Thrash));
            }
            HbTick::Ok => {}
        }
        self.watch_still(b, stop, now, &mut w.seen);
        if !b.renew(now + self.lease_s) {
            return ControlFlow::Break(None);
        }
        b.overlaps();
        if let Some(why) = b.sent_back() {
            b.log(&format!(
                "{}: {} was sent back ({why}) while this session ran — stopping it",
                self.rune, self.bead
            ));
            stop.mark_sent_back(&why);
            stop.trip(libc::SIGTERM);
            return ControlFlow::Break(None);
        }
        if let Some(feed) = b.feed() {
            feed.renewal(now, b.renewal_outcome());
        }
        ControlFlow::Continue(())
    }
}

pub fn mtime(p: &Path) -> i64 {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(p).map(|m| m.mtime()).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::CommandExt;
    use std::sync::Mutex;

    #[derive(Default)]
    struct FakeBeat {
        now: Mutex<i64>,
        mtimes: Mutex<Vec<i64>>,
        /// What each `trace_progress` call answers (the last repeats); empty: 0.
        progress: Mutex<Vec<u64>>,
        fuse: String,
        logs: Mutex<Vec<String>>,
        beats: Mutex<u32>,
        /// Every deadline a beat renewed to.
        renewals: Mutex<Vec<i64>>,
        /// End the heartbeat after this many renewals (0: never).
        stop_after: usize,
        /// Every (status, note) the heartbeat recorded as the session's disposition.
        dispositions: Mutex<Vec<(String, String)>>,
        /// The beat (1-based) from which `sent_back` answers `Some(..)` (0: never).
        sent_back_at: usize,
        /// What each `descendants` call answers (the last repeats); empty: no descendants. A
        /// fake process's `start` is the beat epoch it started at.
        procs: Mutex<Vec<Vec<Proc>>>,
        /// The still file's text as each renewal found it.
        still_seen: Mutex<Vec<Option<String>>>,
        run: PathBuf,
        feed: Option<Arc<SessionFeed>>,
        /// The beat (1-based) from which the renewal is refused (0: never).
        refused_at: usize,
        usage_tail: Mutex<Option<saga_claude::UsageTail>>,
    }
    impl Beat for FakeBeat {
        fn usage(&self, now: i64, last: bool) {
            if let Some(t) = self.usage_tail.lock().unwrap().as_mut() {
                t.step(now, last);
            }
        }
        fn feed(&self) -> Option<&SessionFeed> {
            self.feed.as_deref()
        }
        fn renewal_outcome(&self) -> Renewal {
            match *self.beats.lock().unwrap() as usize {
                n if self.refused_at == 0 || n < self.refused_at => Renewal::Applied,
                // Every other refused beat cannot be judged: an unsteady store.
                n if (n - self.refused_at) % 2 == 1 => Renewal::Unjudged,
                _ => Renewal::Refused,
            }
        }
        fn descendants(&self, _agent: i32) -> Vec<Proc> {
            let mut p = self.procs.lock().unwrap();
            if p.len() > 1 {
                p.remove(0)
            } else {
                p.first().cloned().unwrap_or_default()
            }
        }
        fn age_secs(&self, p: &Proc, now: i64) -> Option<i64> {
            Some(now - p.start as i64)
        }
        fn sent_back(&self) -> Option<String> {
            let n = *self.beats.lock().unwrap() as usize;
            (self.sent_back_at != 0 && n >= self.sent_back_at)
                .then(|| "REWORK suites-failed".to_string())
        }
        fn now(&self) -> i64 {
            let mut n = self.now.lock().unwrap();
            *n += 60;
            *n
        }
        fn trace_mtime(&self) -> i64 {
            let mut m = self.mtimes.lock().unwrap();
            if m.len() > 1 {
                m.remove(0)
            } else {
                m[0]
            }
        }
        fn trace_progress(&self) -> u64 {
            let mut p = self.progress.lock().unwrap();
            if p.len() > 1 {
                p.remove(0)
            } else {
                p.first().copied().unwrap_or(0)
            }
        }
        fn fuse(&self) -> String {
            self.fuse.clone()
        }
        fn trace_last(&self, _n: usize) -> String {
            "the last entry".into()
        }
        fn renew(&self, lease_until: i64) -> bool {
            *self.beats.lock().unwrap() += 1;
            self.still_seen
                .lock()
                .unwrap()
                .push(std::fs::read_to_string(self.run.join("dwarf/sp-a.still")).ok());
            let mut r = self.renewals.lock().unwrap();
            r.push(lease_until);
            self.stop_after == 0 || r.len() < self.stop_after
        }
        fn disposition(&self, status: &str, note: &str) {
            self.dispositions
                .lock()
                .unwrap()
                .push((status.into(), note.into()));
        }
        fn log(&self, m: &str) {
            self.logs.lock().unwrap().push(m.into());
        }
    }

    fn tmp(n: &str) -> testkit::TempDir {
        testkit::TempDir::new(&format!("dwarf-hb-{n}"))
    }

    /// Fake seconds: the agent writes its line at `says`, and the session is stopped at 200.
    struct Script<'a> {
        at: Mutex<u64>,
        says: Option<u64>,
        log: PathBuf,
        stop: &'a Stop,
    }
    impl SessionClock for Script<'_> {
        fn now(&self) -> Duration {
            Duration::from_secs(*self.at.lock().unwrap())
        }
        fn compiling(&self, _: &Path) -> bool {
            false
        }
        fn pause(&self, _: Duration) {
            let mut at = self.at.lock().unwrap();
            *at += 1;
            if Some(*at) == self.says {
                note_raw(&self.log, "{\"type\":\"system\"}");
            }
            if *at == 200 {
                self.stop.kill_session();
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn note_raw(log: &Path, line: &str) {
        use std::io::Write;
        let mut f = OpenOptions::new().append(true).open(log).unwrap();
        writeln!(f, "{line}").unwrap();
    }

    /// What a launch that writes its line at `says` is judged: its silence, if it was ended for it.
    fn launch_speaking_at(name: &str, says: Option<u64>) -> Option<Silent> {
        let d = tmp(name);
        let log = d.join("log");
        // An earlier launch's line and this one's stderr are no sign of life.
        std::fs::write(&log, "{\"earlier\":1}\n").unwrap();
        let stop = Stop::default();
        stop.expect_first_line(FirstLine::of(log.clone()));
        note_raw(&log, "stderr: connecting");
        let spec = SessionSpec {
            prog: "sleep".into(),
            args: vec![],
            stdin_file: log.clone(),
            log: log.clone(),
            cwd: d.to_path_buf(),
            env: BTreeMap::new(),
            timeout: None,
            halted: None,
            boxed: None,
        };
        let clock = Script {
            at: Mutex::new(0),
            says,
            log,
            stop: &stop,
        };
        let mut cmd = std::process::Command::new("sleep");
        cmd.arg("600").process_group(0);
        supervise(&spec, &stop, &clock, cmd, None);
        stop.silent()
    }

    #[test_id(tafz8kq)]
    #[test]
    fn a_launch_that_writes_no_line_is_ended_at_the_bound() {
        let quiet = launch_speaking_at("silent", None).expect("ended for its silence");
        assert_eq!(quiet.waited_s, FIRST_LINE_SECS);
        assert!(quiet.procs[0].contains("sleep 600"), "{:?}", quiet.procs);
    }

    #[test_id(tx708x4)]
    #[test]
    fn a_slow_start_inside_the_bound_is_left_running() {
        assert_eq!(launch_speaking_at("slow", Some(FIRST_LINE_SECS - 1)), None);
    }

    #[test_id(t5e6mrk)]
    #[test]
    fn a_launch_that_speaks_and_then_stops_is_not_held_to_the_first_line_bound() {
        assert_eq!(launch_speaking_at("stops", Some(1)), None);
    }

    // A silent trace lapses the lease, records a lapsed disposition, trips the stop.
    #[test_id(tmumlte)]
    #[test]
    fn silent_trace_lapses_and_trips() {
        let d = tmp("lapse");
        let hb = Heartbeat {
            bead: "sp-a".into(),
            rune: "builder".into(),
            run: d.to_path_buf(),
            lease_s: 120,
            every: Duration::from_millis(1),
            wall_min: 20,
        };
        let b = FakeBeat {
            now: Mutex::new(0),
            mtimes: Mutex::new(vec![5]),
            fuse: "0".into(),
            logs: Mutex::new(vec![]),
            beats: Mutex::new(0),
            ..Default::default()
        };
        let stop = Stop::default();
        let r = hb.run(&b, &stop, &AtomicBool::new(false));
        assert_eq!(r, Some(HbTick::Lapse));
        assert_eq!(stop.signalled(), Some(15));
        let recorded = b.dispositions.lock().unwrap().clone();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].0, "lapsed");
        assert!(recorded[0].1.contains("\tthe last entry"));
        assert!(
            !d.join("sp-a.lapsed").exists(),
            "no marker file: the row carries the outcome"
        );
        assert!(b.logs.lock().unwrap()[0].contains("sp-a lease lapsed (trace quiet"));
        assert!(d.join("dwarf/sp-a.lease").is_file());
    }

    // Waiting on a harness-owned slot renews however long the trace is still; the quiet clock
    // restarts when the wait ends.
    #[test_id(tamyybd)]
    #[test]
    fn a_harness_wait_longer_than_the_lease_never_lapses_and_the_clock_restarts_after() {
        let d = tmp("hwait");
        let hb = Heartbeat {
            bead: "sp-a".into(),
            rune: "builder".into(),
            run: d.to_path_buf(),
            lease_s: 120,
            every: Duration::from_millis(1),
            wall_min: 10_000,
        };
        let b = FakeBeat {
            mtimes: Mutex::new(vec![5]),
            fuse: "0".into(),
            stop_after: 6,
            ..Default::default()
        };
        let stop = Stop::default();
        let wait = stop.harness_waiting(1);
        assert_eq!(
            hb.run(&b, &stop, &AtomicBool::new(false)),
            None,
            "ended by the renewal count, not a lapse"
        );
        assert_eq!(
            b.renewals.lock().unwrap().len(),
            6,
            "six beats = 360s of still trace against a 120s lease"
        );
        assert!(b.dispositions.lock().unwrap().is_empty());
        assert!(!b
            .logs
            .lock()
            .unwrap()
            .iter()
            .any(|l| l.contains("lease lapsed")));
        assert_eq!(stop.signalled(), None);
        drop(wait);
        assert_eq!(stop.harness_wait.load(Ordering::SeqCst), 0);
        let b2 = FakeBeat {
            now: Mutex::new(*b.now.lock().unwrap()),
            mtimes: Mutex::new(vec![5]),
            fuse: "0".into(),
            ..Default::default()
        };
        assert_eq!(
            hb.run(&b2, &stop, &AtomicBool::new(false)),
            Some(HbTick::Lapse),
            "a still trace lapses as before once the wait is over"
        );
        assert_eq!(b2.dispositions.lock().unwrap()[0].0, "lapsed");
    }

    // turns advance, the deliverable does not → thrash.
    #[test_id(th45cj0)]
    #[test]
    fn growing_trace_with_a_stale_fuse_thrashes() {
        let d = tmp("thrash");
        let hb = Heartbeat {
            bead: "sp-a".into(),
            rune: "builder".into(),
            run: d.to_path_buf(),
            lease_s: 600,
            every: Duration::from_millis(1),
            wall_min: 2,
        };
        let b = FakeBeat {
            now: Mutex::new(0),
            mtimes: Mutex::new(vec![1, 2, 2, 2, 2, 2]),
            fuse: "30".into(),
            logs: Mutex::new(vec![]),
            beats: Mutex::new(0),
            ..Default::default()
        };
        let stop = Stop::default();
        let r = hb.run(&b, &stop, &AtomicBool::new(false));
        assert_eq!(r, Some(HbTick::Thrash));
        let recorded = b.dispositions.lock().unwrap().clone();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].0, "thrash");
        assert!(recorded[0].1.starts_with("the last entry"));
        assert!(
            !d.join("sp-a.thrash").exists(),
            "no marker file: the row carries the outcome"
        );
        assert!(b.logs.lock().unwrap()[0].contains("deliverable stalled 30m session"));
        assert!(
            *b.beats.lock().unwrap() >= 1,
            "bd heartbeat ran on the renewing beats"
        );
    }

    /// sp-2jf0a: a session many leases long renews on every beat, each renewal a fresh
    /// `now + lease` — so the claim's lease advances for as long as the session runs, and
    /// stops advancing the moment the heartbeat does (a dead holder's lease just expires).
    #[test_id(txjm6iq)]
    #[test]
    fn a_session_longer_than_its_lease_renews_on_every_beat_with_an_advancing_deadline() {
        let d = tmp("renew");
        let hb = Heartbeat {
            bead: "sp-a".into(),
            rune: "builder".into(),
            run: d.to_path_buf(),
            lease_s: 120,
            every: Duration::from_millis(1),
            wall_min: 10_000,
        };
        // The trace grows every beat: a live session. now() steps 60s a call.
        let b = FakeBeat {
            mtimes: Mutex::new((1..=40).collect()),
            fuse: "?".into(),
            stop_after: 20,
            ..Default::default()
        };
        let stop = Stop::default();
        assert_eq!(hb.run(&b, &stop, &AtomicBool::new(false)), None);
        assert_eq!(stop.signalled(), None, "a live session is never tripped");
        let r = b.renewals.lock().unwrap().clone();
        assert_eq!(r.len(), 20);
        assert!(
            r.windows(2).all(|w| w[1] > w[0]),
            "every renewal advances: {r:?}"
        );
        assert!(
            *r.last().unwrap() - r[0] > 120 * 5,
            "the session outlived several leases: {r:?}"
        );
        assert!(
            r.iter().all(|&u| u % 60 == 0 && u >= 120 + 60),
            "each deadline is that beat's now + lease: {r:?}"
        );
    }

    #[derive(Clone, Default)]
    struct Recording(Arc<Mutex<Vec<(String, serde_json::Value)>>>);
    impl crate::session_feed::Outlet for Recording {
        fn publish(&self, topic: &str, payload: &serde_json::Value) {
            self.0.lock().unwrap().push((topic.into(), payload.clone()));
        }
        fn clear(&self, topic: &str) {
            self.publish(topic, &serde_json::json!({"state": "clear"}));
        }
    }
    impl Recording {
        /// (topic below `session/sp-a/`, the state word, `at`) in publish order.
        fn seen(&self) -> Vec<(String, String, i64)> {
            let all = self.0.lock().unwrap();
            all.iter()
                .map(|(t, p)| {
                    (
                        t.trim_start_matches("session/sp-a/").to_string(),
                        p["state"].as_str().unwrap_or("").to_string(),
                        p["at"].as_i64().or(p["started_at"].as_i64()).unwrap_or(-1),
                    )
                })
                .collect()
        }
    }

    fn feed(out: &Recording) -> (Arc<SessionFeed>, crate::session_feed::Retained) {
        let mut retained = None;
        let feed = SessionFeed::new("sp-a", "builder", 300, |r| {
            retained = Some(r);
            Box::new(out.clone())
        });
        (Arc::new(feed), retained.unwrap())
    }

    /// Beats once a virtual minute until `beats` renewals have run.
    fn beat_for(
        d: &testkit::TempDir,
        feed: &Arc<SessionFeed>,
        from: i64,
        beats: usize,
        refused_at: usize,
    ) {
        let hb = Heartbeat {
            bead: "sp-a".into(),
            rune: "builder".into(),
            run: d.to_path_buf(),
            lease_s: 600,
            every: Duration::from_millis(1),
            wall_min: 10_000,
        };
        let b = FakeBeat {
            now: Mutex::new(from),
            mtimes: Mutex::new((1..=200).collect()),
            fuse: "?".into(),
            stop_after: beats,
            feed: Some(Arc::clone(feed)),
            refused_at,
            ..Default::default()
        };
        assert_eq!(hb.run(&b, &Stop::default(), &AtomicBool::new(false)), None);
    }

    fn row(topic: &str, state: &str, at: i64) -> (String, String, i64) {
        (topic.into(), state.into(), at)
    }

    #[test_id(tj5ty6p)]
    #[test]
    fn a_session_publishes_each_age_once_then_ended_then_clears_its_topics_and_says_nothing_after()
    {
        let d = tmp("ages");
        let out = Recording::default();
        let (feed, retained) = feed(&out);
        beat_for(&d, &feed, 0, 3, 0);
        assert_eq!(
            out.seen(),
            [],
            "nothing is published before the session launches"
        );
        let t = 600;
        feed.started(t, Some(4));
        beat_for(&d, &feed, t, 70, 0);
        feed.ended(t + 4300, 0, 4300);
        beat_for(&d, &feed, t + 4300, 70, 1);
        assert_eq!(
            out.seen(),
            [
                row("state", "started", t),
                row("age/15m", "", t + 900),
                row("age/30m", "", t + 1800),
                row("age/60m", "", t + 3600),
                row("state", "ended", t + 4300),
                row("state", "clear", -1),
                row("age/15m", "clear", -1),
                row("age/30m", "clear", -1),
                row("age/60m", "clear", -1),
            ]
        );
        assert_eq!(
            out.0.lock().unwrap()[2].1,
            serde_json::json!({"at": t + 1800, "sessions": 4})
        );
        assert_eq!(
            retained.messages(),
            [],
            "a reconnect after the end republishes nothing"
        );
    }

    #[test_id(t7x5qxw)]
    #[test]
    fn a_session_still_running_five_minutes_after_its_renewal_is_first_refused_is_published_lingering_once(
    ) {
        let d = tmp("linger");
        let out = Recording::default();
        let (feed, retained) = feed(&out);
        feed.started(0, None);
        // Beats at 120, 180, ...; the third renewal, at 240, is the first refused.
        beat_for(&d, &feed, 0, 12, 3);
        assert_eq!(
            out.seen(),
            [
                row("state", "started", 0),
                row("state", "lingering", 240 + 300)
            ]
        );
        assert_eq!(retained.messages()[0].1["state"], "lingering");
    }

    #[test_id(tq0039v)]
    #[test]
    fn a_stop_request_trips_the_session_and_is_consumed() {
        let d = tmp("stopreq");
        let hb = Heartbeat {
            bead: "sp-a".into(),
            rune: "builder".into(),
            run: d.to_path_buf(),
            lease_s: 600,
            every: Duration::from_millis(1),
            wall_min: 10_000,
        };
        std::fs::create_dir_all(d.join("dwarf")).unwrap();
        std::fs::write(crate::stop::request_file(&d, "sp-a"), "why\n").unwrap();
        let b = FakeBeat {
            mtimes: Mutex::new((1..=10).collect()),
            fuse: "?".into(),
            ..Default::default()
        };
        let stop = Stop::default();
        assert_eq!(hb.run(&b, &stop, &AtomicBool::new(false)), None);
        assert_eq!(stop.signalled(), Some(libc::SIGTERM));
        assert!(
            !crate::stop::requested(&d, "sp-a"),
            "the request is consumed"
        );
        assert!(b.logs.lock().unwrap()[0].contains("stop requested"));
        assert_eq!(
            b.dispositions.lock().unwrap().clone(),
            vec![("slain".to_string(), "why".to_string())]
        );
    }

    fn session_pidfile(d: &Path, pid: u32) -> PathBuf {
        let pf = d.join("dwarf-builder-sp-a.pid");
        std::fs::write(&pf, format!("{pid}\n")).unwrap();
        strand::probe::write_lease(&pf, i64::MAX / 2);
        pf
    }

    fn beats(d: &Path, beats: usize) -> (Option<HbTick>, Stop, FakeBeat) {
        let hb = Heartbeat {
            bead: "sp-a".into(),
            rune: "builder".into(),
            run: d.to_path_buf(),
            lease_s: 600,
            every: Duration::from_millis(1),
            wall_min: 10_000,
        };
        let b = FakeBeat {
            mtimes: Mutex::new((1..=40).collect()),
            fuse: "?".into(),
            stop_after: beats,
            ..Default::default()
        };
        let stop = Stop::default();
        let r = hb.run(&b, &stop, &AtomicBool::new(false));
        (r, stop, b)
    }

    #[test_id(txx4uap)]
    #[test]
    fn a_request_made_for_an_ended_session_does_not_stop_the_next_one_and_is_dropped() {
        let d = tmp("stopstale");
        session_pidfile(&d, 111);
        crate::stop::request(&d, "sp-a", "old tip red", 0).unwrap();
        let pf = session_pidfile(&d, 222);
        let (r, stop, b) = beats(&d, 4);
        assert_eq!(r, None);
        assert_eq!(stop.signalled(), None);
        assert!(
            b.dispositions.lock().unwrap().is_empty(),
            "no slain disposition"
        );
        assert!(
            !crate::stop::requested(&d, "sp-a"),
            "the stale request is not left behind"
        );
        let _ = pf;
    }

    #[test_id(tavbfq7)]
    #[test]
    fn a_request_made_while_the_session_is_live_stops_it_with_that_reason() {
        let d = tmp("stoplive");
        session_pidfile(&d, 222);
        crate::stop::request(&d, "sp-a", "this tip red", 0).unwrap();
        let (_, stop, b) = beats(&d, 4);
        assert_eq!(stop.signalled(), Some(libc::SIGTERM));
        assert_eq!(
            b.dispositions.lock().unwrap().clone(),
            vec![("slain".to_string(), "this tip red".to_string())]
        );
    }

    #[test_id(tbkwnxq)]
    #[test]
    fn a_stop_request_during_a_harness_wait_still_ends_the_session() {
        let d = tmp("stopwait");
        let hb = Heartbeat {
            bead: "sp-a".into(),
            rune: "builder".into(),
            run: d.to_path_buf(),
            lease_s: 600,
            every: Duration::from_millis(1),
            wall_min: 10_000,
        };
        std::fs::create_dir_all(d.join("dwarf")).unwrap();
        std::fs::write(crate::stop::request_file(&d, "sp-a"), "why\n").unwrap();
        let b = FakeBeat {
            mtimes: Mutex::new(vec![5]),
            fuse: "?".into(),
            ..Default::default()
        };
        let stop = Stop::default();
        let _wait = stop.harness_waiting(1);
        assert_eq!(hb.run(&b, &stop, &AtomicBool::new(false)), None);
        assert_eq!(stop.signalled(), Some(libc::SIGTERM));
        assert_eq!(
            b.dispositions.lock().unwrap().clone(),
            vec![("slain".to_string(), "why".to_string())]
        );
    }

    #[test_id(t1182r0)]
    #[test]
    fn every_beat_renews_the_identity_lease_to_a_short_window() {
        let d = tmp("idlease");
        let pf = d.join("dwarf-builder-sp-a.pid");
        std::fs::write(&pf, "1\n").unwrap();
        let hb = Heartbeat {
            bead: "sp-a".into(),
            rune: "builder".into(),
            run: d.to_path_buf(),
            lease_s: 6000,
            every: Duration::from_millis(1),
            wall_min: 10_000,
        };
        let b = FakeBeat {
            mtimes: Mutex::new((1..=10).collect()),
            fuse: "?".into(),
            stop_after: 3,
            ..Default::default()
        };
        assert_eq!(hb.run(&b, &Stop::default(), &AtomicBool::new(false)), None);
        let deadline: i64 = std::fs::read_to_string(strand::probe::lease_file(&pf))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(
            deadline <= 60 * 4 + IDENTITY_TTL_FLOOR,
            "the identity lease is the short liveness window, not the session lease: {deadline}"
        );
    }

    #[test_id(tft4rja)]
    #[test]
    fn shutdown_ends_quietly() {
        let d = tmp("down");
        let hb = Heartbeat {
            bead: "sp-a".into(),
            rune: "b".into(),
            run: d.to_path_buf(),
            lease_s: 600,
            every: Duration::from_secs(60),
            wall_min: 20,
        };
        let b = FakeBeat {
            now: Mutex::new(0),
            mtimes: Mutex::new(vec![1]),
            fuse: "?".into(),
            logs: Mutex::new(vec![]),
            beats: Mutex::new(0),
            ..Default::default()
        };
        let stop = Stop::default();
        assert_eq!(hb.run(&b, &stop, &AtomicBool::new(true)), None);
        assert_eq!(stop.signalled(), None);
    }

    #[test_id(tohgwm0)]
    #[test]
    fn a_send_back_stops_the_session_and_marks_it() {
        let d = tmp("sentback");
        let hb = Heartbeat {
            bead: "sp-a".into(),
            rune: "builder".into(),
            run: d.to_path_buf(),
            lease_s: 600,
            every: Duration::from_millis(1),
            wall_min: 10_000,
        };
        let b = FakeBeat {
            mtimes: Mutex::new((1..=40).collect()),
            fuse: "?".into(),
            sent_back_at: 3,
            ..Default::default()
        };
        let stop = Stop::default();
        assert_eq!(hb.run(&b, &stop, &AtomicBool::new(false)), None);
        assert_eq!(stop.signalled(), Some(libc::SIGTERM));
        assert_eq!(
            stop.sent_back_why().as_deref(),
            Some("REWORK suites-failed")
        );
        assert_eq!(*b.beats.lock().unwrap(), 3);
        assert!(b.logs.lock().unwrap().iter().any(|l| l == "builder: sp-a was sent back (REWORK suites-failed) while this session ran — stopping it"));
        assert!(
            b.dispositions.lock().unwrap().is_empty(),
            "the row is not touched"
        );
    }

    #[test_id(t9ylooq)]
    #[test]
    fn a_bead_never_sent_back_keeps_renewing() {
        let d = tmp("notsentback");
        let hb = Heartbeat {
            bead: "sp-a".into(),
            rune: "builder".into(),
            run: d.to_path_buf(),
            lease_s: 600,
            every: Duration::from_millis(1),
            wall_min: 10_000,
        };
        let b = FakeBeat {
            mtimes: Mutex::new((1..=40).collect()),
            fuse: "?".into(),
            stop_after: 6,
            ..Default::default()
        };
        let stop = Stop::default();
        assert_eq!(hb.run(&b, &stop, &AtomicBool::new(false)), None);
        assert_eq!(b.renewals.lock().unwrap().len(), 6);
        assert_eq!(stop.signalled(), None);
        assert_eq!(stop.sent_back_why(), None);
    }

    thread_local! {
        static SENT: std::cell::RefCell<Vec<(libc::pid_t, libc::c_int)>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    fn record_signal(pid: libc::pid_t, sig: libc::c_int) -> libc::c_int {
        SENT.with_borrow_mut(|s| s.push((pid, sig)));
        0
    }

    fn sent() -> Vec<(libc::pid_t, libc::c_int)> {
        SENT.take()
    }

    /// A group `watch_still` consults `FakeBeat` about, signalled only into the recorder.
    const PLACEHOLDER_PGID: i32 = 4242;

    fn recording_stop(pgid: i32) -> Stop {
        let stop = Stop::with_signaller(record_signal);
        stop.pgid.store(pgid, Ordering::SeqCst);
        stop
    }

    #[test_id(tiqdyfd)]
    #[test]
    fn only_a_process_group_above_one_is_signalled() {
        for refused in [1, -1, 0] {
            let stop = recording_stop(refused);
            stop.trip(libc::SIGTERM);
            assert_eq!(sent(), [], "pgid {refused}");
            assert_eq!(stop.signalled(), Some(libc::SIGTERM), "pgid {refused}");
        }
        recording_stop(PLACEHOLDER_PGID).trip(libc::SIGTERM);
        assert_eq!(sent(), [(-PLACEHOLDER_PGID, libc::SIGTERM)]);
    }

    fn still_hb(d: &testkit::TempDir) -> Heartbeat {
        Heartbeat {
            bead: "sp-a".into(),
            rune: "builder".into(),
            run: d.to_path_buf(),
            lease_s: 6000,
            every: Duration::from_millis(1),
            wall_min: 10_000,
        }
    }

    fn proc(pid: u32, start: i64, wchar: u64, argv: &str) -> Proc {
        Proc {
            pid,
            start: start as u64,
            wchar: Some(wchar),
            argv: argv.into(),
        }
    }

    fn silent_tree() -> Vec<Vec<Proc>> {
        vec![vec![proc(
            7,
            60,
            10,
            "target/debug/deps/hung-0123456789abcdef",
        )]]
    }

    /// The first beat's epoch: the fake clock steps 60s a call and the session start takes one.
    const FIRST_BEAT: i64 = 120;

    /// Runs `beats` beats of a quiet transcript over the tree `at(beat epoch)` answers, and
    /// returns each beat's epoch with the still file as that beat left it.
    fn watch(
        name: &str,
        beats: usize,
        at: impl Fn(i64) -> Vec<Proc>,
    ) -> Vec<(i64, Option<serde_json::Value>)> {
        let d = tmp(name);
        let stop = recording_stop(PLACEHOLDER_PGID);
        let epochs: Vec<i64> = (0..beats as i64).map(|n| FIRST_BEAT + 60 * n).collect();
        let b = FakeBeat {
            mtimes: Mutex::new(vec![5]),
            fuse: "?".into(),
            stop_after: beats,
            procs: Mutex::new(epochs.iter().map(|&t| at(t)).collect()),
            run: d.to_path_buf(),
            ..Default::default()
        };
        Heartbeat {
            every: Duration::ZERO,
            ..still_hb(&d)
        }
        .run(&b, &stop, &AtomicBool::new(false));
        let seen = b.still_seen.lock().unwrap();
        assert_eq!(seen.len(), beats);
        epochs
            .into_iter()
            .zip(
                seen.iter()
                    .map(|s| s.as_deref().map(|s| serde_json::from_str(s).unwrap())),
            )
            .collect()
    }

    fn files(seen: &[(i64, Option<serde_json::Value>)]) -> Vec<&serde_json::Value> {
        seen.iter().filter_map(|(_, f)| f.as_ref()).collect()
    }

    #[test_id(tyi99lu)]
    #[test]
    fn a_long_test_run_that_keeps_starting_binaries_and_writing_leaves_no_still_file() {
        let seen = watch("still-suites", 20, |t| {
            let nth = (t - FIRST_BEAT) / 180;
            vec![
                proc(10, FIRST_BEAT - 1200, t as u64, "cargo test -p a -p b"),
                proc(
                    100 + nth as u32,
                    FIRST_BEAT + 180 * nth,
                    5,
                    "target/debug/deps/a-0123456789abcdef",
                ),
            ]
        });
        assert_eq!(files(&seen), Vec::<&serde_json::Value>::new());
    }

    #[test_id(tjt538d)]
    #[test]
    fn a_load_wait_loop_leaves_no_still_file() {
        let seen = watch("still-loadwait", 20, |t| {
            vec![
                proc(
                    10,
                    FIRST_BEAT,
                    5,
                    "bash -c while load>30; do sleep 10; done",
                ),
                proc(t as u32, t, 0, "sleep 10"),
            ]
        });
        assert_eq!(files(&seen), Vec::<&serde_json::Value>::new());
    }

    // The submit polls once a minute against a 30s beat, so every other beat finds it silent:
    // each such still period ends at the next beat, before it has any age.
    #[test_id(twcq8vg)]
    #[test]
    fn a_submit_polling_the_forge_never_builds_up_a_still_period() {
        let seen = watch("still-submit", 50, |t| {
            vec![proc(
                10,
                FIRST_BEAT,
                ((t - FIRST_BEAT) / 120) as u64,
                "work submit",
            )]
        });
        assert!(
            files(&seen).iter().all(|f| f["since"] == f["at"]),
            "{:?}",
            files(&seen)
        );
        assert!(
            seen.windows(2)
                .all(|w| w[0].1.is_none() || w[1].1.is_none()),
            "the next beat removes the file"
        );
    }

    #[test_id(t8xwmmw)]
    #[test]
    fn a_sleep_is_a_declared_wait_until_its_seconds_have_passed() {
        let seen = watch("still-sleep", 51, |_| {
            vec![proc(10, FIRST_BEAT, 5, "sleep 1500")]
        });
        for (t, file) in &seen {
            assert_eq!(
                file.is_some(),
                t - FIRST_BEAT >= 1500,
                "at age {}",
                t - FIRST_BEAT
            );
        }
        let (t, last) = seen.last().unwrap();
        assert_eq!(t - FIRST_BEAT, 3000);
        assert_eq!(
            last.as_ref().unwrap(),
            &serde_json::json!({ "since": FIRST_BEAT + 1500, "at": t, "command": "sleep 1500", "command_secs": 3000 })
        );
    }

    #[test_id(t9wr5dh)]
    #[test]
    fn a_silent_test_binary_is_still_and_the_file_names_it_and_both_ages() {
        let binary = "target/debug/deps/spira_runtime-0123456789abcdef --lib";
        // The shell pipeline started first; the binary is the newest and is what the file names.
        let seen = watch("still-hung", 17, |_| {
            vec![
                proc(10, FIRST_BEAT, 50, "cargo test -p spira-runtime --lib"),
                proc(11, FIRST_BEAT, 0, "grep test"),
                proc(12, FIRST_BEAT + 5, 9, binary),
            ]
        });
        assert_eq!(seen[0].1, None, "its first sighting is a new process");
        let (t, last) = seen.last().unwrap();
        assert_eq!(
            last.as_ref().unwrap(),
            &serde_json::json!({ "since": FIRST_BEAT + 60, "at": t, "command": binary, "command_secs": t - (FIRST_BEAT + 5) })
        );
        assert!(t - (FIRST_BEAT + 60) >= 900);
    }

    #[test_id(t442n53)]
    #[test]
    fn the_heartbeats_end_removes_the_still_file() {
        let d = tmp("still-end");
        let stop = recording_stop(PLACEHOLDER_PGID);
        let b = FakeBeat {
            mtimes: Mutex::new(vec![5]),
            fuse: "?".into(),
            stop_after: 4,
            procs: Mutex::new(silent_tree()),
            run: d.to_path_buf(),
            ..Default::default()
        };
        still_hb(&d).run(&b, &stop, &AtomicBool::new(false));
        assert!(b.still_seen.lock().unwrap().last().unwrap().is_some());
        assert!(!d.join("dwarf/sp-a.still").exists());
    }

    #[test_id(tw9g4fw)]
    #[test]
    fn a_replaced_process_restarts_the_still_period_even_when_nothing_writes() {
        // Replaced every 5 beats, flat bytes, no sleep; the second replacement reuses the pid.
        let started = |t: i64| FIRST_BEAT + (t - FIRST_BEAT) / 300 * 300;
        let seen = watch("still-replaced", 15, |t| {
            vec![
                proc(10, FIRST_BEAT, 5, "cargo test"),
                proc(
                    if started(t) == FIRST_BEAT { 11 } else { 12 },
                    started(t),
                    5,
                    "target/debug/deps/a",
                ),
            ]
        });
        for (t, file) in &seen {
            assert_eq!(
                file.as_ref().map(|f| f["since"].as_i64().unwrap()),
                (*t != started(*t)).then(|| started(*t) + 60),
                "at {t}"
            );
        }
    }

    #[test_id(tds2j1d)]
    #[test]
    fn the_proc_reader_sees_this_process_write_and_keeps_its_start() {
        let pid = std::process::id();
        let dir = testkit::TempDir::new("proc-write");
        let before = read_proc(pid).unwrap();
        std::fs::write(dir.join("written"), [0u8; 4096]).unwrap();
        let after = read_proc(pid).unwrap();
        assert!(
            after.wchar.unwrap() >= before.wchar.unwrap() + 4096,
            "{before:?} {after:?}"
        );
        assert_eq!(after.start, before.start);
        assert!(
            !after.argv.is_empty() && after.argv.len() <= ARGV_MAX && !after.argv.contains('\0'),
            "{after:?}"
        );
    }

    #[test_id(t8mhq2w)]
    #[test]
    fn a_child_with_no_descendants_leaves_no_still_file() {
        let d = tmp("still-none");
        let stop = recording_stop(PLACEHOLDER_PGID);
        let b = FakeBeat {
            mtimes: Mutex::new(vec![5]),
            fuse: "?".into(),
            stop_after: 6,
            run: d.to_path_buf(),
            ..Default::default()
        };
        still_hb(&d).run(&b, &stop, &AtomicBool::new(false));
        assert!(b.still_seen.lock().unwrap().iter().all(Option::is_none));
    }

    #[test_id(tzp4c1e)]
    #[test]
    fn a_harness_wait_leaves_no_still_file() {
        let d = tmp("still-hwait");
        let stop = recording_stop(PLACEHOLDER_PGID);
        let _wait = stop.harness_waiting(1);
        let b = FakeBeat {
            mtimes: Mutex::new(vec![5]),
            fuse: "?".into(),
            stop_after: 6,
            procs: Mutex::new(silent_tree()),
            run: d.to_path_buf(),
            ..Default::default()
        };
        still_hb(&d).run(&b, &stop, &AtomicBool::new(false));
        assert!(b.still_seen.lock().unwrap().iter().all(Option::is_none));
    }

    #[test_id(t5v7jhb)]
    #[test]
    fn a_transcript_write_removes_the_still_file() {
        let d = tmp("still-write");
        let stop = recording_stop(PLACEHOLDER_PGID);
        let b = FakeBeat {
            mtimes: Mutex::new(vec![5, 5, 5, 5, 9]),
            progress: Mutex::new(vec![5, 5, 5, 5, 9]),
            fuse: "?".into(),
            stop_after: 6,
            procs: Mutex::new(silent_tree()),
            run: d.to_path_buf(),
            ..Default::default()
        };
        still_hb(&d).run(&b, &stop, &AtomicBool::new(false));
        let seen: Vec<bool> = b
            .still_seen
            .lock()
            .unwrap()
            .iter()
            .map(Option::is_some)
            .collect();
        assert_eq!(
            seen,
            [false, true, true, false, true, true],
            "cleared by the write at beat 4, a fresh still period from beat 5: {seen:?}"
        );
    }

    fn still_epochs(b: &FakeBeat) -> Vec<Option<i64>> {
        let seen = b.still_seen.lock().unwrap();
        seen.iter()
            .map(|s| {
                s.as_deref().map(|s| {
                    serde_json::from_str::<serde_json::Value>(s).unwrap()["since"]
                        .as_i64()
                        .unwrap()
                })
            })
            .collect()
    }

    #[test_id(ta7d2hb)]
    #[test]
    fn heartbeat_only_writes_leave_a_still_period_dated_from_its_first_beat() {
        let d = tmp("still-heartbeats");
        let stop = recording_stop(PLACEHOLDER_PGID);
        let b = FakeBeat {
            mtimes: Mutex::new((0..40).map(|n| 5 + 30 * n).collect()),
            progress: Mutex::new(vec![5]),
            fuse: "?".into(),
            stop_after: 4,
            procs: Mutex::new(silent_tree()),
            run: d.to_path_buf(),
            ..Default::default()
        };
        still_hb(&d).run(&b, &stop, &AtomicBool::new(false));
        assert_eq!(still_epochs(&b), [None, Some(180), Some(180), Some(180)]);
    }

    #[test_id(tq2n8ds)]
    #[test]
    fn a_lapse_removes_the_still_file() {
        let d = tmp("still-lapse");
        let stop = recording_stop(PLACEHOLDER_PGID);
        let hb = Heartbeat {
            lease_s: 150,
            ..still_hb(&d)
        };
        let b = FakeBeat {
            mtimes: Mutex::new(vec![5]),
            fuse: "0".into(),
            procs: Mutex::new(silent_tree()),
            run: d.to_path_buf(),
            ..Default::default()
        };
        assert_eq!(
            hb.run(&b, &stop, &AtomicBool::new(false)),
            Some(HbTick::Lapse)
        );
        assert!(
            b.still_seen.lock().unwrap().iter().any(Option::is_some),
            "still before the lapse"
        );
        assert!(!d.join("dwarf/sp-a.still").exists());
        assert_eq!(sent(), [(-PLACEHOLDER_PGID, libc::SIGTERM)]);
    }

    fn usage_beat(d: &testkit::TempDir, account: Option<&str>) -> FakeBeat {
        let event = saga_claude::lines::rate_limit(
            "1970-01-01T00:01:30.000Z",
            Some((0.25, 9_999_999_999)),
            (0.5, 9_999_999_999),
        );
        std::fs::write(d.join("trace.log"), event).unwrap();
        let tail = account.map(|a| saga_claude::UsageTail {
            trace: d.join("trace.log"),
            run: d.to_path_buf(),
            dir: PathBuf::from(a),
            offset: 0,
            recorded: false,
        });
        FakeBeat {
            mtimes: Mutex::new(vec![5]),
            fuse: "?".into(),
            stop_after: 2,
            run: d.to_path_buf(),
            usage_tail: Mutex::new(tail),
            ..Default::default()
        }
    }

    #[test_id(tv4ksd1)]
    #[test]
    fn each_beat_records_the_trace_reading_at_the_events_own_time() {
        let d = tmp("usage-beat");
        let b = usage_beat(&d, Some("acc/builder"));
        still_hb(&d).run(
            &b,
            &recording_stop(PLACEHOLDER_PGID),
            &AtomicBool::new(false),
        );
        let r = spira_config::claude_usage::read(&d, Path::new("acc/builder")).unwrap();
        assert_eq!(r.five_hour.unwrap().util, 0.25);
        assert_eq!(r.five_hour.unwrap().observed_at, 90);
    }

    #[test_id(tk69evb)]
    #[test]
    fn a_session_ended_before_its_first_beat_still_records_its_reading() {
        let d = tmp("usage-short");
        let b = usage_beat(&d, Some("acc/builder"));
        still_hb(&d).run(
            &b,
            &recording_stop(PLACEHOLDER_PGID),
            &AtomicBool::new(true),
        );
        assert_eq!(
            spira_config::claude_usage::read(&d, Path::new("acc/builder"))
                .unwrap()
                .seven_day
                .unwrap()
                .util,
            0.5
        );
    }

    #[test_id(tdvw28n)]
    #[test]
    fn a_session_on_the_default_sign_in_writes_no_account_reading() {
        let d = tmp("usage-default");
        let b = usage_beat(&d, None);
        still_hb(&d).run(
            &b,
            &recording_stop(PLACEHOLDER_PGID),
            &AtomicBool::new(false),
        );
        assert!(!d.join("account-reading.d").exists());
    }
}
