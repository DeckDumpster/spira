//! The in-process tiers: what the scheduler's cockpit tier tasks call. [`observe`] runs a
//! tier's probes as library calls, each on its probe's own long-lived thread (one per probe name, started on first use, so the
//! thread count is bounded by the tier registries' union) under its own timeout, and answers
//! each probe's fragment by the supervisor's lifecycle (`ok`, `stale` with the last good
//! values, `error`/`timeout` with none beyond [`probes::unread_keys`]); [`publish`] writes one tier's merged `Kv` and merges
//! every tier into `run/cockpit.env`, the pane's read contract, then, when one of the history
//! row's values changed, appends it.
//!
//! Replaces the supervisor's child chain for these probes: no self re-exec, no `timeout`, no
//! `cockpit-collect probe <name>`. A probe still running when asked again is skipped, not
//! stacked: it answers as a fault, exactly as a killed probe did.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use runtime::ports::cpu_charge::{self, Charge};

use crate::probes::inputs::{self, Key};
use crate::probes::{self, Kv};
use crate::{io, quoting};
use ports::state::{replace_if_changed, Unchanged};
use ports::tally::{in_tally, tally, Tally};

/// One probe's answer, in the supervisor's fragment terms.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fragment {
    /// The probe's registry name (`now`, `round`, …).
    pub name: String,
    /// `ok`, `stale`, `error` or `timeout`.
    pub status: &'static str,
    /// When the values were read (the last good read for a `stale` fragment); 0 for none.
    pub at: i64,
    /// Whether this answer is a fault (the probe overran or failed this time).
    pub killed: bool,
    pub kv: Kv,
}

/// The tier fragments' directory under the run dir: one file per tier task.
pub const TIER_DIR: &str = "cockpit.tiers";

struct Job {
    run: fn(&str) -> Option<Kv>,
    task: Option<String>,
    cpu: Charge,
    children: Option<Tally>,
    reply: mpsc::Sender<Option<(i64, Kv)>>,
    /// The key of the probe's inputs, taken before it runs, so a write during it is read next pass.
    key: Option<Key>,
}

/// An answer that stands while its probe's key is `digest` and the clock is before `until`.
#[derive(Clone, Copy)]
struct Standing {
    digest: u64,
    until: i64,
}

struct Memory {
    running: HashSet<String>,
    last_good: HashMap<String, (i64, Kv)>,
    standing: HashMap<String, Standing>,
    workers: HashMap<String, mpsc::Sender<Job>>,
    /// Per observing task, the probe CPU, read calls and program starts no observe has handed on yet.
    unbilled: HashMap<Option<String>, (Charge, Tally)>,
}

fn memory() -> &'static Mutex<Memory> {
    static M: OnceLock<Mutex<Memory>> = OnceLock::new();
    M.get_or_init(|| Mutex::new(Memory { running: HashSet::new(), last_good: HashMap::new(), standing: HashMap::new(), workers: HashMap::new(), unbilled: HashMap::new() }))
}

fn lock() -> std::sync::MutexGuard<'static, Memory> {
    memory().lock().unwrap_or_else(|p| p.into_inner())
}

/// The fault answer: the last good values as `stale`, or `fault` with only
/// [`probes::unread_keys`] when there are none.
fn fault(name: &str, fault: &'static str) -> Fragment {
    match lock().last_good.get(name) {
        Some((at, kv)) => Fragment { name: name.into(), status: "stale", at: *at, killed: true, kv: kv.clone() },
        None => Fragment { name: name.into(), status: fault, at: 0, killed: true, kv: probes::unread_keys(name) },
    }
}

/// Hands `job` to `name`'s worker, starting the worker on first use; false when it cannot run.
fn dispatch(name: &str, job: Job) -> bool {
    let mut m = lock();
    if let Some(tx) = m.workers.get(name) {
        if tx.send(job).is_ok() {
            return true;
        }
        m.workers.remove(name);
        return false;
    }
    let (tx, rx) = mpsc::channel::<Job>();
    let n = name.to_string();
    if std::thread::Builder::new().name(format!("cockpit-{n}")).spawn(move || work(&n, rx)).is_err() {
        return false;
    }
    let sent = tx.send(job).is_ok();
    m.workers.insert(name.to_string(), tx);
    sent
}

/// Seconds the collectors' CPU is averaged over.
const METER_WINDOW_S: i64 = 60;

/// Rolling per-second buckets of the CPU microseconds the probe workers spend.
pub struct Meter {
    since: Option<i64>,
    buckets: [(i64, u64); METER_WINDOW_S as usize],
    total_us: u64,
}

impl Meter {
    pub const fn new() -> Self {
        Meter { since: None, buckets: [(i64::MIN, 0); METER_WINDOW_S as usize], total_us: 0 }
    }

    pub fn add(&mut self, now: i64, us: u64) {
        self.since.get_or_insert(now);
        let b = &mut self.buckets[now.rem_euclid(METER_WINDOW_S) as usize];
        if b.0 != now {
            *b = (now, 0);
        }
        b.1 += us;
        self.total_us += us;
    }

    pub fn total_us(&self) -> u64 {
        self.total_us
    }

    /// ms per second over the trailing window; `None` until a full window has been observed.
    pub fn ms_per_s(&mut self, now: i64) -> Option<u64> {
        let since = *self.since.get_or_insert(now);
        if now - since < METER_WINDOW_S {
            return None;
        }
        let us: u64 = self.buckets.iter().filter(|(t, _)| *t > now - METER_WINDOW_S && *t <= now).map(|(_, us)| us).sum();
        Some(us / 1000 / METER_WINDOW_S as u64)
    }
}

impl Default for Meter {
    fn default() -> Self {
        Self::new()
    }
}

