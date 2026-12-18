//! The per-repo queue lock: `$SPIRA_QUEUE_DIR/<repo>/lock`, an exclusive non-blocking
//! flock — the same file and the same lock queue verdict, batch.sh and batcher-cut's
//! `try_lock` take, so every writer of a repo's queue state is serialised by one lock.
//!
//! Every hold a verb takes is recorded as it is taken and given back ([`take_holds`]), so the
//! binary pushes each verb's hold over OTLP and a test sees where each hold began and ended.
//! While a hold lasts, its beat also pushes [`TAKEN_AT`], so a long hold is seen before it ends.

use std::cell::RefCell;
use std::fs::{self, File, OpenOptions};
use std::os::unix::io::AsRawFd;
use std::path::Path;
use std::sync::{mpsc, Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use spira_otel::metrics::{MetricsSink, Series};

use crate::telemetry::TAKEN_AT;

pub struct Guard {
    f: File,
    recorded: bool,
    beat: Option<Beat>,
    hold: Option<Taken>,
}

/// A verb's hold of a repo's queue lock: taken, then given back after `held`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Hold {
    Taken {
        repo: String,
        verb: String,
    },
    Released {
        repo: String,
        verb: String,
        held: Duration,
    },
}

struct Taken {
    repo: String,
    verb: String,
    at: Instant,
}

thread_local! {
    /// The holds this thread's verbs took and gave back, in order, until [`take_holds`].
    static HOLDS: RefCell<Vec<Hold>> = const { RefCell::new(Vec::new()) };
}

/// Kept per thread: a verb takes and drops its guard on the thread it runs on, and `queue` runs
/// its verb on the main thread, which drains the record once the verb returns. A guard dropped
/// as its thread exits records nothing rather than panic in a drop.
fn note(h: Hold) {
    let _ = HOLDS.try_with(|v| v.borrow_mut().push(h));
}

/// Every queue-lock hold this thread's verbs took or gave back since the last call, in order.
pub fn take_holds() -> Vec<Hold> {
    HOLDS
        .try_with(|v| std::mem::take(&mut *v.borrow_mut()))
        .unwrap_or_default()
}

/// A recording holder touches `<lock>.beat` while it lives, so the reconciler tells a landing
/// that is still working from a holder that died with the lock held.
const BEAT_FILE: &str = "lock.beat";
const BEAT_EVERY: Duration = Duration::from_secs(20);

/// A moment of a beating hold, with the time it happened.
enum Tick {
    Taken(SystemTime),
    Beat(SystemTime),
    Released(SystemTime),
}

struct Beat {
    stop: mpsc::Sender<()>,
    thread: Option<std::thread::JoinHandle<()>>,
    path: std::path::PathBuf,
    released: Arc<Mutex<Option<SystemTime>>>,
}

fn touch(path: &Path) {
    if let Ok(f) = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(path)
    {
        let _ = f.set_modified(SystemTime::now());
    }
}

impl Beat {
    /// `on` runs on the beat's own thread, so nothing it waits on delays the holder.
    fn start(
        path: std::path::PathBuf,
        every: Duration,
        mut on: impl FnMut(Tick) + Send + 'static,
    ) -> Beat {
        let taken = SystemTime::now();
        touch(&path);
        let (stop, rx) = mpsc::channel::<()>();
        let released = Arc::new(Mutex::new(None));
        let (p, r) = (path.clone(), released.clone());
        let thread = std::thread::spawn(move || {
            let mut next = Instant::now() + every;
            on(Tick::Taken(taken));
            while let Err(mpsc::RecvTimeoutError::Timeout) =
                rx.recv_timeout(next.saturating_duration_since(Instant::now()))
            {
                // Touched and stamped under the lock the release takes, so neither follows it.
                let beat = {
                    let released = r.lock().unwrap_or_else(PoisonError::into_inner);
                    released.is_none().then(|| {
                        touch(&p);
                        SystemTime::now()
                    })
                };
                if let Some(at) = beat {
                    on(Tick::Beat(at));
                }
                next = (next + every).max(Instant::now());
            }
            let at = *r.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(at) = at {
                on(Tick::Released(at));
            }
        });
        Beat {
            stop,
            thread: Some(thread),
            path,
            released,
        }
    }
}

