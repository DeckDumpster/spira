//! The running pass's live progress: said on every finished suite and at each phase change,
//! beside the round's event, on its retained `round/<repo>/<batch>` ([`spira_pub::round`]).

use spira_config::bounded::Counted as _;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

pub const UNIT_FILE: &str = "unit-progress";
pub const INTEGRATION_FILE: &str = "integration-progress";
pub const UNIT_BUILD_FILE: &str = "unit-build";
/// The bytes the unit build's logs hold, rewritten while it compiles.
pub const BUILD_LOG_FILE: &str = "unit-build-log-bytes";

/// Says one written progress body for the round `batch`.
pub type Say = Arc<dyn Fn(&str, &Value) + Send + Sync>;

/// A [`Say`] on the broker `make` names, connected at its first use. Progress is telemetry of
/// the pass: a refusal is logged and never fails it.
pub fn say_on(
    run_dir: PathBuf,
    make: impl Fn() -> Result<spira_pub::Publisher, spira_pub::PubError> + Send + Sync + 'static,
) -> Say {
    let publisher: OnceLock<Option<spira_pub::Publisher>> = OnceLock::new();
    Arc::new(move |batch, body| {
        let made = publisher.get_or_init(|| {
            make()
                .inspect(declare)
                .map_err(|e| eprintln!("round-vm run: no progress is published: {e}"))
                .ok()
        });
        if let Some(p) = made {
            if let Err(e) = spira_pub::round::say_progress(p, &run_dir, batch, body) {
                eprintln!("round-vm run: round {batch}'s progress was not published: {e}");
            }
        }
    })
}

/// What the pass's publisher says of the round topics it retains.
pub fn declare(publisher: &spira_pub::Publisher) {
    publisher.ended_values(spira_pub::Ended::Clears, &[spira_pub::round::FILTER]);
}

/// Seconds a phase may go without a change of phase or detail before it reports itself stalled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budgets {
    pub vm: u64,
    pub build: u64,
}

impl Budgets {
    fn of(&self, phase: &str) -> Option<u64> {
        match phase {
            "vm" => Some(self.vm),
            "build" => Some(self.build),
            _ => None,
        }
    }
}

type Counts = (usize, usize, Vec<String>);
type Said = Box<dyn Fn(&Value) + Send>;

/// A progress file's line, `k M [red names...]`. The VM rewrites it in place, so a read that
/// is empty or lacks its newline is torn and is not a reading; a count past its total is clamped.
fn counts_of(results_dir: &Path, file: &str) -> Option<Counts> {
    let t = fs::read_to_string(results_dir.join(file)).ok()?;
    if !t.ends_with('\n') {
        return None;
    }
    let mut w = t.split_whitespace();
    let (k, m): (usize, usize) = (w.next()?.parse().ok()?, w.next()?.parse().ok()?);
    Some((k.min(m), m, w.map(str::to_string).collect()))
}

/// The tests a progress file says have run.
pub fn tests_in(results_dir: &Path, file: &str) -> Option<u64> {
    counts_of(results_dir, file).map(|(k, _, _)| k as u64)
}

/// The step the VM script stamped last; a line with no newline is still being written.
fn step_of(results_dir: &Path) -> Option<String> {
    let t = fs::read_to_string(results_dir.join(crate::run::PHASE_TIMES)).ok()?;
    let (whole, _) = t.rsplit_once('\n')?;
    whole
        .lines()
        .last()?
        .split_whitespace()
        .next()
        .map(str::to_string)
}

pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct MarkTimes {
    pub started: u64,
    pub build_at: Option<u64>,
    pub suites_at: Option<u64>,
    pub ended: Option<u64>,
    pub lost: Option<String>,
}

/// The pass's phase clock, shared with whoever must still describe the pass after `Progress`
/// has been consumed by the VM run.
#[derive(Debug, Default, Clone)]
pub struct Marks(Arc<Mutex<MarkTimes>>);