static METER: Mutex<Meter> = Mutex::new(Meter::new());

fn meter() -> std::sync::MutexGuard<'static, Meter> {
    METER.lock().unwrap_or_else(|p| p.into_inner())
}

/// The probe workers' CPU over the last minute, in ms per second.
pub fn collect_cpu_ms_per_s(now: i64) -> Option<u64> {
    meter().ms_per_s(now)
}

fn work(n: &str, jobs: mpsc::Receiver<Job>) {
    while let Ok(Job { run, task, cpu, children, reply, key }) = jobs.recv() {
        let at = io::now();
        let from = ports::tally::thread_cpu_us();
        // Added before the reply, so the observe that waited for it finds it.
        let got = cpu.measure(|| in_tally(children, || std::panic::catch_unwind(|| spira_store::lc_call::as_task_of(task.as_deref(), || run(n))).ok().flatten()));
        if let (Some(from), Some(to)) = (from, ports::tally::thread_cpu_us()) {
            meter().add(io::now(), to.saturating_sub(from));
        }
        let mut m = lock();
        m.running.remove(n);
        m.standing.remove(n);
        if let Some(kv) = &got {
            m.last_good.insert(n.to_string(), (at, kv.clone()));
            if let Some(key) = key {
                let until = inputs::stands_until(n, kv, at).min(at + key.max_age);
                m.standing.insert(n.to_string(), Standing { digest: key.digest, until });
            }
        }
        drop(m);
        let _ = reply.send(got.map(|kv| (at, kv)));
    }
}

/// Every probe in `probes` (registry name, timeout), run at once, each answered within its own
/// timeout. A probe whose previous run is still going is not started again.
pub fn observe(probes: &[(String, Duration)]) -> Vec<Fragment> {
    observe_with(probes, |name| {
        probes::run(name, probes::Cfg::pinned().ok()?)
    })
}

/// [`observe_gated`] holding nothing.
pub fn observe_with(probes: &[(String, Duration)], run: fn(&str) -> Option<Kv>) -> Vec<Fragment> {
    observe_gated(probes, run, &|_| None)
}

/// `name`'s standing answer under `key`, when its inputs are unmoved and it still stands.
fn standing(name: &str, key: Key, now: i64) -> Option<Fragment> {
    let m = lock();
    m.standing.get(name).filter(|s| s.digest == key.digest && now < s.until && !m.running.contains(name))?;
    m.last_good.get(name).map(|(at, kv)| Fragment { name: name.into(), status: "ok", at: *at, killed: false, kv: kv.clone() })
}

/// [`observe`] over `run`, the probe library or a test's stand-in. A probe whose `key_of` is the
/// one its last good answer was read under, while that answer stands, answers it from memory:
/// its thread is not woken. The CPU the probes' threads
/// spent and the read calls they made are added to the caller's [`cpu_charge::current`], and the
/// programs they started to the caller's tally; what a probe that outlives this call spends or
/// starts goes to the next observe by the same task.
pub fn observe_gated(probes: &[(String, Duration)], run: fn(&str) -> Option<Kv>, key_of: &dyn Fn(&str) -> Option<Key>) -> Vec<Fragment> {
    let start = Instant::now();
    let now = io::now();
    let task = spira_store::lc_call::current_task();
    let (cpu, children) = lock().unbilled.entry(task.clone()).or_default().clone();
    let caller = tally();
    let mut waiting = vec![];
    let mut held = HashMap::new();
    for (name, timeout) in probes {
        let key = key_of(name);
        if let Some(f) = key.and_then(|k| standing(name, k, now)) {
            held.insert(name.clone(), f);
            waiting.push((name.clone(), *timeout, None));
            continue;
        }
        if !lock().running.insert(name.clone()) {
            waiting.push((name.clone(), *timeout, None));
            continue;
        }
        let (tx, rx) = mpsc::channel();
        if dispatch(name, Job { run, task: task.clone(), cpu: cpu.clone(), children: caller.as_ref().map(|_| children.clone()), reply: tx, key }) {
            waiting.push((name.clone(), *timeout, Some(rx)));
        } else {
            lock().running.remove(name);
            waiting.push((name.clone(), *timeout, None));
        }
    }
    let fragments = waiting
        .into_iter()
        .map(|(name, timeout, rx)| {
            if let Some(f) = held.remove(&name) {
                return f;
            }
            let Some(rx) = rx else { return fault(&name, "timeout") };
            match rx.recv_timeout(timeout.saturating_sub(start.elapsed())) {
                Ok(Some((at, kv))) => Fragment { name, status: "ok", at, killed: false, kv },
                Ok(None) | Err(mpsc::RecvTimeoutError::Disconnected) => fault(&name, "error"),
                Err(mpsc::RecvTimeoutError::Timeout) => fault(&name, "timeout"),
            }
        })
        .collect();
    if let Some(charge) = cpu_charge::current() {
        charge.add(cpu.take());
        charge.add_read_calls(cpu.take_read_calls());
    }
    if let Some(caller) = caller {
        children.drain().into_iter().for_each(|(program, n)| caller.add(&program, n));
    }
    fragments
}

fn parse_lines(text: &str) -> Vec<(String, String)> {
    text.lines().filter_map(|l| l.split_once('=')).filter(|(k, _)| !k.is_empty()).map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

/// Replaces `path` when `content` differs from what it holds.
fn write_atomic(path: &Path, content: &str) -> Result<(), String> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    replace_if_changed(path, content, Unchanged::Leave).map(|_| ()).map_err(|e| format!("{}: {e}", path.display()))
}

