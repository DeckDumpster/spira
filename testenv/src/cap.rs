//! The wall-clock cap every testenv run carries, and the scope limit that backstops it.
//!
//! A run with `--deadline` is a gate tier and carries the larger of the gate cap and its own
//! deadline; any other run carries the suite cap. At the cap the run cancels itself (killing its containers through the same path a
//! signal takes) and finishes `FAULT reason=over-cap`, naming what was running. A run inside its
//! own scope ([`crate::scope`]) also keeps the scope's `RuntimeMaxSec` at its cap plus [`GRACE`]:
//! the run's clock stands still for the whole of every admission-slot or warm-cache wait
//! ([`hold`]), and the limit is `infinity` while one is in progress and moves at arming and at the
//! last release. The unit tier's compile is held the same way, and its hang guard trips the cap
//! through [`Handle::cut`] under its own reason.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// A gate run's own `--deadline` cuts its suites first; teardown gets this long past the cap.
pub const SETTLE: u64 = 30;
/// How long a run past its cap may take to exit before its scope stops it.
pub const GRACE: u64 = 60;
/// After tripping, how long the run gets to unwind before it is cut off from inside.
const UNWIND: Duration = Duration::from_secs(30);
/// How many cut units the report quotes; every parallel suite may be running at the cap.
const TAIL_UNITS: usize = 4;

/// Tripped caps not yet finished: a count, so one cap finishing cannot clear another's trip.
static TRIPPED: AtomicUsize = AtomicUsize::new(0);
static PHASE: Mutex<String> = Mutex::new(String::new());
static RUNNING: Mutex<Vec<Unit>> = Mutex::new(Vec::new());
static CONTAINERS: Mutex<Vec<String>> = Mutex::new(Vec::new());