thread_local! {
    /// Beats of released holds that may still be pushing their 0.
    static RELEASING: RefCell<Vec<std::thread::JoinHandle<()>>> = const { RefCell::new(Vec::new()) };
}

/// Waits for this thread's released holds to finish pushing, so a process about to exit does
/// not lose a release. Each push has the sink's deadline.
pub fn settle() {
    let beats = RELEASING
        .try_with(|v| std::mem::take(&mut *v.borrow_mut()))
        .unwrap_or_default();
    for beat in beats {
        let _ = beat.join();
    }
}

impl Drop for Beat {
    /// Never waits on the beat's thread, which may be mid-push; [`settle`] does.
    fn drop(&mut self) {
        *self.released.lock().unwrap_or_else(PoisonError::into_inner) = Some(SystemTime::now());
        let _ = self.stop.send(());
        if let Some(t) = self.thread.take() {
            let _ = RELEASING.try_with(|v| {
                let mut v = v.borrow_mut();
                v.retain(|t| !t.is_finished());
                v.push(t);
            });
        }
        let _ = fs::remove_file(&self.path);
    }
}

/// Where a hold's pushes go and how often it beats.
#[derive(Clone)]
struct Reporting {
    sink: MetricsSink,
    every: Duration,
}

#[cfg(not(test))]
fn reporting() -> Reporting {
    Reporting {
        sink: crate::telemetry::sink(),
        every: BEAT_EVERY,
    }
}

#[cfg(test)]
thread_local! {
    static REPORTING: RefCell<Option<Reporting>> = const { RefCell::new(None) };
}

#[cfg(test)]
fn reporting() -> Reporting {
    REPORTING
        .with(|r| r.borrow().clone())
        .unwrap_or_else(|| Reporting {
            sink: MetricsSink::new(None, "queue", Duration::ZERO),
            every: BEAT_EVERY,
        })
}

/// The beat of a verb's hold, pushing the time it was taken, and 0 once it is given back.
fn hold_beat(path: std::path::PathBuf, repo: &str, verb: &str, to: Reporting) -> Beat {
    let labels = vec![
        ("repo".to_string(), repo.to_string()),
        ("verb".to_string(), verb.to_string()),
    ];
    let mut taken_at = 0.0;
    Beat::start(path, to.every, move |tick| {
        let (value, at) = match tick {
            Tick::Taken(at) => {
                taken_at = at
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs_f64();
                (taken_at, at)
            }
            Tick::Beat(at) => (taken_at, at),
            Tick::Released(at) => (0.0, at),
        };
        let _ = to.sink.try_push_series(&[Series {
            name: TAKEN_AT.into(),
            value,
            labels: labels.clone(),
            at,
        }]);
    })
}

impl Drop for Guard {
    /// Unlocks before the descriptor closes: flock belongs to the open file description, which
    /// a child forked by any thread shares until its exec, so closing alone can leave the lock
    /// held after its guard is gone. The unlock comes last: the beat is stopped and its file
    /// removed first, so the next holder's beat is never deleted by this guard's.
    fn drop(&mut self) {
        if self.recorded {
            let _ = self.f.set_len(0);
        }
        self.beat.take();
        if let Some(t) = self.hold.take() {
            note(Hold::Released {
                repo: t.repo,
                verb: t.verb,
                held: t.at.elapsed(),
            });
        }
        // SAFETY: flock on a descriptor we own; no memory is shared with the kernel call.
        unsafe { libc::flock(self.f.as_raw_fd(), libc::LOCK_UN) };
    }
}

pub enum Acquire {
    Held(Guard),
    /// Another process holds it.
    Busy,
    /// The lock file could not be opened.
    Unopenable,
}