/// Every tier's merged `Kv`, tiers in name order, the first value of a key winning.
fn merged_tiers(dir: &Path) -> Vec<(String, String)> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "env")).collect();
    files.sort();
    let mut seen = HashSet::new();
    files.iter().flat_map(|f| parse_lines(&std::fs::read_to_string(f).unwrap_or_default())).filter(|(k, _)| seen.insert(k.clone())).collect()
}

/// Writes tier `tier`'s merged `Kv` (raw `KEY=value` lines) and merges every tier's into
/// `run/cockpit.env`, quoted as the supervisor's merge quoted it, plus `SP_WRITER` and
/// `SP_COLLECTOR_REV`; then appends the history row if one of its values changed, and
/// [`apply_inflight`]. Answers the snapshot's path.
pub fn publish(run_dir: &Path, status_root: &Path, tier: &str, kv_text: &str) -> Result<String, String> {
    if tier.is_empty() || tier.contains('/') {
        return Err(format!("not a tier name: {tier:?}"));
    }
    let dir = run_dir.join(TIER_DIR);
    write_atomic(&dir.join(format!("{tier}.env")), kv_text)?;
    let merged = merged_tiers(&dir);
    segments().insert(run_dir.to_path_buf(), inflight_segment(&merged));
    let mut out = String::new();
    for (k, v) in merged {
        out.push_str(&format!("{k}={}\n", quoting::self_quote(&v)));
    }
    out.push_str(&format!("SP_WRITER={}\n", quoting::self_quote(&format!("{}:spira-runtime", std::process::id()))));
    let rev = io::try_home_dir().ok().and_then(|h| spira_config::git_refs::head_sha(&h)).map(|s| s[..10].to_string()).unwrap_or_else(|| "unknown".into());
    out.push_str(&format!("SP_COLLECTOR_REV={}\n", quoting::self_quote(&rev)));
    let snap = run_dir.join("cockpit.env");
    let before = snap.is_file().then(|| history_values(&snap));
    write_atomic(&snap, &out)?;
    apply_inflight(run_dir, status_root);
    if before != Some(history_values(&snap)) {
        append_history(run_dir);
    }
    Ok(snap.display().to_string())
}

/// Whether tier `tier`'s file and the merged snapshot are both there to be read.
pub fn published(run_dir: &Path, tier: &str) -> bool {
    run_dir.join(TIER_DIR).join(format!("{tier}.env")).is_file() && run_dir.join("cockpit.env").is_file()
}

/// The in-flight segment of the last publish under each run dir.
fn segments() -> std::sync::MutexGuard<'static, BTreeMap<PathBuf, String>> {
    static SEGMENTS: Mutex<BTreeMap<PathBuf, String>> = Mutex::new(BTreeMap::new());
    SEGMENTS.lock().unwrap_or_else(|p| p.into_inner())
}

fn inflight_segment(merged: &[(String, String)]) -> String {
    merged.iter().find(|(k, _)| k == "SP_INFLIGHT_SEG").map(|(_, v)| v.clone()).unwrap_or_default()
}

/// Each status file's name, inode, length and mtime.
type StatusFiles = Vec<(PathBuf, u64, u64, std::time::SystemTime)>;

fn status_files(status_root: &Path) -> StatusFiles {
    let entries = std::fs::read_dir(ctx_meter::status::status_dir(status_root)).into_iter().flatten().flatten();
    let mut files: StatusFiles = entries.filter(|e| e.path().extension().is_some_and(|x| x == "json")).filter_map(|e| e.metadata().ok().and_then(|m| Some((e.path(), m.ino(), m.len(), m.modified().ok()?)))).collect();
    files.sort();
    files
}

/// Sets the published in-flight segment on every status line file under `status_root` (none
/// when empty), when the segment or a status file moved since it last did. The segment is the
/// last publish's, held in memory; the tier files are read only before this process's first one.
pub fn apply_inflight(run_dir: &Path, status_root: &Path) {
    static APPLIED: Mutex<BTreeMap<PathBuf, (String, StatusFiles)>> = Mutex::new(BTreeMap::new());
    if status_root.as_os_str().is_empty() {
        return;
    }
    let held = segments().get(run_dir).cloned();
    let seg = match held {
        Some(seg) => seg,
        None => {
            let merged = merged_tiers(&run_dir.join(TIER_DIR));
            if merged.is_empty() {
                return;
            }
            segments().entry(run_dir.to_path_buf()).or_insert(inflight_segment(&merged)).clone()
        }
    };
    let mut applied = APPLIED.lock().unwrap_or_else(|p| p.into_inner());
    let files = status_files(status_root);
    if applied.get(status_root).is_some_and(|(was, then)| *was == seg && *then == files) {
        return;
    }
    ctx_meter::status::set_inflight(status_root, &seg);
    applied.insert(status_root.to_path_buf(), (seg, status_files(status_root)));
}

/// The `slots` tsd row, from `field=value` lines (`live`, `ceiling`, `ready`,
/// `capacity_paused`); a missing field is `?`. Appended only when a field differs from the
/// last row this process appended under `run_dir`.
pub fn slots_sample(run_dir: &Path, fields_text: &str) -> Result<String, String> {
    static LAST: Mutex<BTreeMap<PathBuf, Vec<(&str, String)>>> = Mutex::new(BTreeMap::new());
    let given: BTreeMap<String, String> = parse_lines(fields_text).into_iter().collect();
    let fields: Vec<(&str, String)> = ["live", "ceiling", "ready", "capacity_paused"].iter().map(|k| (*k, given.get(*k).cloned().unwrap_or_else(|| "?".into()))).collect();
    let mut last = LAST.lock().unwrap_or_else(|p| p.into_inner());
    if last.get(run_dir) != Some(&fields) {
        io::slots_row(run_dir, &fields, &tsd::iso_utc(io::now() as u64), &tsd::default_host())?;
        last.insert(run_dir.to_path_buf(), fields);
    }
    Ok(String::new())
}