#[cfg(test)]
thread_local! {
    pub static ONLY_MY_UNITS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
thread_local! {
    pub static OBSERVE_CAP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
thread_local! {
    /// A test's cap names, and so pins, only units logging under this: others run beside it.
    pub static PIN_UNDER: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

thread_local! {
    /// The clock of the cap armed on this thread, for [`hold`] to stop.
    static CURRENT: std::cell::RefCell<Option<Arc<Mutex<Clock>>>> = const { std::cell::RefCell::new(None) };
}

/// Whether a cap armed on this thread is counting time now.
#[cfg(test)]
pub fn armed_here() -> bool {
    CURRENT.with(|c| {
        c.borrow()
            .as_ref()
            .is_some_and(|k| k.lock().unwrap().counting())
    })
}

/// Ignores the per-thread opt-in: for a fake that stands in for a process outside the run.
#[cfg(test)]
pub fn tripped_anywhere() -> bool {
    TRIPPED.load(Ordering::SeqCst) > 0
}

#[cfg(not(test))]
pub fn tripped() -> bool {
    TRIPPED.load(Ordering::SeqCst) > 0
}

/// A thread with a cap of its own sees only that cap's trip: tests run beside one another.
#[cfg(test)]
pub fn tripped() -> bool {
    let own = CURRENT.with(|c| c.borrow().as_ref().map(|k| k.lock().unwrap().tripped));
    OBSERVE_CAP.with(|o| o.get()) && own.unwrap_or_else(tripped_anywhere)
}

/// The wall-clock cap a run carries, and where it came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cap {
    pub secs: u64,
    pub source: &'static str,
}

pub fn limit(suite_cap: u64, gate_cap: u64, deadline: Option<u64>) -> Cap {
    match deadline {
        Some(d) if d > gate_cap => Cap {
            secs: d + SETTLE,
            source: "--deadline plus settle",
        },
        Some(_) => Cap {
            secs: gate_cap + SETTLE,
            source: "gate cap plus settle",
        },
        None => Cap {
            secs: suite_cap,
            source: "suite cap",
        },
    }
}

pub fn deadline_of(argv: &[String]) -> Option<u64> {
    let mut it = argv.iter().skip(1).take_while(|a| *a != "--");
    while let Some(a) = it.next() {
        let v = if a == "--deadline" {
            it.next().map(String::as_str)
        } else {
            a.strip_prefix("--deadline=")
        };
        if let Some(v) = v {
            return v.parse().ok();
        }
    }
    None
}

pub fn phase(name: &str) {
    *PHASE.lock().unwrap() = name.to_string();
}

#[derive(Clone)]
struct Unit {
    id: u64,
    name: String,
    step: Option<String>,
    log: Option<PathBuf>,
    /// A cap's report names this unit, so its log must stay where it is.
    named: bool,
    #[cfg(test)]
    owner: std::thread::ThreadId,
}

fn units() -> Vec<Unit> {
    mine(RUNNING.lock().unwrap().clone())
}

/// The units a firing cap reports, marked as named in the same step.
fn cut_units(_pin_under: Option<&Path>) -> Vec<Unit> {
    let all = {
        let mut running = RUNNING.lock().unwrap();
        for u in running.iter_mut() {
            #[cfg(test)]
            if !_pin_under.is_some_and(|d| u.log.as_ref().is_some_and(|l| l.starts_with(d))) {
                continue;
            }
            u.named = true;
        }
        running.clone()
    };
    mine(all)
}

fn mine(all: Vec<Unit>) -> Vec<Unit> {
    // Tests run tiers in parallel in one process; an exact-text assertion must see only its own.
    #[cfg(test)]
    if ONLY_MY_UNITS.with(|o| o.get()) {
        return all
            .into_iter()
            .filter(|u| u.owner == std::thread::current().id())
            .collect();
    }
    all
}

/// Marks a tier or suite as running until the guard drops.
pub struct Running(u64);

pub fn running(unit: &str) -> Running {
    static IDS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let id = IDS.fetch_add(1, Ordering::Relaxed);
    RUNNING.lock().unwrap().push(Unit {
        id,
        name: unit.to_string(),
        step: None,
        log: None,
        named: false,
        #[cfg(test)]
        owner: std::thread::current().id(),
    });
    Running(id)
}

impl Running {
    pub fn step(&self, step: &str) {
        self.update(|u| u.step = Some(step.to_string()));
    }

    pub fn log(&self, path: &Path) {
        self.update(|u| u.log = Some(path.to_path_buf()));
    }

    fn update(&self, f: impl FnOnce(&mut Unit)) {
        if let Some(u) = RUNNING.lock().unwrap().iter_mut().find(|u| u.id == self.0) {
            f(u);
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        RUNNING.lock().unwrap().retain(|u| u.id != self.0);
    }
}

/// Removes `old` and points its unit at `new`, unless a cap's report has named the unit.
/// One step against [`cut_units`], so a report never names a removed file.
pub fn supersede_log(old: &Path, new: &Path) {
    let mut running = RUNNING.lock().unwrap();
    let logs_it = |u: &&mut Unit| u.log.as_deref() == Some(old);
    if running.iter_mut().filter(logs_it).any(|u| u.named) {
        return;
    }
    let _ = std::fs::remove_file(old);
    for u in running.iter_mut().filter(logs_it) {
        u.log = Some(new.to_path_buf());
    }
}

pub(crate) fn log_line(unit: &str, path: &Path) -> String {
    format!("  log ({unit}): {}", path.display())
}

/// The reason of a run cut at its cap.
pub const OVER_CAP: &str = "over-cap";

/// A cut run's whole explanation: nothing the run buffers or prints later survives `_exit`.
pub fn trip_report(what: &str, secs: u64, source: &str) -> Vec<String> {
    with_verdict(
        explain(&units(), over_cap_line(what, secs, source)),
        OVER_CAP,
    )
}

fn with_verdict(mut lines: Vec<String>, reason: &str) -> Vec<String> {
    lines.push(format!("VERDICT FAULT rc=2 ran=0 reason={reason}"));
    lines
}

fn explain(cut: &[Unit], headline: String) -> Vec<String> {
    let mut out = vec![headline];
    let mut held_back = Vec::new();
    for (i, (u, path)) in cut
        .iter()
        .filter_map(|u| Some((u, u.log.as_ref()?)))
        .enumerate()
    {
        out.push(log_line(&u.name, path));
        if i >= TAIL_UNITS {
            held_back.push(u.name.as_str());
            continue;
        }
        match std::fs::read(path) {
            Ok(bytes) => {
                out.push(format!("  last 60 lines ({}):", u.name));
                let tail = crate::foreign::tail(&String::from_utf8_lossy(&bytes), 60);
                out.extend(tail.lines().map(|l| format!("    {l}")));
            }
            Err(e) => out.push(format!("  log ({}) unreadable: {e}", u.name)),
        }
    }
    if !held_back.is_empty() {
        out.push(format!(
            "  last lines held back for {} more units (cap {TAIL_UNITS}): {}",
            held_back.len(),
            held_back.join(",")
        ));
    }
    out
}

/// Marks a container as this run's until the guard drops: the watchdog removes it before it
/// cuts the run off, because killing our podman clients leaves conmon and the container running.
pub struct Holding(String);

pub fn holding(container: &str) -> Holding {
    CONTAINERS.lock().unwrap().push(container.to_string());
    Holding(container.to_string())
}

impl Drop for Holding {
    fn drop(&mut self) {
        let mut c = CONTAINERS.lock().unwrap();
        if let Some(i) = c.iter().position(|n| *n == self.0) {
            c.remove(i);
        }
    }
}

fn remove_held(remove: &dyn Fn(&str)) {
    let held: Vec<String> = CONTAINERS.lock().unwrap().clone();
    for name in held {
        remove(&name);
    }
}

#[cfg(test)]
pub(crate) fn describe() -> String {
    describe_units(&units())
}

fn describe_units(cut: &[Unit]) -> String {
    let units: Vec<String> = cut
        .iter()
        .map(|u| match &u.step {
            Some(step) => format!("{} (in {step})", u.name),
            None => u.name.clone(),
        })
        .collect();
    if !units.is_empty() {
        return format!("tier/suite {}", units.join(","));
    }
    match PHASE.lock().unwrap().as_str() {
        "" => "setup".to_string(),
        p => format!("phase after {p}"),
    }
}

pub fn over_cap_line(what: &str, secs: u64, source: &str) -> String {
    format!("over-cap: {what} was still running at the {secs}s cap ({source})")
}

/// Read as the cap fired: an unwound run has dropped its guards by the time it reports.
pub struct Tripped {
    pub report: Vec<String>,
    pub reason: &'static str,
}

type Trip = Arc<Mutex<Option<Tripped>>>;

/// Wall time since arming, less every slot wait: the cap meters work, not queueing.
struct Clock {
    start: Instant,
    limit: Duration,
    held_since: Option<Instant>,
    /// Live [`Held`] guards: concurrent tiers wait at once and finish waiting in any order.
    holds: u32,
    excused: Duration,
    /// The part of `excused` that was compiling, not queueing.
    compiled: Duration,
    set_limit: Option<SetLimit>,
    moves: u64,
    applied: Arc<Mutex<u64>>,
    /// A cut asked for before the limit: its reason and the report's first line.
    cut: Option<(&'static str, String)>,
    #[cfg(test)]
    tripped: bool,
    /// Time a test has made pass without waiting: added to every reading of this clock.
    #[cfg(test)]
    skew: Duration,
}

type SetLimit = Arc<dyn Fn(Option<u64>) + Send + Sync>;

/// A limit move decided under the clock's lock and made outside it: a move older than one
/// already made is dropped, so the last decision stands.
struct Pending {
    set: SetLimit,
    applied: Arc<Mutex<u64>>,
    seq: u64,
    secs: Option<u64>,
}

impl Pending {
    fn apply(self) {
        let mut last = self.applied.lock().unwrap_or_else(|e| e.into_inner());
        if self.seq > *last {
            *last = self.seq;
            (self.set)(self.secs);
        }
    }
}

#[cfg(test)]
thread_local! {
    /// The next cap armed here sets its scope's limit through this instead of `systemctl`.
    pub static SET_LIMIT_STAND_IN: std::cell::RefCell<Option<SetLimit>> = const { std::cell::RefCell::new(None) };
}

/// How the cap armed on this thread moves its scope's limit; `None` outside a scope.
fn limit_setter() -> Option<SetLimit> {
    #[cfg(test)]
    if let Some(set) = SET_LIMIT_STAND_IN.with(|s| s.borrow_mut().take()) {
        return Some(set);
    }
    let unit = crate::scope::this_scope()?;
    Some(Arc::new(move |secs| crate::scope::set_limit(&unit, secs)))
}

impl Clock {
    fn since(&self, t: Instant) -> Duration {
        #[cfg(test)]
        return t.elapsed() + self.skew;
        #[cfg(not(test))]
        t.elapsed()
    }

    fn excused(&self) -> Duration {
        self.excused + self.held_since.map_or(Duration::ZERO, |t| self.since(t))
    }

    fn left(&self) -> Duration {
        self.limit.saturating_sub(self.counted())
    }

    /// The scope's limit as the clock now says it: `infinity` while held, else the time left.
    /// Applied with [`Pending::apply`] after the clock's lock is released.
    fn move_limit(&mut self) -> Option<Pending> {
        let set = self.set_limit.clone()?;
        self.moves += 1;
        let secs = self
            .held_since
            .is_none()
            .then(|| (crate::scope::elapsed() + self.left()).as_secs() + GRACE);
        Some(Pending {
            set,
            applied: self.applied.clone(),
            seq: self.moves,
            secs,
        })
    }

    fn waited(&self) -> Duration {
        self.excused().saturating_sub(self.compiled)
    }

    fn counted(&self) -> Duration {
        self.since(self.start).saturating_sub(self.excused())
    }

    #[cfg(test)]
    fn counting(&self) -> bool {
        self.held_since.is_none()
    }
}

/// Seconds left of the cap armed on this thread; `None` when nothing is armed.
pub fn remaining() -> Option<u64> {
    left().map(|d| d.as_secs())
}

pub(crate) fn left() -> Option<Duration> {
    let k = CURRENT.with(|c| c.borrow().clone())?;
    let k = k.lock().unwrap();
    Some(k.left())
}

/// The cap armed on a thread, for a thread it spawns to [`hold`].
#[derive(Clone)]
pub struct Handle(Option<Arc<Mutex<Clock>>>);

pub fn handle() -> Handle {
    Handle(CURRENT.with(|c| c.borrow().clone()))
}

impl Handle {
    pub fn adopt(self) {
        CURRENT.with(|c| *c.borrow_mut() = self.0);
    }

    /// Marks `held` of the time excused as compiling, so it is not reported as queueing.
    pub fn compiled_for(&self, held: Duration) {
        if let Some(k) = &self.0 {
            k.lock().unwrap().compiled += held;
        }
    }

    /// How long since `t` by this cap's clock.
    pub fn lapse(&self, t: Instant) -> Duration {
        match &self.0 {
            Some(k) => k.lock().unwrap().since(t),
            None => t.elapsed(),
        }
    }

    /// Makes `by` pass on this cap's clock without waiting.
    #[cfg(test)]
    pub fn advance(&self, by: Duration) {
        if let Some(k) = &self.0 {
            k.lock().unwrap().skew += by;
        }
    }

    /// Cuts the run now, held or not, as the cap itself would, but finishing `reason`.
    pub fn cut(&self, reason: &'static str, headline: String) {
        if let Some(k) = &self.0 {
            k.lock().unwrap().cut = Some((reason, headline));
        }
    }
}

/// While this lives the cap armed on this thread does not count.
pub struct Held(Option<Arc<Mutex<Clock>>>);

/// Stops the clock of the cap armed on this thread while the run waits for an admission slot
/// or a warm cache.
pub fn hold() -> Held {
    let clock = CURRENT.with(|c| c.borrow().clone());
    if let Some(k) = &clock {
        let mut k = k.lock().unwrap();
        k.holds += 1;
        let moved = (k.holds == 1).then(|| {
            k.held_since = Some(Instant::now());
            k.move_limit()
        });
        drop(k);
        if let Some(p) = moved.flatten() {
            p.apply();
        }
    }
    Held(clock)
}

impl Drop for Held {
    fn drop(&mut self) {
        if let Some(k) = &self.0 {
            let mut k = k.lock().unwrap();
            k.holds -= 1;
            let moved = (k.holds == 0)
                .then(|| k.held_since.take())
                .flatten()
                .map(|t| {
                    let held = k.since(t);
                    k.excused += held;
                    k.move_limit()
                });
            drop(k);
            if let Some(p) = moved.flatten() {
                p.apply();
            }
        }
    }
}

/// Given the trip's reason and the run's `(slot_wait, suite)` seconds at the cut.
type LastWord = Box<dyn FnOnce(&'static str, (u64, u64)) + Send>;
type LastWords = Arc<Mutex<Option<LastWord>>>;

/// How the watchdog cuts off a run that did not unwind.
struct CutOff {
    unwind: Duration,
    halt: Box<dyn FnOnce(&'static str) + Send>,
    exit: Box<dyn FnOnce() + Send>,
}

#[cfg(test)]
thread_local! {
    /// The next cap armed here cuts off as soon as it trips, and signals this instead of exiting.
    /// It halts nothing: the real halt would kill the test binary's other children.
    pub static CUT_OFF_STAND_IN: std::cell::RefCell<Option<std::sync::mpsc::Sender<()>>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
thread_local! {
    /// The next cap armed here ends its cut-off through this instead of `_exit`, with the real
    /// halt's containers and telemetry stubbed out.
    pub static CUT_OFF_EXIT_STAND_IN: std::cell::RefCell<Option<std::sync::mpsc::Sender<()>>> = const { std::cell::RefCell::new(None) };
}

fn cut_off_for_this_thread(set_limit: Option<SetLimit>) -> CutOff {
    #[cfg(test)]
    if let Some(done) = CUT_OFF_EXIT_STAND_IN.with(|c| c.borrow_mut().take()) {
        return cut_off(
            Duration::ZERO,
            set_limit,
            |_| {},
            || {},
            move || {
                let _ = done.send(());
            },
        );
    }
    #[cfg(test)]
    if let Some(cut) = CUT_OFF_STAND_IN.with(|c| c.borrow_mut().take()) {
        return CutOff {
            unwind: Duration::ZERO,
            halt: Box::new(|_| {}),
            exit: Box::new(move || {
                let _ = cut.send(());
            }),
        };
    }
    cut_off(
        UNWIND,
        set_limit,
        |n| match crate::worktree::scratch_root_declared().and_then(|scratch_root| {
            crate::runtime::select(Default::default(), Default::default(), scratch_root)
        }) {
            Ok(rt) => rt.purge(n),
            Err(e) => eprintln!("testenv: cannot purge {n}: {e}"),
        },
        || crate::telemetry::push_over_cap(&crate::telemetry::sink(), "self"),
        // SAFETY: a watchdog thread has no caller to return to; _exit skips atexit handlers, stdout is line-buffered and already flushed.
        || unsafe { libc::_exit(2) },
    )
}

/// Halting removes the containers the run holds; the exit leaves the scope one second to stop
/// whatever the run leaves behind.
fn cut_off(
    unwind: Duration,
    set_limit: Option<SetLimit>,
    remove: impl Fn(&str) + Send + 'static,
    over_cap: impl FnOnce() + Send + 'static,
    terminal: impl FnOnce() + Send + 'static,
) -> CutOff {
    CutOff {
        unwind,
        halt: Box::new(move |reason| {
            remove_held(&remove);
            if reason == OVER_CAP {
                over_cap();
            }
        }),
        exit: Box::new(move || {
            if let Some(set) = set_limit {
                set(Some(
                    (crate::scope::elapsed() + Duration::from_secs(1))
                        .as_secs()
                        .max(1),
                ));
            }
            terminal()
        }),
    }
}

pub struct Armed(Arc<AtomicBool>, Trip, Arc<Mutex<Clock>>, LastWords);

impl Armed {
    /// What the watchdog runs just before it cuts off a run that did not unwind: nothing after
    /// `run` happens then.
    pub fn on_cut_off(&self, f: impl FnOnce(&'static str, (u64, u64)) + Send + 'static) {
        *self.3.lock().unwrap() = Some(Box::new(f));
    }

    #[cfg(test)]
    pub fn is_held(&self) -> bool {
        self.2.lock().unwrap().holds > 0
    }

    /// Time spent held for admission slots so far.
    pub fn waited(&self) -> Duration {
        self.2.lock().unwrap().waited()
    }

    /// Stops the watchdog; what was running when the cap fired, if it did.
    pub fn finish(self) -> Option<Tripped> {
        self.0.store(true, Ordering::SeqCst);
        CURRENT.with(|c| c.borrow_mut().take());
        let trip = self.1.lock().unwrap().take();
        if trip.is_some() {
            TRIPPED.fetch_sub(1, Ordering::SeqCst);
        }
        trip
    }

    /// Waits for this cap's own trip.
    #[cfg(test)]
    pub(crate) fn await_trip(&self) {
        // clock-safe: waits for the watchdog's signal, this cap's filled trip slot
        while self.1.lock().unwrap().is_none() {
            std::thread::yield_now();
        }
    }
}

/// Arms the cap on this thread; [`hold`] stops its clock.
pub fn arm(cap: Cap) -> Armed {
    let limit = Duration::from_secs(cap.secs);
    let source = cap.source;
    let done = Arc::new(AtomicBool::new(false));
    let seen = done.clone();
    let trip: Trip = Arc::new(Mutex::new(None));
    let slot = trip.clone();
    let clock = Arc::new(Mutex::new(Clock {
        start: Instant::now(),
        limit,
        held_since: None,
        holds: 0,
        excused: Duration::ZERO,
        compiled: Duration::ZERO,
        set_limit: limit_setter(),
        moves: 0,
        applied: Arc::default(),
        cut: None,
        #[cfg(test)]
        tripped: false,
        #[cfg(test)]
        skew: Duration::ZERO,
    }));
    let shared = clock.clone();
    let last_words = LastWords::default();
    let said = last_words.clone();
    let moved = clock.lock().unwrap().move_limit();
    if let Some(p) = moved {
        p.apply();
    }
    CURRENT.with(|c| *c.borrow_mut() = Some(clock.clone()));
    #[cfg(test)]
    let pin_under = PIN_UNDER.with(|p| p.borrow().clone());
    #[cfg(not(test))]
    let pin_under: Option<PathBuf> = None;
    let cut_off = cut_off_for_this_thread(clock.lock().unwrap().set_limit.clone());
    std::thread::spawn(move || {
        let wait = |more: &dyn Fn() -> bool| {
            while more() {
                if seen.load(Ordering::SeqCst) {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            !seen.load(Ordering::SeqCst)
        };
        let running = || {
            let k = clock.lock().unwrap();
            k.cut.is_none() && k.counted() < limit
        };
        if !wait(&running) {
            return;
        }
        let asked = clock.lock().unwrap().cut.take();
        let cut = cut_units(pin_under.as_deref());
        let (reason, headline) = asked.unwrap_or_else(|| {
            (
                OVER_CAP,
                over_cap_line(&describe_units(&cut), limit.as_secs(), source),
            )
        });
        let report = explain(&cut, headline.clone());
        {
            // Under the slot's lock, so `finish` never takes a trip that is not yet counted.
            let mut slot = slot.lock().unwrap();
            TRIPPED.fetch_add(1, Ordering::SeqCst);
            #[cfg(test)]
            {
                clock.lock().unwrap().tripped = true;
            }
            *slot = Some(Tripped { report, reason });
        }
        // The unwind is timed on the wall clock: a hold taken after the trip must not delay it.
        let tripped = Instant::now();
        if wait(&|| tripped.elapsed() < cut_off.unwind) {
            // The units as cut, with their logs as they are now: a tier may since have dropped its guard.
            let report = with_verdict(explain(&cut, headline), reason);
            (cut_off.halt)(reason);
            for line in report {
                println!("{line}");
            }
            let timing = {
                let k = clock.lock().unwrap();
                let waited = k.waited().as_secs();
                (waited, k.since(k.start).as_secs().saturating_sub(waited))
            };
            let last = said.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(say) = last {
                say(reason, timing);
            }
            (cut_off.exit)();
        }
    });
    Armed(done, trip, shared, last_words)
}

pub(crate) fn argv_of(pid: u32) -> Option<Vec<String>> {
    let raw = spira_config::proc_table::cmdline(pid).ok()?;
    Some(argv_from(&raw))
}

fn argv_from(raw: &[u8]) -> Vec<String> {
    raw.split(|b| *b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(twzph60)]
    #[test]
    fn the_cut_off_removes_every_container_the_run_still_holds() {
        let removed = Mutex::new(Vec::new());
        let mine = |v: &Mutex<Vec<String>>| {
            v.lock()
                .unwrap()
                .iter()
                .filter(|n| n.starts_with("cap-held-"))
                .cloned()
                .collect::<Vec<_>>()
        };
        let a = holding("cap-held-a");
        {
            let _b = holding("cap-held-b");
            remove_held(&|n| removed.lock().unwrap().push(n.to_string()));
            assert_eq!(mine(&removed), ["cap-held-a", "cap-held-b"]);
        }
        removed.lock().unwrap().clear();
        drop(a);
        remove_held(&|n| removed.lock().unwrap().push(n.to_string()));
        assert!(
            mine(&removed).is_empty(),
            "a released container is not the cut-off's to remove"
        );
    }

    #[test_id(tgh822g)]
    #[test]
    fn a_trip_report_names_each_running_units_step_and_log() {
        ONLY_MY_UNITS.with(|o| o.set(true));
        let dir = testkit::TempDir::new("over-cap-trip");
        let log = dir.path().join("rust.log");
        let body: String = (1..100)
            .map(|n| format!("line {n}\n"))
            .chain(["==> CI passed in 450s.\n".to_string()])
            .collect();
        std::fs::write(&log, body).unwrap();
        let unit = running("rust");
        unit.step("warm-cache merge, container rc=0 after 530s");
        unit.log(&log);
        let got = trip_report(&describe(), 600, "suite cap");
        let mut want = vec![
            "over-cap: tier/suite rust (in warm-cache merge, container rc=0 after 530s) was still running at the 600s cap (suite cap)".to_string(),
            format!("  log (rust): {}", log.display()),
            "  last 60 lines (rust):".to_string(),
        ];
        want.extend((41..100).map(|n| format!("    line {n}")));
        want.push("    ==> CI passed in 450s.".into());
        want.push("VERDICT FAULT rc=2 ran=0 reason=over-cap".into());
        assert_eq!(got, want);
    }

    #[test_id(tld4p25)]
    #[test]
    fn a_trip_report_tails_only_the_oldest_units_and_names_the_rest() {
        ONLY_MY_UNITS.with(|o| o.set(true));
        let dir = testkit::TempDir::new("over-cap-bound");
        let body: String = (1..=100).map(|n| format!("line {n}\n")).collect();
        let names: Vec<String> = (1..=6).map(|n| format!("unit-{n}")).collect();
        let units: Vec<(Running, PathBuf)> = names
            .iter()
            .map(|name| {
                let log = dir.path().join(name);
                std::fs::write(&log, &body).unwrap();
                let unit = running(name);
                unit.log(&log);
                (unit, log)
            })
            .collect();
        let got = trip_report(&describe(), 600, "suite cap");
        assert_eq!(
            got.iter().filter(|l| l.starts_with("    line ")).count(),
            4 * 60
        );
        for (name, (_, log)) in names.iter().zip(&units) {
            assert!(got.contains(&log_line(name, log)), "{name}");
            assert!(got[0].contains(name.as_str()), "{name}");
        }
        assert!(got.contains(&"  last 60 lines (unit-4):".to_string()));
        assert_eq!(
            got[got.len() - 2],
            "  last lines held back for 2 more units (cap 4): unit-5,unit-6"
        );
    }

    #[test_id(tog5uqf)]
    #[test]
    fn a_log_is_either_named_by_the_cut_and_kept_or_removed_and_not_named() {
        ONLY_MY_UNITS.with(|o| o.set(true));
        let dir = testkit::TempDir::new("over-cap-pin");
        let (early, late) = (dir.path().join("early"), dir.path().join("late"));
        std::fs::write(&early, "x\n").unwrap();
        std::fs::write(&late, "x\n").unwrap();
        let (a, b) = (running("cap-early"), running("cap-late"));
        a.log(&early);
        b.log(&late);
        let out = |p: &Path| p.with_extension("out");
        supersede_log(&early, &out(&early));
        let cut = cut_units(Some(dir.path()));
        supersede_log(&late, &out(&late));
        assert!(!early.exists() && late.exists());
        let named: Vec<(&str, Option<&Path>)> = cut
            .iter()
            .map(|u| (u.name.as_str(), u.log.as_deref()))
            .collect();
        assert_eq!(
            named,
            [
                ("cap-early", Some(out(&early).as_path())),
                ("cap-late", Some(late.as_path()))
            ]
        );
    }

    #[test_id(thjs95r)]
    #[test]
    fn a_run_that_unwinds_still_has_the_log_of_a_unit_cut_by_the_cap() {
        let log = Path::new("cap-unwound.log");
        let unit = running("cap-unwound");
        unit.log(log);
        let armed = arm(Cap {
            secs: 0,
            source: "test",
        });
        armed.await_trip();
        drop(unit);
        let trip = armed.finish().expect("tripped");
        assert!(
            trip.report.contains(&log_line("cap-unwound", log)),
            "{:?}",
            trip.report
        );
    }

    #[test_id(tbg4q1f)]
    #[test]
    fn finishing_one_tripped_cap_leaves_another_tripped() {
        let trip = || {
            let armed = arm(Cap {
                secs: 0,
                source: "test",
            });
            armed.await_trip();
            armed
        };
        let (first, second) = (trip(), trip());
        first.finish().expect("tripped");
        assert!(tripped_anywhere());
        second.finish().expect("tripped");
    }

    #[test_id(tyzcyxi)]
    #[test]
    fn a_deadline_run_carries_the_gate_cap_and_any_other_the_suite_cap() {
        assert_eq!(
            limit(900, 300, None),
            Cap {
                secs: 900,
                source: "suite cap"
            }
        );
        assert_eq!(
            limit(900, 300, Some(120)),
            Cap {
                secs: 300 + SETTLE,
                source: "gate cap plus settle"
            }
        );
    }

    #[test_id(tk7dyn7)]
    #[test]
    fn an_explicit_deadline_above_the_gate_cap_governs() {
        assert_eq!(
            limit(900, 300, Some(600)),
            Cap {
                secs: 600 + SETTLE,
                source: "--deadline plus settle"
            }
        );
        assert_eq!(
            deadline_of(&["testenv".into(), "--deadline=600".into()]),
            Some(600)
        );
        assert_eq!(
            deadline_of(&[
                "testenv".into(),
                "--deadline".into(),
                "600".into(),
                "b".into()
            ]),
            Some(600)
        );
    }

    #[test_id(t5omk6h)]
    #[test]
    fn remaining_is_the_armed_cap_less_counted_time_and_a_hold_does_not_spend_it() {
        assert_eq!(remaining(), None);
        let armed = arm(Cap {
            secs: 600,
            source: "test",
        });
        assert!(
            matches!(remaining(), Some(s) if (599..=600).contains(&s)),
            "{:?}",
            remaining()
        );
        armed.finish();
        assert_eq!(remaining(), None);
        let ago = |s| Instant::now() - Duration::from_secs(s);
        let queued = Clock {
            start: ago(1_000),
            limit: Duration::from_secs(1_600),
            held_since: Some(ago(1_000)),
            holds: 1,
            excused: Duration::ZERO,
            compiled: Duration::ZERO,
            set_limit: None,
            moves: 0,
            applied: Arc::default(),
            cut: None,
            tripped: false,
            skew: Duration::ZERO,
        };
        assert!(
            (1_599..=1_600).contains(&queued.left().as_secs()),
            "{:?}",
            queued.left()
        );
    }

    #[test_id(trxaj4s)]
    #[test]
    fn a_hold_stops_the_clock_until_it_is_released() {
        let armed = arm(Cap {
            secs: 9_999,
            source: "test",
        });
        assert!(armed_here());
        let h = hold();
        assert!(!armed_here());
        drop(h);
        assert!(armed_here());
        armed.finish();
        assert!(!armed_here());
    }

    #[test_id(tgelvar)]
    #[test]
    fn a_run_admitted_after_a_slot_wait_longer_than_the_cap_gets_its_whole_cap() {
        let ago = |s| Instant::now() - Duration::from_secs(s);
        let admitted = Clock {
            start: ago(1_212 + 5),
            limit: Duration::ZERO,
            held_since: None,
            holds: 0,
            excused: Duration::from_secs(1_212),
            compiled: Duration::ZERO,
            set_limit: None,
            moves: 0,
            applied: Arc::default(),
            cut: None,
            tripped: false,
            skew: Duration::ZERO,
        };
        assert!(
            admitted.counted() < Duration::from_secs(10),
            "the wait is not the run's time"
        );
        let queued = Clock {
            start: ago(1_212),
            limit: Duration::ZERO,
            held_since: Some(ago(1_212)),
            holds: 1,
            excused: Duration::ZERO,
            compiled: Duration::ZERO,
            set_limit: None,
            moves: 0,
            applied: Arc::default(),
            cut: None,
            tripped: false,
            skew: Duration::ZERO,
        };
        assert!(queued.counted() < Duration::from_secs(10));
    }

    #[test_id(tp496tk)]
    #[test]
    fn the_clock_stays_stopped_until_the_last_of_overlapping_holds_ends() {
        let armed = arm(Cap {
            secs: 9_999,
            source: "test",
        });
        let (first, second) = (hold(), hold());
        drop(first);
        assert!(!armed_here(), "the second waiter still waits");
        drop(second);
        assert!(armed_here());
        armed.finish();
    }

    fn recorded() -> (Arc<Mutex<Vec<Option<u64>>>>, SetLimit) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let into = seen.clone();
        (seen, Arc::new(move |v| into.lock().unwrap().push(v)))
    }

    fn near(got: Option<u64>, want: u64) {
        assert!(
            got.is_some_and(|g| (want - 1..=want + 5).contains(&g)),
            "{got:?} is not within 1s below and 5s above {want}"
        );
    }

    #[test_id(t738sud)]
    #[test]
    fn the_scope_limit_follows_the_clock_through_arming_a_hold_and_its_release() {
        let (seen, set) = recorded();
        SET_LIMIT_STAND_IN.with(|s| *s.borrow_mut() = Some(set));
        let armed = arm(Cap {
            secs: 9_999,
            source: "test",
        });
        drop(hold());
        armed.finish();
        let got = seen.lock().unwrap().clone();
        assert_eq!(got.len(), 3, "{got:?}");
        near(got[0], 9_999 + GRACE);
        assert_eq!(got[1], None, "a wait in progress is never counted");
        near(got[2], 9_999 + GRACE);
    }

    #[test_id(t7lc7zd)]
    #[test]
    fn overlapping_holds_move_the_limit_once_each_way() {
        let (seen, set) = recorded();
        SET_LIMIT_STAND_IN.with(|s| *s.borrow_mut() = Some(set));
        let armed = arm(Cap {
            secs: 9_999,
            source: "test",
        });
        let (a, b) = (hold(), hold());
        drop(a);
        drop(b);
        armed.finish();
        assert_eq!(seen.lock().unwrap().len(), 3);
    }

    #[test_id(tmf4ixe)]
    #[test]
    fn a_run_outside_a_scope_sets_no_limit() {
        let _env = testkit::env(&[(crate::scope::IN_SCOPE_ENV, None)]);
        assert!(limit_setter().is_none());
        let armed = arm(Cap {
            secs: 9_999,
            source: "test",
        });
        drop(hold());
        armed.finish();
    }

    #[test_id(tk4ouyu)]
    #[cfg_attr(
        not(target_os = "linux"),
        ignore = "counts read calls, which only Linux reports for a thread"
    )]
    #[test]
    fn a_run_cut_off_at_its_cap_sets_one_second_more_and_reads_no_proc_before_it_exits() {
        let (seen, set) = recorded();
        let exited = Arc::new(AtomicBool::new(false));
        let done = exited.clone();
        let cut = cut_off(
            Duration::ZERO,
            Some(set),
            |_| {},
            || {},
            move || done.store(true, Ordering::SeqCst),
        );
        let before = ports::thread_read_calls().expect("thread io is readable");
        (cut.halt)(OVER_CAP);
        let after_halt = ports::thread_read_calls().expect("thread io is readable");
        (cut.exit)();
        let after_exit = ports::thread_read_calls().expect("thread io is readable");
        assert_eq!(
            after_halt,
            before + 1,
            "the halt read nothing but this sample"
        );
        assert_eq!(
            after_exit,
            after_halt + 1,
            "the exit read nothing but this sample"
        );
        let got = seen.lock().unwrap().clone();
        assert_eq!(got.len(), 1, "{got:?}");
        near(got[0], 1);
        assert!(exited.load(Ordering::SeqCst));
    }

    fn cut_off_run(secs: u64) {
        let (done, exited) = std::sync::mpsc::channel();
        CUT_OFF_EXIT_STAND_IN.with(|c| *c.borrow_mut() = Some(done));
        let armed = arm(Cap {
            secs,
            source: "test",
        });
        exited
            .recv_timeout(Duration::from_secs(30))
            .expect("the watchdog cut the run off");
        armed.finish();
    }

    #[test_id(txm5tzw)]
    #[test]
    fn a_run_past_its_cap_in_a_scope_sets_one_second_more_through_the_watchdogs_own_cut_off() {
        let (seen, set) = recorded();
        SET_LIMIT_STAND_IN.with(|s| *s.borrow_mut() = Some(set));
        cut_off_run(0);
        let got = seen.lock().unwrap().clone();
        assert_eq!(got.len(), 2, "arming, then the cut-off: {got:?}");
        near(got[0], GRACE);
        near(got[1], 1);
    }

    #[test_id(tljmc12)]
    #[test]
    fn a_run_past_its_cap_outside_a_scope_is_cut_off_and_sets_nothing() {
        let _env = testkit::env(&[(crate::scope::IN_SCOPE_ENV, None)]);
        cut_off_run(0);
        assert!(limit_setter().is_none());
    }
}