/// The lock that serialises release activations of `repo`'s landings
/// (`<queue dir>/<repo>/lock.activate`), waited on without a bound: an activation is bounded
/// by its own timeouts, and it is held apart from the queue lock so a claim or a round verb never
/// waits behind one (over-broad-scopes #3, sp-ipwlic). `None` when the file cannot be opened.
pub fn activation_lock(queue_dir: &Path, repo: &str) -> Option<File> {
    let dir = queue_dir.join(repo);
    let _ = fs::create_dir_all(&dir);
    let f = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(dir.join("lock.activate"))
        .ok()?;
    // SAFETY: flock on a descriptor we own; no memory is shared with the kernel call.
    (unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX) } == 0).then_some(f)
}

/// [`activation_lock`] without the wait.
pub fn try_activation_lock(queue_dir: &Path, repo: &str) -> Acquire {
    try_lock_file(queue_dir, repo, "lock.activate", None)
}

pub fn try_lock(queue_dir: &Path, repo: &str) -> Acquire {
    try_lock_file(queue_dir, repo, "lock", None)
}

/// As `try_lock`, recording `pid=<pid> verb=<verb>` in the lock file for the life of the guard,
/// so a waiter that times out can name who it waited on.
pub fn try_lock_as(queue_dir: &Path, repo: &str, verb: &str) -> Acquire {
    try_lock_file(queue_dir, repo, "lock", Some(verb))
}

/// The holder record of a held lock; empty when the holder does not record one.
pub fn holder(queue_dir: &Path, repo: &str) -> String {
    fs::read_to_string(queue_dir.join(repo).join("lock"))
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

/// The per-batch certify lock (`<repo>/certify-<batch>.lock`), held for a whole `round certify`.
/// `Busy` carries the holder's record: another certify of the batch is running.
pub fn try_certify_lock(queue_dir: &Path, repo: &str, batch: &str) -> Acquire {
    try_lock_file(
        queue_dir,
        repo,
        &format!("certify-{batch}.lock"),
        Some("round certify"),
    )
}

/// The certify lock's holder record (`pid=<pid> verb=...`); empty when none is recorded.
pub fn certify_holder(queue_dir: &Path, repo: &str, batch: &str) -> String {
    fs::read_to_string(queue_dir.join(repo).join(format!("certify-{batch}.lock")))
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

/// Whether a process holds the batch's certify lock right now.
pub fn certify_held(queue_dir: &Path, repo: &str, batch: &str) -> bool {
    let path = queue_dir.join(repo).join(format!("certify-{batch}.lock"));
    let Ok(f) = OpenOptions::new().write(true).open(&path) else {
        return false;
    };
    // SAFETY: flock on a descriptor we own; no memory is shared with the kernel call.
    unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) != 0 }
}

/// Deletes the certify lock of a round that has ended. A lock another process holds is kept:
/// unlinking it would let a second certify take a fresh file beside the held one.
pub fn remove_certify_lock(queue_dir: &Path, repo: &str, batch: &str) -> bool {
    let path = queue_dir.join(repo).join(format!("certify-{batch}.lock"));
    let Ok(f) = OpenOptions::new().write(true).open(&path) else {
        return false;
    };
    let mine =
        certify_holder(queue_dir, repo, batch).starts_with(&format!("pid={} ", std::process::id()));
    // SAFETY: flock on a descriptor we own; no memory is shared with the kernel call.
    let free = unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0;
    (free || mine) && fs::remove_file(&path).is_ok()
}

/// The batch of every certify lock file `repo` has on disk, sorted.
pub fn certify_lock_batches(queue_dir: &Path, repo: &str) -> Vec<String> {
    let mut out: Vec<String> = fs::read_dir(queue_dir.join(repo))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            e.file_name()
                .to_str()?
                .strip_prefix("certify-")?
                .strip_suffix(".lock")
                .map(str::to_string)
        })
        .collect();
    out.sort();
    out
}

/// The step lock (`<repo>/step.lock`): one stepper per repository. Deliberately NOT the
/// queue lock — queue verdict and batch.sh take that one themselves inside a step.
pub fn try_step_lock(queue_dir: &Path, repo: &str) -> Acquire {
    try_lock_file(queue_dir, repo, "step.lock", Some("step"))
}