/// The history row's values, every column but `ts`, as the snapshot at `snap_path` holds them.
fn history_values(snap_path: &Path) -> String {
    let snap: HashMap<String, String> = std::fs::read_to_string(snap_path).unwrap_or_default().lines().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.to_string(), v.trim_matches('\'').to_string())).collect();
    ["SP_TOK_WIN", "SP_TOK_DWARF_WIN", "SP_TOK_SESS_WIN", "SP_TOK_DWARF_TURNS", "SP_TOK_SESS_TURNS"]
        .map(|k| snap.get(k).map_or("?", String::as_str))
        .join(",")
}

const HIST_COLS: &str = "ts,tok_win,tok_dwarf_win,tok_sess_win,tok_dwarf_turns,tok_sess_turns";
const HIST_LOCK: &str = ".cockpit-history.lock";

/// `append_history`: read the snapshot back (never the probe's own in-memory output — the
/// snapshot is what every other reader sees) and append one row, rotating the file on a
/// column-set change rather than overwriting it.
pub fn append_history(run_dir: &Path) {
    // The row's time is the publish's: `SP_AT` is the 5 s tier's, whichever tier changed.
    append_row(run_dir, || format!("{},{}", io::now(), history_values(&run_dir.join("cockpit.env"))));
}

/// The exclusive flock every history writer holds, across threads and processes; closing the
/// file releases it.
fn lock_history(run_dir: &Path) -> std::io::Result<std::fs::File> {
    let f = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(run_dir.join(HIST_LOCK))?;
    // SAFETY: flock on an fd we own for the life of `f`.
    while unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX) } != 0 {
        let e = std::io::Error::last_os_error();
        if e.kind() != std::io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
    Ok(f)
}