impl Marks {
    pub fn get(&self) -> MarkTimes {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn with(&self, f: impl FnOnce(&mut MarkTimes)) {
        f(&mut self.0.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// The VM was lost under the pass (unreachable, or its ssh dropped); the first reason stands.
    pub fn lose(&self, why: &str) {
        self.with(|m| {
            m.lost.get_or_insert_with(|| why.to_string());
        });
    }

    /// (boot, build, suites) seconds; `wait` is the lease time already spent in the `vm` phase.
    pub fn phases(&self, wait: u64, now: u64) -> (u64, u64, u64) {
        let m = self.get();
        let end = m.ended.unwrap_or(now);
        let build_at = m.build_at.unwrap_or(end);
        let suites_at = m.suites_at.unwrap_or(end);
        (
            build_at.saturating_sub(m.started).saturating_sub(wait),
            suites_at.saturating_sub(build_at),
            end.saturating_sub(suites_at),
        )
    }
}

pub struct Progress {
    marks: Marks,
    round: String,
    pass: String,
    total: usize,
    cap: u64,
    baseline: HashSet<String>,
    build_started: u64,
    suites_started: Option<u64>,
    suites_reported: bool,
    unit_seen: Option<Counts>,
    integ_seen: Option<Counts>,
    unpublished: Option<String>,
    place: Option<&'static str>,
    placement: Option<Value>,
    recoverable: bool,
    last: Option<Value>,
    base: &'static str,
    detail: Option<String>,
    seen_detail: Option<String>,
    budgets: Budgets,
    clock: Box<dyn Fn() -> u64 + Send>,
    current: String,
    phase_started: u64,
    last_change: u64,
    phases: Vec<(String, u64)>,
    on_red: Option<Vec<String>>,
    notified: HashSet<String>,
    said: Option<Said>,
}

fn result_names(dir: &Path) -> Vec<(String, String)> {
    let Ok(rd) = fs::read_dir(dir) else {
        return vec![];
    };
    let mut v: Vec<(String, String)> = rd
        .flatten()
        .filter(|e| e.path().extension().map(|x| x == "result").unwrap_or(false))
        .map(|e| {
            let first = fs::read_to_string(e.path())
                .ok()
                .and_then(|t| t.split_whitespace().next().map(str::to_string))
                .unwrap_or_default();
            let name = e
                .path()
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default();
            (name, first)
        })
        .collect();
    v.sort();
    v
}

fn hook_failure(suite: &str, code: Option<i32>, stderr: &[u8]) -> Option<String> {
    if code == Some(0) {
        return None;
    }
    let rc = code.map_or("signal".to_string(), |c| c.to_string());
    Some(format!(
        "round-vm run: --on-red hook for {suite} exited rc={rc}: {}",
        String::from_utf8_lossy(stderr).trim()
    ))
}

fn total_done(fresh: &[(String, String)], total: usize) -> bool {
    total > 0 && fresh.len() >= total
}

impl Progress {
    /// Results already in `results_dir` belong to an earlier pass and are not counted.
    pub fn start(
        results_dir: &Path,
        round: &str,
        pass: &str,
        total: usize,
        cap: u64,
        budgets: Budgets,
    ) -> Progress {
        Self::start_with_clock(
            results_dir,
            round,
            pass,
            total,
            cap,
            budgets,
            Box::new(now_secs),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn start_with_clock(
        results_dir: &Path,
        round: &str,
        pass: &str,
        total: usize,
        cap: u64,
        budgets: Budgets,
        clock: Box<dyn Fn() -> u64 + Send>,
    ) -> Progress {
        let t0 = clock();
        for leftover in [UNIT_FILE, INTEGRATION_FILE, BUILD_LOG_FILE] {
            let _ = fs::remove_file(results_dir.join(leftover));
        }
        let marks = Marks::default();
        marks.with(|m| m.started = t0);
        let mut p = Progress {
            marks,
            round: round.to_string(),
            pass: pass.to_string(),
            total,
            cap,
            baseline: result_names(results_dir)
                .into_iter()
                .map(|(n, _)| n)
                .collect(),
            build_started: t0,
            suites_started: None,
            suites_reported: false,
            unit_seen: None,
            integ_seen: None,
            unpublished: None,
            place: None,
            placement: None,
            recoverable: false,
            last: None,
            base: "vm",
            detail: Some("leasing a VM".into()),
            seen_detail: None,
            budgets,
            clock,
            current: String::new(),
            phase_started: t0,
            last_change: t0,
            phases: Vec::new(),
            on_red: None,
            notified: HashSet::new(),
            said: None,
        };
        p.write(results_dir, None);
        p
    }

    pub fn total(&self) -> usize {
        self.total
    }

    pub fn marks(&self) -> Marks {
        self.marks.clone()
    }

    /// The pass is held by an executor under its identifier, so this process dying does not end it.
    pub fn recoverable(mut self, on: bool) -> Progress {
        self.recoverable = on;
        self
    }

    /// `argv` is run once per suite that goes red, with the suite's name appended; the pass
    /// does not wait for it.
    pub fn on_red(mut self, argv: Option<Vec<String>>) -> Progress {
        self.on_red = argv.filter(|a| !a.is_empty());
        self
    }

    /// `say` is handed the newest body, and each one made from now on.
    pub fn saying(mut self, say: impl Fn(&Value) + Send + 'static) -> Progress {
        if let Some(Ok(body)) = self.unpublished.as_deref().map(serde_json::from_str) {
            say(&body);
        }
        self.said = Some(Box::new(say));
        self
    }

    fn notify(&mut self, red: &[&str]) {
        let Some(argv) = &self.on_red else { return };
        for suite in red {
            if !self.notified.insert(suite.to_string()) {
                continue;
            }
            // batch-job: detached; the pass never waits on the hook
            match std::process::Command::new(&argv[0])
                .args(&argv[1..])
                .arg(suite)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .counted()
                .spawn()
            {
                Ok(child) => {
                    let suite = suite.to_string();
                    eprintln!("round-vm run: --on-red hook fired for {suite}");
                    std::thread::spawn(move || match child.wait_with_output() {
                        Ok(o) => match hook_failure(&suite, o.status.code(), &o.stderr) {
                            Some(line) => eprintln!("{line}"),
                            None => eprintln!(
                                "round-vm run: --on-red hook for {suite} done: {}",
                                String::from_utf8_lossy(&o.stdout).trim()
                            ),
                        },
                        Err(e) => eprintln!("round-vm run: --on-red hook for {suite} lost: {e}"),
                    });
                }
                Err(e) => eprintln!("round-vm run: --on-red hook for {suite}: {}: {e}", argv[0]),
            }
        }
    }

    /// Moves the pass into `phase` (`vm`, `build`, `salvage`), with its own clock.
    pub fn enter(&mut self, results_dir: &Path, phase: &'static str, detail: Option<String>) {
        self.base = phase;
        self.detail = detail;
        self.write(results_dir, None);
    }

    /// Where the pass's VM was leased; readers that must not wait on the local hypervisor key on it.
    pub fn place(&mut self, results_dir: &Path, place: &'static str) {
        self.place = Some(place);
        self.write(results_dir, None);
    }

    /// The placement decision and what the acquire came to, kept in the pass's own record.
    pub fn placement(&mut self, results_dir: &Path, record: Value) {
        self.placement = Some(record);
        self.write(results_dir, None);
    }

    /// Says what the current phase is doing; a changed detail counts as progress.
    pub fn detail(&mut self, results_dir: &Path, detail: String) {
        self.detail = Some(detail);
        self.write(results_dir, None);
    }

    pub fn tick(&mut self, results_dir: &Path) {
        self.write(results_dir, None);
    }

    fn write(&mut self, results_dir: &Path, verdict: Option<&str>) {
        let now = (self.clock)();
        let fresh: Vec<(String, String)> = result_names(results_dir)
            .into_iter()
            .filter(|(n, _)| !self.baseline.contains(n))
            .collect();
        let started = !fresh.is_empty() || crate::run::build_wall(results_dir).is_some();
        self.unit_seen = counts_of(results_dir, UNIT_FILE).or(self.unit_seen.take());
        self.integ_seen = counts_of(results_dir, INTEGRATION_FILE).or(self.integ_seen.take());
        let unit = self.unit_seen.clone();
        let phase = match self.base {
            "build" if started => "suites",
            "build" if unit.is_some() => "unit-tests",
            "build"
                if fs::read_to_string(results_dir.join(UNIT_BUILD_FILE))
                    .map(|t| t.trim() == "building")
                    .unwrap_or(false) =>
            {
                "unit-build"
            }
            b => b,
        };
        let phase = match &self.integ_seen {
            Some((k, m, _)) if phase == "suites" && k < m && total_done(&fresh, self.total) => {
                "unit-tests"
            }
            _ => phase,
        };
        if started
            && matches!(phase, "suites" | "unit-tests" | "salvage" | "done")
            && self.suites_started.is_none()
        {
            self.suites_started = Some(now);
        }
        self.marks.with(|m| {
            if phase != "vm" && m.build_at.is_none() {
                m.build_at = Some(now);
            }
            m.suites_at = m.suites_at.or(self.suites_started);
            if verdict.is_some() {
                m.ended = Some(now);
            }
        });
        let detail_changed = self.seen_detail != self.detail;
        self.seen_detail = self.detail.clone();
        if phase != self.current {
            self.current = phase.to_string();
            self.phase_started = now;
            self.last_change = now;
            self.phases.push((phase.to_string(), now));
        } else if detail_changed {
            self.last_change = now;
        }
        let detail = match self.budgets.of(phase) {
            Some(budget) if now.saturating_sub(self.last_change) >= budget => Some(format!(
                "stalled: no progress in {budget}s{}",
                self.detail
                    .as_deref()
                    .map(|d| format!(" (last: {d})"))
                    .unwrap_or_default()
            )),
            _ => self.detail.clone(),
        };
        let red: Vec<&str> = fresh
            .iter()
            .filter(|(_, v)| v == "red")
            .map(|(n, _)| n.as_str())
            .collect();
        let failed: Vec<&str> = fresh
            .iter()
            .filter(|(_, v)| matches!(v.as_str(), "red" | "timeout" | "fault"))
            .map(|(n, _)| n.as_str())
            .collect();
        self.notify(&failed);
        let counting = self.suites_started.is_some();
        let tests = match (&self.unit_seen, &self.integ_seen) {
            (Some((uk, um, ur)), Some((ik, im, ir))) => {
                let reds: Vec<&str> = ur
                    .iter()
                    .chain(ir)
                    .map(String::as_str)
                    .chain(red.iter().copied())
                    .collect();
                Some(
                    json!({"done": uk + ik + fresh.len(), "total": um + im + self.total, "red": reds}),
                )
            }
            _ => None,
        };
        let mut body = json!({
            "round": self.round,
            "pass": self.pass,
            "phase": phase,
            "step": step_of(results_dir),
            "build_log": fs::read_to_string(results_dir.join(BUILD_LOG_FILE))
                .ok()
                .and_then(|t| t.trim().parse::<u64>().ok()),
            "phase_started": self.phase_started,
            "detail": detail,
            "phases": self.phases.iter().map(|(p, t)| json!({"phase": p, "started": t})).collect::<Vec<_>>(),
            "verdict": verdict,
            "done": counting.then_some(fresh.len()),
            "total": counting.then_some(self.total),
            "red": red,
            "tests": tests,
            "unit": unit.map(|(k, m, r)| json!({"done": k, "total": m, "red": r})),
            "build_started": self.build_started,
            "suites_started": self.suites_started,
            "cap": self.cap,
            "pid": std::process::id(),
            "recoverable": self.recoverable,
            "place": self.place,
            "placement": self.placement,
        });
        if self.last.as_ref() == Some(&body) {
            return;
        }
        self.last = Some(body.clone());
        body["updated_at"] = json!(now);
        self.unpublished = Some(body.to_string());
        if let Some(say) = &self.said {
            say(&body);
        }
    }

    /// The newest body not yet handed out, for the batch row.
    pub fn take_publish(&mut self) -> Option<String> {
        self.unpublished.take()
    }

    /// True once, the first time the pass is seen past its build.
    pub fn take_suites_began(&mut self) -> bool {
        let began = self.suites_started.is_some() && !self.suites_reported;
        self.suites_reported |= began;
        began
    }

    /// Called after each streaming pull.
    pub fn update(&mut self, results_dir: &Path) {
        self.write(results_dir, None);
    }

    pub fn finish(&mut self, results_dir: &Path, rc: i32) {
        self.base = "done";
        self.detail = None;
        self.write(results_dir, Some(verdict_for(rc)));
    }
}

pub fn verdict_for(rc: i32) -> &'static str {
    match rc {
        0 => "green",
        1 => "red",
        _ => "fault",
    }
}

/// A [`Say`] whose round can still be ended when a signal cuts the run.
#[derive(Clone)]
pub struct Killable {
    say: Say,
    last: Arc<Mutex<Option<Value>>>,
}

impl Killable {
    pub fn new(say: Say) -> Killable {
        Killable {
            say,
            last: Arc::default(),
        }
    }

    /// The say for the pass: what it is handed is remembered and said.
    pub fn say(&self) -> Say {
        let Killable { say, last } = self.clone();
        Arc::new(move |batch, body| {
            *last.lock().unwrap_or_else(|e| e.into_inner()) = Some(body.clone());
            say(batch, body)
        })
    }

    /// Says the last body as `done` with verdict `killed`, unless nothing was said or it was done.
    pub fn kill(&self, batch: &str) {
        let last = self.last.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let Some(mut v) = last.filter(|v| v["phase"] != "done") else {
            return;
        };
        v["phase"] = json!("done");
        v["verdict"] = json!("killed");
        v["updated_at"] = json!(now_secs());
        self.say()(batch, &v);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    const BUDGETS: Budgets = Budgets {
        vm: 300,
        build: 600,
    };

    #[derive(Clone, Default)]
    struct Heard(Arc<Mutex<Vec<Value>>>);

    impl Heard {
        fn to(&self, p: Progress) -> Progress {
            let into = self.0.clone();
            p.saying(move |body| into.lock().unwrap().push(body.clone()))
        }

        fn last(&self) -> Value {
            self.0
                .lock()
                .unwrap()
                .last()
                .expect("a body was said")
                .clone()
        }
    }

    fn started(res: &Path, round: &str, pass: &str, total: usize, cap: u64) -> (Progress, Heard) {
        let heard = Heard::default();
        let p = heard.to(Progress::start(res, round, pass, total, cap, BUDGETS));
        (p, heard)
    }

    #[test_id(tfb2yoq)]
    #[test]
    fn the_progress_names_where_the_pass_was_leased_once_it_is() {
        let d = TempDir::new();
        let res = d.path().join("res");
        fs::create_dir_all(&res).unwrap();
        let (mut p, heard) = started(&res, "r1", "p1", 3, 777);
        assert!(heard.last()["place"].is_null());
        p.place(&res, "proxmox");
        assert_eq!(heard.last()["place"], "proxmox");
    }

    #[test_id(t9hlxk0)]
    #[test]
    fn the_progress_names_the_driver_process_so_a_watchdog_can_tell_it_is_gone() {
        let d = TempDir::new();
        let res = d.path().join("res");
        fs::create_dir_all(&res).unwrap();
        let (_p, heard) = started(&res, "r1", "p1", 3, 777);
        assert_eq!(heard.last()["pid"], std::process::id());
    }

    #[test_id(to1zjot)]
    #[test]
    fn a_pass_an_executor_holds_says_so_in_its_progress_so_a_watchdog_waits_for_it() {
        let d = TempDir::new();
        let res = d.path().join("res");
        fs::create_dir_all(&res).unwrap();
        let (mut p, heard) = started(&res, "r1", "p1", 3, 777);
        assert_eq!(heard.last()["recoverable"], false);
        p = p.recoverable(true);
        p.place(&res, "executor");
        assert_eq!(heard.last()["recoverable"], true);
    }

    #[test_id(t523so8)]
    #[test]
    fn the_progress_follows_the_pass_through_build_suites_and_done() {
        let d = TempDir::new();
        let res = d.path().join("res");
        fs::create_dir_all(&res).unwrap();
        fs::write(res.join("test-old.sh.result"), "red 1 5 - p e 1\n").unwrap();
        let (mut p, heard) = started(&res, "r1", "p1", 3, 777);
        assert_eq!(heard.last()["phase"], "vm");
        p.enter(&res, "build", None);
        let v = heard.last();
        assert_eq!(
            (
                v["phase"].as_str(),
                v["done"].as_u64(),
                v["total"].as_u64(),
                v["cap"].as_u64()
            ),
            (Some("build"), None, None, Some(777))
        );
        assert!(v["suites_started"].is_null() && v["verdict"].is_null());

        fs::write(res.join("runner.meta"), "build_wall_s=90\n").unwrap();
        p.update(&res);
        let v = heard.last();
        assert_eq!(v["phase"], "suites");
        assert!(v["suites_started"].as_u64().unwrap() > 0);
        assert_eq!(
            (v["done"].as_u64(), v["total"].as_u64()),
            (Some(0), Some(3))
        );

        fs::write(res.join("test-a.sh.result"), "ok 1 30 - p e 0\n").unwrap();
        fs::write(res.join("test-b.sh.result"), "red 1 12 fp p e 1\n").unwrap();
        p.update(&res);
        let v = heard.last();
        assert_eq!(
            (v["done"].as_u64(), v["red"].clone()),
            (Some(2), json!(["test-b.sh"])),
            "the earlier pass's red is not this pass's"
        );

        fs::write(res.join("test-c.sh.result"), "ok 1 3 - p e 0\n").unwrap();
        let mut p3 = heard.to(Progress::start(&res, "r1", "p1", 3, 777, BUDGETS));
        fs::write(res.join(UNIT_FILE), "1 4 alpha\n").unwrap();
        fs::write(res.join(INTEGRATION_FILE), "1 4 beta\n").unwrap();
        p3.enter(&res, "build", None);
        p3.baseline.clear();
        p3.update(&res);
        let v = heard.last();
        assert_eq!(
            v["phase"], "unit-tests",
            "suites all in, unit binaries still running"
        );
        assert_eq!(
            (
                v["unit"]["done"].as_u64(),
                v["unit"]["total"].as_u64(),
                v["unit"]["red"].clone()
            ),
            (Some(1), Some(4), json!(["alpha"]))
        );
        assert_eq!(
            (
                v["tests"]["done"].as_u64(),
                v["tests"]["total"].as_u64(),
                v["tests"]["red"].clone()
            ),
            (
                Some(6),
                Some(11),
                json!(["alpha", "beta", "test-b.sh", "test-old.sh"])
            ),
            "unit tests, integration binaries and suites in one count"
        );

        p.finish(&res, 1);
        let v = heard.last();
        assert_eq!(
            (v["phase"].as_str(), v["verdict"].as_str()),
            (Some("done"), Some("red"))
        );
        assert_eq!(heard.last()["round"], "r1");
    }

    #[test_id(tqrbm9a)]
    #[test]
    fn a_pass_first_seen_past_its_build_in_salvage_still_began_its_suites() {
        let d = TempDir::new();
        let res = d.path().join("res");
        fs::create_dir_all(&res).unwrap();
        let mut p = Progress::start(&res, "r1", "p1", 1, 777, BUDGETS);
        p.enter(&res, "build", None);
        assert!(!p.take_suites_began());
        fs::write(res.join("test-a.sh.result"), "ok 1 3 - p e 0\n").unwrap();
        p.enter(&res, "salvage", None);
        p.update(&res);
        assert!(p.take_suites_began());
        assert!(!p.take_suites_began());
    }

    #[cfg(feature = "integration")]
    #[test_id(tmvs53v)]
    #[test]
    fn an_update_and_a_phase_change_are_each_published_beside_the_rounds_event() {
        let broker = testkit::broker::Broker::up();
        let d = TempDir::new();
        let (run, res) = (d.path().join("run"), d.path().join("res"));
        fs::create_dir_all(&res).unwrap();
        spira_pub::round::keep(
            &run,
            &spira_pub::round::Kept {
                repo: "spira".into(),
                batch: "r-1".into(),
                event: json!({"kind": "open", "by": "t", "at": 5, "fields": []}),
            },
        )
        .unwrap();
        let mut sub = testkit::broker::Subscriber::to(broker.socket(), &["round/spira/r-1"]);
        let socket = broker.socket().to_path_buf();
        let say = say_on(run.clone(), move || {
            let clock = Arc::new(ports::VirtualClock::new(0));
            let mut options =
                spira_pub::Options::new(&socket, clock, Box::new(ports::SeededRng::new(1)));
            options.connect_deadline = std::time::Duration::from_secs(3600);
            let p = spira_pub::Publisher::with("round-vm", options)?;
            p.connect()?;
            Ok(p)
        });
        let mut next = || -> Value { serde_json::from_slice(&sub.recv().payload).unwrap() };

        let mut p = Progress::start(&res, "head", "tree", 2, 9, BUDGETS)
            .saying(move |body| say("r-1", body));
        let v = next();
        assert_eq!(
            (v["kind"].as_str(), v["progress"]["phase"].as_str()),
            (Some("open"), Some("vm"))
        );
        p.enter(&res, "build", None);
        assert_eq!(next()["progress"]["phase"], "build");
        fs::write(res.join("a.result"), "ok 1 3 - p e 0\n").unwrap();
        p.update(&res);
        let v = next();
        assert_eq!(
            (
                v["progress"]["phase"].as_str(),
                v["progress"]["done"].as_u64()
            ),
            (Some("suites"), Some(1))
        );
    }

    #[test_id(tfhu9j1)]
    #[test]
    fn a_failing_hook_is_reported_with_its_suite_and_rc() {
        assert_eq!(hook_failure("test-a.sh", Some(0), b""), None);
        let line = hook_failure("test-a.sh", Some(3), b"boom\n").unwrap();
        assert!(
            line.contains("test-a.sh") && line.contains("rc=3") && line.contains("boom"),
            "{line}"
        );
        assert!(hook_failure("test-a.sh", None, b"")
            .unwrap()
            .contains("rc=signal"));
    }

    #[test_id(trbz99i)]
    #[test]
    fn a_killed_run_is_left_done_with_its_verdict() {
        let d = TempDir::new();
        let res = d.path().join("res");
        fs::create_dir_all(&res).unwrap();
        let heard = Heard::default();
        let into = heard.0.clone();
        let killable = Killable::new(Arc::new(move |_, body| {
            into.lock().unwrap().push(body.clone())
        }));
        killable.kill("b");
        assert!(
            heard.0.lock().unwrap().is_empty(),
            "nothing said, nothing to end"
        );
        let say = killable.say();
        let _p = Progress::start(&res, "r", "p", 1, 9, BUDGETS).saying(move |body| say("b", body));
        assert_eq!(heard.last()["phase"], "vm", "seen not-done first");
        killable.kill("b");
        let v = heard.last();
        assert_eq!(
            (v["phase"].as_str(), v["verdict"].as_str()),
            (Some("done"), Some("killed"))
        );
        let said = heard.0.lock().unwrap().len();
        killable.kill("b");
        assert_eq!(
            heard.0.lock().unwrap().len(),
            said,
            "a done pass is not ended again"
        );
    }

    #[test_id(tlu3r0u)]
    #[test]
    fn verdicts_follow_the_exit_code() {
        assert_eq!(
            (
                verdict_for(0),
                verdict_for(1),
                verdict_for(2),
                verdict_for(4)
            ),
            ("green", "red", "fault", "fault")
        );
    }

    fn clocked(res: &Path) -> (Progress, Arc<std::sync::atomic::AtomicU64>, Heard) {
        let t = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(1000));
        let c = t.clone();
        let p = Progress::start_with_clock(
            res,
            "r",
            "p",
            2,
            9,
            BUDGETS,
            Box::new(move || c.load(std::sync::atomic::Ordering::SeqCst)),
        );
        let heard = Heard::default();
        (heard.to(p), t, heard)
    }

    fn at(t: &std::sync::atomic::AtomicU64, v: u64) {
        t.store(v, std::sync::atomic::Ordering::SeqCst);
    }

    #[test_id(t0j8w6h)]
    #[test]
    fn every_phase_of_a_pass_carries_its_own_start() {
        let d = TempDir::new();
        let res = d.path().join("res");
        fs::create_dir_all(&res).unwrap();
        let (mut p, t, heard) = clocked(&res);
        assert_eq!(
            (
                heard.last()["phase"].as_str(),
                heard.last()["phase_started"].as_u64()
            ),
            (Some("vm"), Some(1000))
        );
        at(&t, 1040);
        p.detail(&res, "provisioning VM 109".into());
        assert_eq!(heard.last()["detail"], "provisioning VM 109");
        assert_eq!(
            heard.last()["phase_started"],
            1000,
            "a detail is not a new phase"
        );
        at(&t, 1100);
        p.enter(&res, "build", None);
        assert_eq!(
            (
                heard.last()["phase"].as_str(),
                heard.last()["phase_started"].as_u64()
            ),
            (Some("build"), Some(1100))
        );
        fs::write(res.join(UNIT_BUILD_FILE), "building\n").unwrap();
        at(&t, 1200);
        p.update(&res);
        assert_eq!(
            (
                heard.last()["phase"].as_str(),
                heard.last()["phase_started"].as_u64()
            ),
            (Some("unit-build"), Some(1200))
        );
        assert_eq!(heard.last()["step"], Value::Null);
        fs::write(
            res.join(crate::run::PHASE_TIMES),
            "build 1 - -\nrelease 2 - -\nima",
        )
        .unwrap();
        p.update(&res);
        assert_eq!(
            heard.last()["step"],
            "release",
            "a half-written line is not read"
        );
        fs::write(res.join(UNIT_BUILD_FILE), "built\n").unwrap();
        fs::write(res.join("runner.meta"), "build_wall_s=9\n").unwrap();
        at(&t, 1300);
        p.update(&res);
        assert_eq!(
            (
                heard.last()["phase"].as_str(),
                heard.last()["phase_started"].as_u64()
            ),
            (Some("suites"), Some(1300))
        );
        fs::write(res.join(INTEGRATION_FILE), "1 4\n").unwrap();
        fs::write(res.join("test-a.sh.result"), "ok 1 3 - p e 0\n").unwrap();
        fs::write(res.join("test-b.sh.result"), "ok 1 3 - p e 0\n").unwrap();
        at(&t, 1400);
        p.update(&res);
        assert_eq!(
            (
                heard.last()["phase"].as_str(),
                heard.last()["phase_started"].as_u64()
            ),
            (Some("unit-tests"), Some(1400))
        );
        at(&t, 1500);
        p.enter(&res, "salvage", None);
        assert_eq!(
            (
                heard.last()["phase"].as_str(),
                heard.last()["phase_started"].as_u64()
            ),
            (Some("salvage"), Some(1500))
        );
        at(&t, 1600);
        p.finish(&res, 0);
        let v = heard.last();
        assert_eq!(
            (v["phase"].as_str(), v["phase_started"].as_u64()),
            (Some("done"), Some(1600))
        );
        let seq: Vec<(&str, u64)> = v["phases"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| (e["phase"].as_str().unwrap(), e["started"].as_u64().unwrap()))
            .collect();
        assert_eq!(
            seq,
            [
                ("vm", 1000),
                ("build", 1100),
                ("unit-build", 1200),
                ("suites", 1300),
                ("unit-tests", 1400),
                ("salvage", 1500),
                ("done", 1600)
            ]
        );
    }

    #[test_id(tc12c7x)]
    #[test]
    fn a_wedged_vm_phase_reports_stalled_when_its_budget_runs_out() {
        let d = TempDir::new();
        let res = d.path().join("res");
        fs::create_dir_all(&res).unwrap();
        let (mut p, t, heard) = clocked(&res);
        p.detail(&res, "provisioning VM 109".into());
        at(&t, 1299);
        p.tick(&res);
        assert_eq!(
            heard.last()["detail"],
            "provisioning VM 109",
            "inside its budget"
        );
        at(&t, 1300);
        p.tick(&res);
        let d = heard.last()["detail"].as_str().unwrap().to_string();
        assert_eq!(
            d,
            "stalled: no progress in 300s (last: provisioning VM 109)"
        );
        p.detail(&res, "VM 109 ready".into());
        assert_eq!(
            heard.last()["detail"],
            "VM 109 ready",
            "a new detail is progress"
        );
    }

    #[test_id(tk9y9su)]
    #[test]
    fn a_wedged_build_reports_stalled_on_its_own_budget() {
        let d = TempDir::new();
        let res = d.path().join("res");
        fs::create_dir_all(&res).unwrap();
        let (mut p, t, heard) = clocked(&res);
        p.enter(&res, "build", None);
        at(&t, 1599);
        p.tick(&res);
        assert!(heard.last()["detail"].is_null());
        at(&t, 1600);
        p.tick(&res);
        assert_eq!(heard.last()["detail"], "stalled: no progress in 600s");
    }

    #[test_id(tm8umhl)]
    #[test]
    fn no_suite_count_is_said_before_the_suites_phase() {
        let d = TempDir::new();
        let res = d.path().join("res");
        fs::create_dir_all(&res).unwrap();
        let (mut p, t, heard) = clocked(&res);
        let counts = |v: &Value| (v["done"].clone(), v["total"].clone());
        assert_eq!(counts(&heard.last()), (Value::Null, Value::Null), "leasing");
        at(&t, 1100);
        p.enter(&res, "build", None);
        assert_eq!(
            (heard.last()["phase"].as_str(), counts(&heard.last())),
            (Some("build"), (Value::Null, Value::Null))
        );
        fs::write(res.join(UNIT_BUILD_FILE), "building\n").unwrap();
        at(&t, 1200);
        p.update(&res);
        assert_eq!(
            (heard.last()["phase"].as_str(), counts(&heard.last())),
            (Some("unit-build"), (Value::Null, Value::Null))
        );
        fs::write(res.join("runner.meta"), "build_wall_s=9\n").unwrap();
        at(&t, 1300);
        p.update(&res);
        let v = heard.last();
        assert_eq!(
            (v["phase"].as_str(), v["done"].as_u64(), v["total"].as_u64()),
            (Some("suites"), Some(0), Some(2))
        );
        fs::write(res.join("test-a.sh.result"), "ok 1 3 - p e 0\n").unwrap();
        at(&t, 1310);
        p.update(&res);
        assert_eq!(heard.last()["done"], 1);
        let starts: Vec<u64> = heard.last()["phases"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["started"].as_u64().unwrap())
            .collect();
        assert_eq!(starts, [1000, 1100, 1200, 1300]);
    }

    #[test_id(tb4u2hc)]
    #[test]
    fn the_unit_tier_is_unit_tests_with_no_suite_count_and_the_tests_count_waits_for_both_files() {
        let d = TempDir::new();
        let res = d.path().join("res");
        fs::create_dir_all(&res).unwrap();
        let (mut p, t, heard) = clocked(&res);
        p.enter(&res, "build", None);
        fs::write(res.join(UNIT_FILE), "30 100\n").unwrap();
        at(&t, 5000);
        p.update(&res);
        let v = heard.last();
        assert_eq!(v["phase"], "unit-tests");
        assert!(
            v["suites_started"].is_null() && v["done"].is_null() && v["tests"].is_null(),
            "{v}"
        );
        assert!(
            v["detail"].is_null(),
            "a running unit tier is not a stalled build: {v}"
        );
        fs::write(res.join(INTEGRATION_FILE), "0 6\n").unwrap();
        p.update(&res);
        let v = heard.last();
        assert_eq!(
            (v["tests"]["done"].as_u64(), v["tests"]["total"].as_u64()),
            (Some(30), Some(108)),
            "{v}"
        );
        assert!(v["suites_started"].is_null());
    }

    #[test_id(t6w1ns8)]
    #[test]
    fn a_torn_progress_file_keeps_the_last_reading_and_earlier_passes_files_are_ignored() {
        let d = TempDir::new();
        let res = d.path().join("res");
        fs::create_dir_all(&res).unwrap();
        fs::write(res.join(UNIT_FILE), "99 99\n").unwrap();
        fs::write(res.join(INTEGRATION_FILE), "9 9\n").unwrap();
        let (mut p, _t, heard) = clocked(&res);
        assert!(
            heard.last()["tests"].is_null(),
            "leftovers are deleted at start"
        );
        fs::write(res.join(UNIT_FILE), "30 100\n").unwrap();
        fs::write(res.join(INTEGRATION_FILE), "1 6\n").unwrap();
        p.update(&res);
        assert_eq!(heard.last()["tests"]["done"], 31);
        for torn in ["", "31 1"] {
            fs::write(res.join(UNIT_FILE), torn).unwrap();
            p.update(&res);
            assert_eq!(heard.last()["tests"]["done"], 31, "{torn:?}");
        }
    }
}

#[cfg(test)]
mod declared {
    use super::*;

    #[test_id(tpw06mm)]
    #[test]
    fn the_round_vm_declares_rounds_cleared() {
        let publisher = spira_pub::Publisher::offline("round-vm").unwrap();
        declare(&publisher);
        assert_eq!(
            publisher.up_record()["ended"],
            serde_json::json!({"round/+/+": "clears"}),
        );
    }
}