/// Held by a `round stage` for its whole run, so a second stage is refused while the first one's
/// gate runs without the queue lock.
pub fn try_stage_lock(queue_dir: &Path, repo: &str) -> Acquire {
    try_lock_file(queue_dir, repo, "stage.lock", None)
}

fn try_lock_file(queue_dir: &Path, repo: &str, file: &str, verb: Option<&str>) -> Acquire {
    let dir = queue_dir.join(repo);
    let _ = fs::create_dir_all(&dir);
    let f = match OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(dir.join(file))
    {
        Ok(f) => f,
        Err(_) => return Acquire::Unopenable,
    };
    // SAFETY: flock on a descriptor we own; no memory is shared with the kernel call.
    if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        let _ = f.set_len(0);
        if let Some(v) = verb {
            use std::io::Write;
            let _ = (&f).write_all(format!("pid={} verb={v}\n", std::process::id()).as_bytes());
        }
        let queue_lock = file == "lock" && verb.is_some();
        let beat = verb
            .filter(|_| queue_lock)
            .map(|v| hold_beat(dir.join(BEAT_FILE), repo, v, reporting()));
        let hold = verb.filter(|_| queue_lock).map(|v| {
            note(Hold::Taken {
                repo: repo.into(),
                verb: v.into(),
            });
            Taken {
                repo: repo.into(),
                verb: v.into(),
                at: Instant::now(),
            }
        });
        Acquire::Held(Guard {
            f,
            recorded: true,
            beat,
            hold,
        })
    } else {
        Acquire::Busy
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::tmpdir;
    use spira_otel::metrics::fixture;

    /// A forked child holds a copy of every descriptor until its exec closes it, and flock
    /// belongs to the open file description that copy shares: a duplicate stands in for one.
    #[test_id(t18fi98)]
    #[test]
    fn a_dropped_lock_is_free_while_a_forked_copy_of_its_descriptor_lives() {
        let d = tmpdir("lockfork");
        for take in [try_lock as fn(&Path, &str) -> Acquire, try_step_lock] {
            let Acquire::Held(g) = take(&d, "spira") else {
                panic!("not held")
            };
            // SAFETY: dup of a descriptor we own; closed below.
            let copy = unsafe { libc::dup(g.f.as_raw_fd()) };
            assert!(copy >= 0);
            drop(g);
            assert!(
                matches!(take(&d, "spira"), Acquire::Held(_)),
                "the copy kept the lock"
            );
            // SAFETY: closing the duplicate made above.
            unsafe { libc::close(copy) };
        }
    }

    #[test_id(t2ou1hf)]
    #[test]
    fn second_taker_is_refused_until_the_first_drops() {
        let d = tmpdir("lock");
        let a = try_lock(&d, "spira");
        assert!(matches!(a, Acquire::Held(_)));
        assert!(matches!(try_lock(&d, "spira"), Acquire::Busy));
        drop(a);
        assert!(matches!(try_lock(&d, "spira"), Acquire::Held(_)));
    }

    #[test_id(t9f5zxp)]
    #[test]
    fn a_verb_s_hold_of_the_queue_lock_is_recorded_taken_then_released_and_nothing_else_is() {
        let d = tmpdir("lockhold");
        take_holds();
        let g = try_lock_as(&d, "spira", "round open");
        assert!(matches!(
            try_lock_as(&d, "spira", "round abandon"),
            Acquire::Busy
        ));
        assert_eq!(
            take_holds(),
            [Hold::Taken {
                repo: "spira".into(),
                verb: "round open".into()
            }],
            "a refused taker records nothing"
        );
        drop(g);
        let got = take_holds();
        assert!(
            matches!(got.as_slice(), [Hold::Released { repo, verb, .. }] if repo == "spira" && verb == "round open"),
            "{got:?}"
        );
        drop(try_lock(&d, "spira"));
        drop(try_certify_lock(&d, "spira", "b1"));
        drop(try_step_lock(&d, "spira"));
        assert_eq!(
            take_holds(),
            [],
            "an unrecorded taker, the certify lock and the step lock are no verb's queue-lock hold"
        );
    }

    /// Reports this thread's holds to a fresh capture, beating every `every`.
    fn report_to(every: Duration) -> fixture::Capture {
        let cap = fixture::Capture::start();
        let sink = MetricsSink::new(Some(&cap.addr), "queue", Duration::from_secs(5));
        REPORTING.with(|r| *r.borrow_mut() = Some(Reporting { sink, every }));
        cap
    }

    fn taken_at(samples: Vec<fixture::Sample>) -> Vec<fixture::Sample> {
        samples.into_iter().filter(|s| s.name == TAKEN_AT).collect()
    }

    fn unix_secs() -> f64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs_f64()
    }

    #[test_id(tqoqxqd)]
    #[test]
    fn a_held_queue_lock_pushes_its_take_time_at_the_take_and_each_beat_then_0_on_release() {
        let d = tmpdir("locktaken");
        let cap = report_to(Duration::from_millis(20));
        let before = unix_secs();
        let g = try_lock_as(&d, "spira", "round open");
        let at_take = taken_at(cap.samples(1));
        let taken = at_take[0].value;
        assert!(before <= taken && taken <= unix_secs(), "{taken}");
        assert_eq!(
            (at_take[0].label("repo"), at_take[0].label("verb")),
            (Some("spira"), Some("round open"))
        );
        let beating = taken_at(cap.samples(2));
        assert!(beating.iter().all(|s| s.value == taken), "{beating:?}");
        drop(g);
        settle();
        let all = taken_at(cap.samples(0));
        assert_eq!(all.last().map(|s| s.value), Some(0.0), "{all:?}");
    }

    #[test_id(tt0xghw)]
    #[test]
    fn a_queue_run_returns_only_once_its_released_hold_has_pushed() {
        let d = tmpdir("locksettle");
        let cap = report_to(Duration::from_secs(3600));
        let off = MetricsSink::new(None, "queue", Duration::ZERO);
        crate::telemetry::run(&off, Some("submit"), || {
            drop(try_lock_as(&d, "spira", "submit"));
            0
        });
        assert!(RELEASING.with(|v| v.borrow().is_empty()));
        let all = taken_at(cap.samples(0));
        assert_eq!(all.last().map(|s| s.value), Some(0.0), "{all:?}");
    }

    #[test_id(tiov70p)]
    #[test]
    fn a_take_that_records_no_hold_pushes_no_take_time() {
        let d = tmpdir("lockunrecorded");
        let cap = report_to(Duration::from_millis(20));
        drop(try_lock(&d, "spira"));
        drop(try_certify_lock(&d, "spira", "b1"));
        drop(try_step_lock(&d, "spira"));
        drop(try_stage_lock(&d, "spira"));
        settle();
        assert!(taken_at(cap.samples(0)).is_empty());
        drop(try_lock_as(&d, "spira", "round open"));
        settle();
        assert!(!taken_at(cap.samples(0)).is_empty(), "positive control");
    }

    #[test_id(tuf0c4l)]
    #[test]
    fn the_step_lock_records_its_holder_with_verb_step() {
        let d = tmpdir("steprec");
        let g = try_step_lock(&d, "spira");
        assert!(matches!(g, Acquire::Held(_)));
        let rec = fs::read_to_string(d.join("spira").join("step.lock")).unwrap();
        assert_eq!(rec.trim(), format!("pid={} verb=step", std::process::id()));
    }

    #[test_id(to1k34r)]
    #[test]
    fn a_recording_queue_lock_holder_beats_until_it_drops() {
        let d = tmpdir("lockbeat");
        let a = try_lock_as(&d, "spira", "land-local");
        assert!(d.join("spira").join(BEAT_FILE).is_file());
        drop(a);
        assert!(!d.join("spira").join(BEAT_FILE).exists());
        let (tx, ticked) = std::sync::mpsc::channel::<()>();
        let b = Beat::start(d.join("beat"), Duration::from_millis(20), move |tick| {
            if matches!(tick, Tick::Beat(_)) {
                let _ = tx.send(());
            }
        });
        let t0 = fs::metadata(d.join("beat")).unwrap().modified().unwrap();
        ticked.recv().unwrap();
        assert!(fs::metadata(d.join("beat")).unwrap().modified().unwrap() >= t0);
        drop(b);
    }

    #[test_id(teu9tuh)]
    #[test]
    fn a_recorded_holder_is_named_while_held_and_cleared_on_drop() {
        let d = tmpdir("lockholder");
        let a = try_lock_as(&d, "spira", "round certify");
        assert!(matches!(a, Acquire::Held(_)));
        assert_eq!(
            holder(&d, "spira"),
            format!("pid={} verb=round certify", std::process::id())
        );
        drop(a);
        assert_eq!(holder(&d, "spira"), "");
        let b = try_lock(&d, "spira");
        assert_eq!(
            holder(&d, "spira"),
            "",
            "an unrecording taker leaves no stale record"
        );
        drop(b);
    }

    #[test_id(t15rlf6)]
    #[test]
    fn a_batch_certify_lock_is_per_batch_and_names_its_holder() {
        let d = tmpdir("certlock");
        let a = try_certify_lock(&d, "spira", "r-1");
        assert!(matches!(a, Acquire::Held(_)));
        assert!(matches!(
            try_certify_lock(&d, "spira", "r-1"),
            Acquire::Busy
        ));
        assert!(
            certify_holder(&d, "spira", "r-1").starts_with(&format!("pid={}", std::process::id()))
        );
        assert!(matches!(
            try_certify_lock(&d, "spira", "r-2"),
            Acquire::Held(_)
        ));
        assert!(matches!(try_lock(&d, "spira"), Acquire::Held(_)));
        drop(a);
        assert!(matches!(
            try_certify_lock(&d, "spira", "r-1"),
            Acquire::Held(_)
        ));
    }

    #[test_id(t3lnw9w)]
    #[test]
    fn an_ended_rounds_certify_lock_is_removed_unless_another_process_holds_it() {
        let d = tmpdir("certrm");
        drop(try_certify_lock(&d, "spira", "r-1"));
        let held = try_certify_lock(&d, "spira", "r-2");
        let ours = try_certify_lock(&d, "spira", "r-3");
        fs::write(
            d.join("spira/certify-r-2.lock"),
            "pid=1 verb=round certify\n",
        )
        .unwrap();
        assert_eq!(certify_lock_batches(&d, "spira"), ["r-1", "r-2", "r-3"]);
        assert!(remove_certify_lock(&d, "spira", "r-1"), "a free lock goes");
        assert!(
            !remove_certify_lock(&d, "spira", "r-2"),
            "another holder's lock stays"
        );
        assert!(
            remove_certify_lock(&d, "spira", "r-3"),
            "this process's own certify ended the round"
        );
        assert!(
            !remove_certify_lock(&d, "spira", "r-9"),
            "no file, nothing removed"
        );
        assert_eq!(certify_lock_batches(&d, "spira"), ["r-2"]);
        drop((held, ours));
    }

    #[test_id(t8c0pu3)]
    #[test]
    fn the_step_lock_is_a_different_file_from_the_queue_lock() {
        let d = tmpdir("steplock");
        let s = try_step_lock(&d, "spira");
        assert!(matches!(s, Acquire::Held(_)));
        // a step holding its lock never blocks the queue lock queue verdict/batch.sh take
        assert!(matches!(try_lock(&d, "spira"), Acquire::Held(_)));
        assert!(matches!(try_step_lock(&d, "spira"), Acquire::Busy));
        assert!(matches!(try_step_lock(&d, "other"), Acquire::Held(_)));
        drop(s);
        assert!(matches!(try_step_lock(&d, "spira"), Acquire::Held(_)));
        assert!(d.join("spira/step.lock").is_file());
    }
}