fn append_row(run_dir: &Path, row: impl FnOnce() -> String) {
    // Header, rotate, append and trim are each read-then-write: never without the lock.
    let _lock = match lock_history(run_dir) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("cockpit-collect: history row skipped, cannot lock {}: {e}", run_dir.join(HIST_LOCK).display());
            return;
        }
    };
    let row = row();
    let hist_path = run_dir.join("cockpit-history.csv");
    let existing = std::fs::read_to_string(&hist_path).ok();
    let needs_header = match &existing {
        None => true,
        Some(c) => c.lines().next() != Some(HIST_COLS),
    };
    if needs_header {
        if let Some(c) = &existing {
            if !c.is_empty() {
                let _ = std::fs::rename(&hist_path, run_dir.join(format!("cockpit-history.csv.{}", io::now())));
            }
        }
        let _ = std::fs::write(&hist_path, format!("{HIST_COLS}\n"));
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().append(true).open(&hist_path) {
        use std::io::Write;
        // One buffer: `writeln!` sends the newline as a write of its own.
        let _ = f.write_all(format!("{row}\n").as_bytes());
    }

    let max: usize = std::env::var("SPIRA_COCKPIT_HISTORY_MAX").ok().and_then(|v| v.parse().ok()).unwrap_or(20160);
    if let Ok(content) = std::fs::read_to_string(&hist_path) {
        let lines: Vec<&str> = content.lines().collect();
        if lines.len() > max + 1 + max / 10 {
            let mut kept = String::new();
            kept.push_str(lines[0]);
            kept.push('\n');
            for l in &lines[lines.len() - max..] {
                kept.push_str(l);
                kept.push('\n');
            }
            let _ = write_atomic(&hist_path, &kept);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ctx_meter::status::{put_status, read_status, status_dir, Status};

    /// Holds the `slow` probe until the test opens it, so an overrun is a fact of the test and
    /// not of the box's load.
    fn gate() -> &'static (Mutex<bool>, std::sync::Condvar) {
        static G: OnceLock<(Mutex<bool>, std::sync::Condvar)> = OnceLock::new();
        G.get_or_init(|| (Mutex::new(false), std::sync::Condvar::new()))
    }

    fn open_gate() {
        let (m, cv) = gate();
        *m.lock().unwrap() = true;
        cv.notify_all();
    }

    #[test_id(tk7z5g7)]
    #[test]
    fn a_probe_runs_on_the_same_thread_every_tick() {
        static IDS: Mutex<Vec<std::thread::ThreadId>> = Mutex::new(Vec::new());
        fn record(_: &str) -> Option<Kv> {
            IDS.lock().unwrap().push(std::thread::current().id());
            Some(vec![("SP_X".into(), "1".into())])
        }
        let probes = [("same-thread-probe".to_string(), Duration::from_secs(5))];
        for _ in 0..3 {
            assert_eq!(observe_with(&probes, record)[0].status, "ok");
        }
        let ids = IDS.lock().unwrap();
        assert_eq!(ids.len(), 3);
        assert!(ids.iter().all(|i| *i == ids[0]), "ids differ: {ids:?}");
    }

    #[test_id(tdu8e9u)]
    #[test]
    fn a_dead_worker_answers_timeout_and_the_next_tick_starts_a_fresh_one() {
        fn ok(_: &str) -> Option<Kv> {
            Some(vec![("SP_X".into(), "1".into())])
        }
        let name = "dead-worker-probe";
        let (tx, rx) = mpsc::channel::<Job>();
        drop(rx);
        lock().workers.insert(name.into(), tx);
        let probes = [(name.to_string(), Duration::from_secs(5))];
        assert_eq!(observe_with(&probes, ok)[0].status, "timeout");
        assert!(!lock().running.contains(name));
        assert_eq!(observe_with(&probes, ok)[0].status, "ok");
    }

    #[test_id(t60oadc)]
    #[test]
    fn a_program_a_probes_thread_starts_is_charged_to_the_observe_that_asked_for_it() {
        fn starts(_: &str) -> Option<Kv> {
            spira_config::bounded::count_start("probe-program".as_ref());
            Some(vec![])
        }
        let probes = [("tallied-probe".to_string(), Duration::from_secs(5))];
        for _ in 0..2 {
            let (fragments, got) = spira_config::bounded::counting(|| observe_with(&probes, starts));
            assert_eq!(fragments[0].status, "ok");
            assert_eq!(got, std::collections::BTreeMap::from([("probe-program".to_string(), 1)]));
        }
    }

    fn quick(name: &str) -> Option<Kv> {
        match name {
            "fast" => Some(vec![("SP_FAST".into(), "1".into())]),
            "slow" => {
                let (m, cv) = gate();
                let _open = cv.wait_while(m.lock().unwrap(), |open| !*open).unwrap();
                Some(vec![("SP_SLOW".into(), "1".into())])
            }
            "boom" => panic!("probe failed"),
            _ => None,
        }
    }

    #[test_id(tfvrk2i)]
    #[test]
    fn a_probe_thread_carries_the_task_it_was_observed_under() {
        fn task_probe(_: &str) -> Option<Kv> {
            Some(vec![("TASK".into(), spira_store::lc_call::current_task().unwrap_or_default())])
        }
        let got = spira_store::lc_call::as_task("cockpit-tier-5s", || observe_with(&[("task-probe".to_string(), Duration::from_secs(5))], task_probe));
        assert_eq!(got[0].kv, vec![("TASK".to_string(), "cockpit-tier-5s".to_string())]);
    }

    #[test_id(t2iw6sb)]
    #[test]
    fn the_meter_totals_a_probes_thread_cpu_and_answers_none_until_a_full_minute() {
        const BURN_US: u64 = 5_000;
        fn burn(_: &str) -> Option<Kv> {
            let from = runtime::ports::thread_cpu_us()?;
            while runtime::ports::thread_cpu_us()? - from < BURN_US {
                std::hint::black_box(0);
            }
            Some(Kv::new())
        }
        assert_eq!(collect_cpu_ms_per_s(io::now()), None);
        let before = meter().total_us();
        observe_with(&[("meter-probe".to_string(), Duration::from_secs(30))], burn);
        assert!(meter().total_us() - before >= BURN_US);

        let mut m = Meter::new();
        assert_eq!(m.ms_per_s(1000), None);
        m.add(1001, 6_000_000);
        assert_eq!(m.ms_per_s(1059), None);
        assert_eq!(m.ms_per_s(1060), Some(100));
        assert_eq!(m.ms_per_s(1062), Some(0));
    }

    #[test_id(t31eosb)]
    #[test]
    fn a_probes_cpu_on_its_own_thread_is_in_the_charge_the_observe_hands_back() {
        const BURN_US: u64 = 20_000;
        fn burn(_: &str) -> Option<Kv> {
            let from = runtime::ports::thread_cpu_us()?;
            while runtime::ports::thread_cpu_us()? - from < BURN_US {
                std::hint::black_box(0);
            }
            Some(Kv::new())
        }
        let charge = Charge::default();
        let got = cpu_charge::charging(charge.clone(), || spira_store::lc_call::as_task("cpu-charge-task", || observe_with(&[("cpu-charge-probe".to_string(), Duration::from_secs(30))], burn)));
        assert_eq!(got[0].status, "ok");
        assert!(charge.take() >= BURN_US);
    }

    #[test_id(t5nx9sp)]
    #[test]
    fn a_probes_read_calls_on_its_own_thread_are_in_the_charge_the_observe_hands_back() {
        fn reads(_: &str) -> Option<Kv> {
            for _ in 0..50 {
                std::fs::read(std::path::Path::new(system_paths::PROC).join("version")).ok()?;
            }
            Some(Kv::new())
        }
        let charge = Charge::default();
        let got = cpu_charge::charging(charge.clone(), || spira_store::lc_call::as_task("read-charge-task", || observe_with(&[("read-charge-probe".to_string(), Duration::from_secs(30))], reads)));
        assert_eq!(got[0].status, "ok");
        let handed = charge.take_read_calls();
        assert!(handed >= 50, "{handed}");
    }

    #[test_id(trmzch4)]
    #[test]
    fn a_late_probes_read_calls_are_charged_to_the_next_observe_of_its_task() {
        static HELD: (Mutex<bool>, std::sync::Condvar) = (Mutex::new(false), std::sync::Condvar::new());
        fn late(_: &str) -> Option<Kv> {
            let _open = HELD.1.wait_while(HELD.0.lock().unwrap(), |open| !*open).unwrap();
            for _ in 0..50 {
                std::fs::read(std::path::Path::new(system_paths::PROC).join("version")).ok()?;
            }
            Some(Kv::new())
        }
        fn nothing(_: &str) -> Option<Kv> {
            Some(Kv::new())
        }
        let observe = |name: &str, wait, run: fn(&str) -> Option<Kv>| {
            let charge = Charge::default();
            let got = cpu_charge::charging(charge.clone(), || spira_store::lc_call::as_task("late-reads-task", || observe_with(&[(name.to_string(), wait)], run)));
            (got[0].status, charge.take_read_calls())
        };
        assert_eq!(observe("late-reads-probe", Duration::from_millis(1), late).0, "timeout");
        *HELD.0.lock().unwrap() = true;
        HELD.1.notify_all();
        // The same worker takes its jobs in order, so this answer follows the late one's billing.
        let (tx, rx) = mpsc::channel();
        assert!(dispatch("late-reads-probe", Job { run: nothing, task: None, cpu: Charge::default(), children: None, reply: tx, key: None }));
        rx.recv().unwrap();
        let (status, charged) = observe("late-reads-other", Duration::from_secs(30), nothing);
        assert_eq!(status, "ok");
        assert!(charged >= 50, "{charged}");
    }

    /// A probe that outlives its observe is billed to the same task's next one, never dropped.
    #[test_id(t9965sv)]
    #[test]
    fn a_late_probes_cpu_is_charged_to_the_next_observe_of_its_task() {
        const BURN_US: u64 = 20_000;
        static HELD: (Mutex<bool>, std::sync::Condvar) = (Mutex::new(false), std::sync::Condvar::new());
        fn late(_: &str) -> Option<Kv> {
            let _open = HELD.1.wait_while(HELD.0.lock().unwrap(), |open| !*open).unwrap();
            let from = runtime::ports::thread_cpu_us()?;
            while runtime::ports::thread_cpu_us()? - from < BURN_US {
                std::hint::black_box(0);
            }
            Some(Kv::new())
        }
        fn nothing(_: &str) -> Option<Kv> {
            Some(Kv::new())
        }
        let observe = |name: &str, wait, run: fn(&str) -> Option<Kv>| {
            let charge = Charge::default();
            let got = cpu_charge::charging(charge.clone(), || spira_store::lc_call::as_task("late-charge-task", || observe_with(&[(name.to_string(), wait)], run)));
            (got[0].status, charge.take())
        };
        assert_eq!(observe("late-charge-probe", Duration::from_millis(1), late).0, "timeout");
        *HELD.0.lock().unwrap() = true;
        HELD.1.notify_all();
        // The same worker takes its jobs in order, so this answer follows the late one's billing.
        let (tx, rx) = mpsc::channel();
        assert!(dispatch("late-charge-probe", Job { run: nothing, task: None, cpu: Charge::default(), children: None, reply: tx, key: None }));
        rx.recv().unwrap();
        let (status, charged) = observe("late-charge-other", Duration::from_secs(30), nothing);
        assert_eq!(status, "ok");
        assert!(charged >= BURN_US, "{charged}");
    }

    #[test_id(too6wbx)]
    #[test]
    fn what_a_probe_starts_after_its_observe_gave_up_goes_to_the_tasks_next_observe() {
        static HELD: (Mutex<bool>, std::sync::Condvar) = (Mutex::new(false), std::sync::Condvar::new());
        fn late(_: &str) -> Option<Kv> {
            drop(HELD.1.wait_while(HELD.0.lock().unwrap(), |open| !*open).unwrap());
            spira_config::bounded::count_start("late-probe-program".as_ref());
            Some(Kv::new())
        }
        fn nothing(_: &str) -> Option<Kv> {
            Some(Kv::new())
        }
        let observe = |name: &str, wait, run: fn(&str) -> Option<Kv>| spira_config::bounded::counting(|| spira_store::lc_call::as_task("late-start-task", || observe_with(&[(name.to_string(), wait)], run)));
        let (first, got) = observe("late-start-probe", Duration::from_millis(1), late);
        assert_eq!((first[0].status, got.len()), ("timeout", 0));
        *HELD.0.lock().unwrap() = true;
        HELD.1.notify_all();
        // The same worker takes its jobs in order, so this answer follows the late probe's end.
        let (tx, rx) = mpsc::channel();
        assert!(dispatch("late-start-probe", Job { run: nothing, task: None, cpu: Charge::default(), children: None, reply: tx, key: None }));
        rx.recv().unwrap();
        let (_, got) = observe("late-start-other", Duration::from_secs(30), nothing);
        assert_eq!(got.get("late-probe-program"), Some(&1));
    }

    #[test_id(tb23owa)]
    #[test]
    fn republishing_an_unchanged_tier_writes_no_snapshot_data() {
        let _env = testkit::env_read();
        let run = testkit::TempDir::new("tier-nowrite");
        publish(run.path(), Path::new(""), "5s", "SP_A=1\n").unwrap();
        let before = ports::state::data_writes();
        publish(run.path(), Path::new(""), "5s", "SP_A=1\n").unwrap();
        assert_eq!(ports::state::data_writes(), before);
        let history = || std::fs::read_to_string(run.path().join("cockpit-history.csv")).unwrap().lines().count();
        assert_eq!(history(), 2, "a publish that left the snapshot alone appends no row");
        publish(run.path(), Path::new(""), "5s", "SP_A=2\n").unwrap();
        assert_eq!(ports::state::data_writes(), before + 2, "tier file and merged snapshot both changed");
    }

    #[test_id(t98o5f7)]
    #[test]
    fn history_is_trimmed_only_past_its_slack_and_back_to_the_cap() {
        let run = testkit::TempDir::new("hist-trim");
        let p = run.path().join("cockpit-history.csv");
        let rows = |_: usize| std::fs::read_to_string(&p).unwrap().lines().count() - 1;
        for _ in 0..25 {
            append_history(run.path());
        }
        assert_eq!(rows(0), 25, "below cap + slack nothing is trimmed");
        {
            let _env = testkit::env(&[("SPIRA_COCKPIT_HISTORY_MAX", Some("20"))]);
            append_history(run.path());
        }
        assert_eq!(rows(0), 20, "past cap + slack it is cut back to the cap");
    }

    #[test_id(ttkrclv)]
    #[test]
    fn each_probe_answers_ok_timeout_or_error_and_an_overrun_is_skipped_then_stale() {
        let probes = |slow_ms| vec![("fast".to_string(), Duration::from_secs(5)), ("slow".to_string(), Duration::from_millis(slow_ms)), ("boom".to_string(), Duration::from_secs(5))];
        let got = observe_with(&probes(50), quick);
        let status: Vec<(&str, &str)> = got.iter().map(|f| (f.name.as_str(), f.status)).collect();
        assert_eq!(status, [("fast", "ok"), ("slow", "timeout"), ("boom", "error")]);
        assert_eq!(got[0].kv, vec![("SP_FAST".to_string(), "1".to_string())]);
        let again = observe_with(&probes(50), quick);
        assert_eq!(again[1].status, "timeout", "a probe still running is skipped, not stacked");
        open_gate();
        let mut done = false;
        for _ in 0..1000 {
            if !lock().running.contains("slow") {
                done = true;
                break;
            }
            // clock-safe: a cap on the wait for the named signal, the slow probe leaving `running`
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(done, "the released slow probe finished");
        let third = observe_with(&probes(5_000), quick);
        assert_eq!((third[1].status, third[1].killed), ("ok", false));
        lock().running.insert("slow".into());
        let fourth = observe_with(&probes(5_000), quick);
        assert_eq!((fourth[1].status, fourth[1].kv.len()), ("stale", 1), "a fault after a good read keeps the last values");
        lock().running.remove("slow");
    }

    #[test_id(t15p57m)]
    #[test]
    fn a_probe_is_run_again_only_when_its_key_moves_or_its_answer_no_longer_stands() {
        static RUNS: Mutex<BTreeMap<String, usize>> = Mutex::new(BTreeMap::new());
        fn counted(name: &str) -> Option<Kv> {
            let mut runs = RUNS.lock().unwrap();
            let n = runs.entry(name.to_string()).or_default();
            *n += 1;
            Some(vec![("SP_RUN".into(), n.to_string())])
        }
        let observe = |name: &str, digest: u64, max_age: i64| {
            let f = observe_gated(&[(name.to_string(), Duration::from_secs(30))], counted, &|_| Some(Key { digest, max_age })).remove(0);
            (f.status, f.kv[0].1.clone())
        };
        let ran = |n: &str| ("ok", n.to_string());
        assert_eq!(observe("gated", 1, 600), ran("1"));
        assert_eq!(observe("gated", 1, 600), ran("1"), "an unmoved key answers from memory");
        assert_eq!(observe("gated", 2, 600), ran("2"), "a moved key reads again in the same pass");
        assert_eq!(observe("expired", 1, 0), ran("1"));
        assert_eq!(observe("expired", 1, 0), ran("2"), "an answer past its hold is read again");
        let ungated = || observe_with(&[("ungated".to_string(), Duration::from_secs(30))], counted)[0].kv[0].1.clone();
        assert_eq!((ungated(), ungated()), ("1".to_string(), "2".to_string()));
    }

    const THREADS: usize = 8;
    const APPENDS: usize = 200;

    /// The history's rows, having checked the header is there once and no line is torn.
    fn whole_rows(run: &Path) -> Vec<String> {
        let text = std::fs::read_to_string(run.join("cockpit-history.csv")).unwrap();
        let mut lines = text.lines();
        assert_eq!(lines.next(), Some(HIST_COLS));
        let rows: Vec<String> = lines.map(String::from).collect();
        for row in &rows {
            assert_ne!(row, HIST_COLS, "the header is written once");
            assert_eq!(row.split(',').count(), HIST_COLS.split(',').count(), "torn row: {row:?}");
        }
        rows
    }

    fn at_once(writer: impl Fn(usize, &std::sync::Barrier) + Sync) {
        let barrier = std::sync::Barrier::new(THREADS);
        std::thread::scope(|s| {
            for t in 0..THREADS {
                let (barrier, writer) = (&barrier, &writer);
                s.spawn(move || {
                    barrier.wait();
                    writer(t, barrier);
                });
            }
        });
    }

    #[test_id(t15rznu)]
    #[test]
    fn overlapping_appends_leave_one_header_and_every_row_whole() {
        let _env = testkit::env_read();
        let run = testkit::TempDir::new("hist-overlap");
        std::fs::write(run.path().join("cockpit.env"), "SP_TOK_WIN='7'\n").unwrap();
        at_once(|_, _| {
            for _ in 0..APPENDS {
                append_history(run.path());
            }
        });
        assert_eq!(whole_rows(run.path()).len(), THREADS * APPENDS);
    }

    #[test_id(t84lcew)]
    #[test]
    fn a_trim_keeps_the_rows_appended_while_it_runs() {
        // Above the rows any other test appends: they share this process's environment.
        const MAX: usize = 100;
        let _env = testkit::env(&[("SPIRA_COCKPIT_HISTORY_MAX", Some("100"))]);
        let run = testkit::TempDir::new("hist-trim-overlap");
        at_once(|t, barrier| {
            let append = |i: usize| append_row(run.path(), || format!("{t}-{i},1,1,1,1,1"));
            for i in 0..APPENDS - 1 {
                append(i);
            }
            // Every thread's last row is then among the newest THREADS, which no trim may cut.
            barrier.wait();
            append(APPENDS - 1);
        });
        let rows = whole_rows(run.path());
        assert!(rows.len() >= MAX && rows.len() <= MAX + 1 + MAX / 10, "{}", rows.len());
        for t in 0..THREADS {
            let last = format!("{t}-{},", APPENDS - 1);
            assert!(rows.iter().any(|r| r.starts_with(&last)), "thread {t} lost its last row");
        }
    }

    #[test_id(ta5qpzi)]
    #[test]
    fn a_trim_replaces_the_history_so_a_reader_never_sees_it_half_written() {
        let _env = testkit::env(&[("SPIRA_COCKPIT_HISTORY_MAX", Some("100"))]);
        let run = testkit::TempDir::new("hist-trim-rename");
        let p = run.path().join("cockpit-history.csv");
        std::fs::write(&p, format!("{HIST_COLS}\n{}", "1,1,1,1,1,1\n".repeat(200))).unwrap();
        // Held open, as a reader would: its inode cannot be reused by the replacement.
        let reader = std::fs::File::open(&p).unwrap();
        append_history(run.path());
        assert_eq!(whole_rows(run.path()).len(), 100);
        assert_ne!(ino(&p), reader.metadata().unwrap().ino(), "the trim rewrote the file in place");
    }

    #[test_id(t17jtld)]
    #[test]
    fn nothing_is_written_when_the_history_lock_cannot_be_taken() {
        let run = testkit::TempDir::new("hist-nolock");
        std::fs::create_dir(run.path().join(HIST_LOCK)).unwrap();
        append_history(run.path());
        assert!(!run.path().join("cockpit-history.csv").exists());
    }

    // covers: UC-cockpit-observability-02
    #[test_id(tqyo8x0)]
    #[test]
    fn publish_merges_every_tier_into_the_snapshot_and_appends_history() {
        let _env = testkit::env_read();
        let dir = testkit::TempDir::new("cc-tiers");
        publish(dir.path(), Path::new(""), "cockpit-tier-60s", "SP_SLOTS_LIVE=2\nSP_AT=9\n").unwrap();
        let snap = publish(dir.path(), Path::new(""), "cockpit-tier-5s", "SP_AT=100\nSP_ROUND=it's\nSP_TOK_WIN=7\n").unwrap();
        let text = std::fs::read_to_string(&snap).unwrap();
        assert!(text.contains("SP_AT='100'\n") && !text.contains("SP_AT='9'"), "the first tier by name wins a shared key: {text}");
        assert!(text.contains("SP_SLOTS_LIVE='2'\n") && text.contains("SP_ROUND='it'\\''s'\n") && text.contains("SP_WRITER="), "{text}");
        assert!(text.contains("SP_COLLECTOR_REV="), "the collector revision is always stamped: {text}");
        let hist = std::fs::read_to_string(dir.path().join("cockpit-history.csv")).unwrap();
        assert_eq!(hist.lines().count(), 3, "{hist}");
        assert!(publish(dir.path(), Path::new(""), "../x", "").is_err());
    }

    /// A row is appended only for a change of its own columns: a derived value that moved is
    /// not one, or an idle box would write for as long as the value kept moving.
    #[test_id(tc9tk80)]
    #[test]
    fn a_publish_appends_a_history_row_only_when_one_of_the_rows_own_values_changed() {
        let _env = testkit::env_read();
        let run = testkit::TempDir::new("hist-own-values");
        let rows = || std::fs::read_to_string(run.path().join("cockpit-history.csv")).unwrap().lines().count() - 1;
        let publish = |kv: &str| publish(run.path(), Path::new(""), "60s", kv).unwrap();
        publish("SP_TOK_WIN=150\nSP_TOK_WINDOW_H=?\n");
        publish("SP_TOK_WIN=150\nSP_TOK_WINDOW_H=1800\n");
        assert_eq!(rows(), 1, "a key moved and no column of the row did");
        publish("SP_TOK_WIN=160\nSP_TOK_WINDOW_H=1800\n");
        assert_eq!(rows(), 2);
    }

    #[test_id(tnok430)]
    #[test]
    fn a_slots_row_is_appended_only_when_a_field_differs_from_the_last_one_appended() {
        let run = testkit::TempDir::new("slots-dedupe");
        let rows = || std::fs::read_to_string(tsd::family_path(run.path(), "slots")).unwrap().lines().count();
        let fields = "live=1\nceiling=4\nready=2\ncapacity_paused=0\n";
        slots_sample(run.path(), fields).unwrap();
        slots_sample(run.path(), fields).unwrap();
        assert_eq!(rows(), 1);
        for (n, changed) in ["live=2\nceiling=4\nready=2\ncapacity_paused=0\n", "live=2\nceiling=5\nready=2\ncapacity_paused=0\n", "live=2\nceiling=5\nready=3\ncapacity_paused=0\n", "live=2\nceiling=5\nready=3\ncapacity_paused=1\n"].iter().enumerate() {
            slots_sample(run.path(), changed).unwrap();
            assert_eq!(rows(), n + 2, "{changed}");
        }
        slots_sample(run.path(), fields).unwrap();
        assert_eq!(rows(), 6, "only the last row is remembered");
    }

    fn ino(p: &Path) -> u64 {
        std::fs::metadata(p).unwrap().ino()
    }

    #[test_id(tbrg734)]
    #[test]
    fn a_changed_inflight_segment_rewrites_each_status_once_and_an_unchanged_one_leaves_the_file_alone() {
        let dir = testkit::TempDir::new("tiers-status");
        let status = dir.path().join("rt");
        std::fs::create_dir_all(status_dir(&status)).unwrap();
        let file = status_dir(&status).join("s1.json");
        put_status(&file, &Status { inflight: "idle".into(), ..Default::default() });
        let first = ino(&file);

        publish(dir.path(), &status, "cockpit-tier-5s", "SP_INFLIGHT_SEG=2 in flight\n").unwrap();
        let second = ino(&file);
        assert_ne!(second, first, "a new segment replaces the file");
        assert_eq!(read_status(&file).unwrap().inflight, "2 in flight");

        let applied = std::fs::metadata(&file).unwrap().modified().unwrap();
        publish(dir.path(), &status, "cockpit-tier-5s", "SP_INFLIGHT_SEG=2 in flight\nSP_AT=9\n").unwrap();
        assert_eq!(ino(&file), second, "the same segment keeps the file");
        assert_eq!(std::fs::metadata(&file).unwrap().modified().unwrap(), applied, "and no age is kept up for the status line to read");
    }
}
