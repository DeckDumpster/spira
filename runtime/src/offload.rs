//! Every blocking call the loop would make goes through here: a fixed set of worker threads
//! behind a fixed-depth queue. A full queue refuses the submission; it never blocks the
//! caller and never grows a thread.

use std::any::Any;
use std::collections::BTreeMap;
use std::future::Future;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, sync_channel, Receiver, SyncSender, TrySendError};

use ports::{Clock, SimFs, VirtualClock};
use std::sync::{Arc, Mutex, OnceLock};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use tokio::sync::{oneshot, Notify, OwnedSemaphorePermit};

pub const WORKERS: usize = 8;
pub const QUEUE_DEPTH: usize = 32;

/// A submission the queue refused. The work was not started and nothing was written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Spill {
    pub what: &'static str,
    pub depth: usize,
    pub cap: usize,
}

impl std::fmt::Display for Spill {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "offload queue full for {}: {} of {}",
            self.what, self.depth, self.cap
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OffloadError {
    pub what: &'static str,
    pub why: String,
}

impl std::fmt::Display for OffloadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.what, self.why)
    }
}

impl std::error::Error for OffloadError {}

/// The result of work on the pool. Dropping it does not stop the work.
pub struct Offloaded<T> {
    what: &'static str,
    rx: oneshot::Receiver<std::result::Result<T, String>>,
}

impl<T> Offloaded<T> {
    /// The result if it has been delivered, without waiting; a simulation reads it this way.
    pub fn try_take(&mut self) -> Option<std::result::Result<T, OffloadError>> {
        let what = self.what;
        match self.rx.try_recv() {
            Ok(Ok(v)) => Some(Ok(v)),
            Ok(Err(why)) => Some(Err(OffloadError { what, why })),
            Err(oneshot::error::TryRecvError::Empty) => None,
            Err(oneshot::error::TryRecvError::Closed) => Some(Err(OffloadError {
                what,
                why: "cancelled before it ran".into(),
            })),
        }
    }
}

impl<T> Future for Offloaded<T> {
    type Output = std::result::Result<T, OffloadError>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let what = self.what;
        Pin::new(&mut self.rx).poll(cx).map(|r| match r {
            Ok(Ok(v)) => Ok(v),
            Ok(Err(why)) => Err(OffloadError { what, why }),
            Err(_) => Err(OffloadError {
                what,
                why: "cancelled before it ran".into(),
            }),
        })
    }
}

/// Work handed to a `Jobs`: `run` does the work and returns what completes it, which delivers
/// the result and releases the permit. Threads complete a job the moment it has run; a
/// simulation completes it later.
pub type Run = Box<dyn FnOnce() -> Box<dyn FnOnce() + Send> + Send>;

/// Where the pool's work runs.
pub trait Jobs: Send + Sync {
    /// `Err(depth)` where the work was refused: the queue was full, or nothing is left to run it.
    fn submit(&self, what: &'static str, run: Run) -> std::result::Result<(), usize>;
    fn cap(&self) -> usize;
    /// Woken when a queued job is taken, and when the last thing that could take one is gone.
    fn room(&self) -> &Notify;
    /// Nothing is left to run a job, so a refusal will not be followed by room.
    fn closed(&self) -> bool {
        false
    }
}

/// Counts a worker as alive until it exits, by return or by panic.
struct Alive(Arc<AtomicUsize>, Arc<Notify>);

impl Drop for Alive {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
        self.1.notify_waiters();
    }
}

/// Worker threads behind a fixed-depth queue.
pub struct ThreadJobs {
    tx: SyncSender<Run>,
    queued: Arc<AtomicUsize>,
    alive: Arc<AtomicUsize>,
    room: Arc<Notify>,
    cap: usize,
    /// Each worker's kernel thread id, by worker index.
    #[cfg(test)]
    tids: Vec<Option<u32>>,
}

/// The calling thread's kernel id, from the `<pid>/task/<tid>` that `thread-self` links to.
pub(crate) fn own_tid() -> Option<u32> {
    let link =
        std::fs::read_link(std::path::Path::new(system_paths::PROC).join("thread-self")).ok()?;
    link.file_name()?.to_str()?.parse().ok()
}

impl ThreadJobs {
    pub fn new(workers: usize, cap: usize) -> ThreadJobs {
        let (tx, rx) = sync_channel::<Run>(cap);
        let rx: Arc<Mutex<Receiver<Run>>> = Arc::new(Mutex::new(rx));
        let queued = Arc::new(AtomicUsize::new(0));
        let room = Arc::new(Notify::new());
        // std names a thread from inside it, so a spawned worker is not yet a named one.
        let (started, running) = channel::<(usize, Option<u32>)>();
        let workers = workers.max(1);
        let alive = Arc::new(AtomicUsize::new(workers));
        for i in 0..workers {
            let (rx, queued, started) = (rx.clone(), queued.clone(), started.clone());
            let (alive, room) = (alive.clone(), room.clone());
            std::thread::Builder::new()
                .name(format!("offload-{i}"))
                .spawn(move || {
                    let _alive = Alive(alive, room.clone());
                    let _ = started.send((i, own_tid()));
                    // A kept sender would make `new` wait for ever on a sibling that died unsent.
                    drop(started);
                    loop {
                        let job = rx.lock().unwrap_or_else(|e| e.into_inner()).recv();
                        let Ok(job) = job else { return };
                        queued.fetch_sub(1, Ordering::SeqCst);
                        room.notify_waiters();
                        job()();
                    }
                })
                .expect("an offload worker thread starts");
        }
        drop(started);
        let mut tids = vec![None; workers];
        for _ in 0..workers {
            let (i, tid) = running.recv().expect("an offload worker thread starts");
            tids[i] = tid;
        }
        ThreadJobs {
            tx,
            queued,
            alive,
            room,
            cap,
            #[cfg(test)]
            tids,
        }
    }
}

impl Jobs for ThreadJobs {
    fn submit(&self, _what: &'static str, run: Run) -> std::result::Result<(), usize> {
        let depth = self.queued.fetch_add(1, Ordering::SeqCst);
        match self.tx.try_send(run) {
            Ok(()) => Ok(()),
            Err(e) => {
                self.queued.fetch_sub(1, Ordering::SeqCst);
                Err(if matches!(e, TrySendError::Disconnected(_)) {
                    self.cap
                } else {
                    depth.min(self.cap)
                })
            }
        }
    }

    fn cap(&self) -> usize {
        self.cap
    }

    fn room(&self) -> &Notify {
        &self.room
    }

    fn closed(&self) -> bool {
        self.alive.load(Ordering::SeqCst) == 0
    }
}

struct Due {
    at: u64,
    seq: u64,
    what: &'static str,
    complete: Box<dyn FnOnce() + Send>,
}

/// Jobs for a simulation. A job runs on `submit`, so its `SimFs` calls happen in submission
/// order; what it cost them, in virtual milliseconds, is when it completes. `run_next` moves the
/// clock to the earliest completion and delivers it.
pub struct SimJobs {
    clock: VirtualClock,
    fs: Arc<SimFs>,
    cap: usize,
    due: Mutex<Vec<Due>>,
    seq: AtomicU64,
    room: Notify,
}

impl SimJobs {
    pub fn new(clock: VirtualClock, fs: Arc<SimFs>, cap: usize) -> Arc<SimJobs> {
        Arc::new(SimJobs {
            clock,
            fs,
            cap,
            due: Mutex::new(Vec::new()),
            seq: AtomicU64::new(0),
            room: Notify::new(),
        })
    }

    pub fn pending(&self) -> usize {
        self.due.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    /// Completes the job due first, ties in submission order; its name and completion time.
    pub fn run_next(&self) -> Option<(&'static str, u64)> {
        let next = {
            let mut due = self.due.lock().unwrap_or_else(|e| e.into_inner());
            let i = (0..due.len()).min_by_key(|&i| (due[i].at, due[i].seq))?;
            due.remove(i)
        };
        self.clock.advance_to(next.at);
        (next.complete)();
        self.room.notify_waiters();
        Some((next.what, next.at))
    }

    pub fn run_all(&self) -> Vec<&'static str> {
        std::iter::from_fn(|| self.run_next().map(|(what, _)| what)).collect()
    }
}

impl Jobs for SimJobs {
    fn submit(&self, what: &'static str, run: Run) -> std::result::Result<(), usize> {
        let depth = self.pending();
        if depth >= self.cap {
            return Err(depth);
        }
        let (start, before) = (self.clock.now_ms(), self.fs.accrued_ms());
        let complete = run();
        let cost = self.fs.accrued_ms() - before;
        let seq = self.seq.fetch_add(1, Ordering::SeqCst);
        self.due
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(Due {
                at: start + cost,
                seq,
                what,
                complete,
            });
        Ok(())
    }

    fn cap(&self) -> usize {
        self.cap
    }

    fn room(&self) -> &Notify {
        &self.room
    }
}

pub struct Pool {
    jobs: Arc<dyn Jobs>,
}

static SPILLED: Mutex<BTreeMap<&'static str, u64>> = Mutex::new(BTreeMap::new());

/// Submissions refused for `what` since this process started.
pub fn spilled_total(what: &str) -> u64 {
    SPILLED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(what)
        .copied()
        .unwrap_or(0)
}

static SPENT: Mutex<BTreeMap<&'static str, (u64, u64, u64)>> = Mutex::new(BTreeMap::new());

/// Read calls and thread CPU microseconds the pool's jobs submitted as `what` have used since
/// this process started. Effect jobs meter themselves and are not counted here.
pub fn pool_spent(what: &str) -> (u64, u64) {
    SPENT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(what)
        .map_or((0, 0), |e| (e.0, e.1))
}

/// Pool jobs submitted as `what` that have run since this process started, effects apart.
pub fn pool_jobs(what: &str) -> u64 {
    SPENT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(what)
        .map_or(0, |e| e.2)
}

/// Every `what` that has spent anything on the pool.
pub fn pool_spent_names() -> Vec<&'static str> {
    SPENT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .keys()
        .copied()
        .collect()
}

fn run_metered<T>(what: &'static str, f: impl FnOnce() -> T) -> T {
    if what == "effect" {
        return f();
    }
    let (reads, cpu) = (ports::thread_read_calls(), ports::thread_cpu_us());
    let out = f();
    let reads = reads.and_then(ports::read_calls_since).unwrap_or(0);
    let cpu = cpu
        .zip(ports::thread_cpu_us())
        .map_or(0, |(b, a)| a.saturating_sub(b));
    let mut spent = SPENT.lock().unwrap_or_else(|e| e.into_inner());
    let e = spent.entry(what).or_insert((0, 0, 0));
    *e = (e.0 + reads, e.1 + cpu, e.2 + 1);
    out
}

fn panic_message(p: Box<dyn Any + Send>) -> String {
    p.downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| p.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "panicked".into())
}

impl Pool {
    pub fn new(workers: usize, cap: usize) -> Arc<Pool> {
        Self::over(Arc::new(ThreadJobs::new(workers, cap)))
    }

    pub fn over(jobs: Arc<dyn Jobs>) -> Arc<Pool> {
        Arc::new(Pool { jobs })
    }

    /// The process-wide pool, sized once.
    pub fn global() -> Arc<Pool> {
        static GLOBAL: OnceLock<Arc<Pool>> = OnceLock::new();
        GLOBAL
            .get_or_init(|| Pool::new(WORKERS, QUEUE_DEPTH))
            .clone()
    }

    /// Woken when the pool takes a queued job, or when nothing is left to run one.
    pub fn room(&self) -> &Notify {
        self.jobs.room()
    }

    /// Nothing is left to run a job, so a refusal will not be followed by room.
    pub fn closed(&self) -> bool {
        self.jobs.closed()
    }

    /// `permit` is released when `f` returns, not when the caller stops waiting.
    pub fn offload<T: Send + 'static>(
        &self,
        what: &'static str,
        permit: Option<OwnedSemaphorePermit>,
        f: impl FnOnce() -> T + Send + 'static,
    ) -> std::result::Result<Offloaded<T>, Spill> {
        let (tx, rx) = oneshot::channel();
        let run: Run = Box::new(move || {
            let result =
                run_metered(what, || catch_unwind(AssertUnwindSafe(f))).map_err(panic_message);
            Box::new(move || {
                let _permit = permit;
                let _ = tx.send(result);
            })
        });
        match self.jobs.submit(what, run) {
            Ok(()) => Ok(Offloaded { what, rx }),
            Err(depth) => {
                *SPILLED
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .entry(what)
                    .or_insert(0) += 1;
                Err(Spill {
                    what,
                    depth,
                    cap: self.jobs.cap(),
                })
            }
        }
    }
}

pub fn offload<T: Send + 'static>(
    what: &'static str,
    permit: Option<OwnedSemaphorePermit>,
    f: impl FnOnce() -> T + Send + 'static,
) -> std::result::Result<Offloaded<T>, Spill> {
    Pool::global().offload(what, permit, f)
}

/// The monotonic start of the handler call in progress; zero when none is.
pub struct Busy {
    now: Box<dyn Fn() -> Duration + Send + Sync>,
    since: AtomicU64,
}

impl Default for Busy {
    fn default() -> Self {
        let base = Instant::now();
        Busy::reading(move || base.elapsed())
    }
}

impl Busy {
    pub fn reading(now: impl Fn() -> Duration + Send + Sync + 'static) -> Self {
        Busy {
            now: Box::new(now),
            since: AtomicU64::new(0),
        }
    }

    pub fn enter(&self) {
        self.since
            .store((self.now)().as_nanos() as u64 + 1, Ordering::SeqCst);
    }

    pub fn exit(&self) {
        self.since.store(0, Ordering::SeqCst);
    }

    pub fn held_for(&self) -> Duration {
        match self.since.load(Ordering::SeqCst) {
            0 => Duration::ZERO,
            s => (self.now)().saturating_sub(Duration::from_nanos(s - 1)),
        }
    }
}

/// The step the engine's turn is in, and the longest step the turn has finished. Entering and
/// leaving take a lock held only to copy a few fields, so a slow store call cannot hold it.
#[derive(Default)]
pub struct Steps(Mutex<StepState>);

#[derive(Default)]
struct StepState {
    current: Option<(&'static str, String, Instant)>,
    longest: Option<(&'static str, Duration)>,
}

/// The step in progress, as the host reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StepNow {
    pub name: &'static str,
    pub of: String,
    pub ran: Duration,
}

impl Steps {
    fn state(&self) -> std::sync::MutexGuard<'_, StepState> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()) // loop-safe: held only to copy a few fields, never across a call
    }

    pub(crate) fn enter(self: &Arc<Self>, name: &'static str, of: &str) -> StepGuard {
        self.state().current = Some((name, of.to_string(), Instant::now()));
        StepGuard(self.clone())
    }

    /// Forgets the longest step: the next turn's record starts from nothing.
    pub fn begin_turn(&self) {
        self.state().longest = None;
    }

    pub fn now(&self) -> Option<StepNow> {
        self.state().current.as_ref().map(|(name, of, at)| StepNow {
            name,
            of: of.clone(),
            ran: at.elapsed(),
        })
    }

    pub fn longest(&self) -> Option<(&'static str, Duration)> {
        self.state().longest
    }
}

pub(crate) struct StepGuard(Arc<Steps>);

impl Drop for StepGuard {
    fn drop(&mut self) {
        let mut s = self.0.state();
        if let Some((name, _, at)) = s.current.take() {
            let ran = at.elapsed();
            if s.longest.is_none_or(|(_, l)| ran > l) {
                s.longest = Some((name, ran));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(t0l6gny)]
    #[test]
    fn busy_reads_zero_until_entered() {
        let clock = VirtualClock::new(0);
        let read = clock.clone();
        let b = Busy::reading(move || Duration::from_millis(read.now_ms()));
        assert_eq!(b.held_for(), Duration::ZERO);
        b.enter();
        clock.advance_to(20);
        assert_eq!(b.held_for(), Duration::from_millis(20));
        b.exit();
        assert_eq!(b.held_for(), Duration::ZERO);
    }

    /// The workers not carrying their own name, each read by that worker's thread id: a listing
    /// of the task directory skips live threads when others exit during it.
    fn misnamed(jobs: &ThreadJobs) -> Vec<String> {
        let tasks = std::path::Path::new(system_paths::PROC)
            .join("self")
            .join("task");
        let check = |(i, tid): (usize, &Option<u32>)| {
            let want = format!("offload-{i}");
            let Some(tid) = tid else {
                return Some(format!("{want}: no thread id reported"));
            };
            match std::fs::read_to_string(tasks.join(tid.to_string()).join("comm")) {
                Ok(got) if got.trim() == want => None,
                Ok(got) => Some(format!("{want}: named {:?}", got.trim())),
                Err(e) => Some(format!("{want}: {e}")),
            }
        };
        jobs.tids.iter().enumerate().filter_map(check).collect()
    }

    #[test_id(tyzibnt)]
    #[test]
    fn a_thread_pool_is_returned_with_every_worker_named() {
        const POOL: usize = 64;
        let jobs = ThreadJobs::new(POOL, 1);
        assert_eq!(jobs.tids.len(), POOL);
        let wrong = misnamed(&jobs);
        assert!(
            wrong.is_empty(),
            "workers not named when the pool was returned: {wrong:?}"
        );
    }

    #[test_id(tl3o4ul)]
    #[test]
    fn the_name_check_reports_a_wrong_name_an_unreadable_thread_and_a_silent_worker() {
        let mut jobs = ThreadJobs::new(5, 1);
        jobs.tids.swap(0, 1);
        jobs.tids[2] = Some(u32::MAX);
        jobs.tids[3] = None;
        let wrong = misnamed(&jobs);
        let want = [
            "offload-0: named \"offload-1\"",
            "offload-1: named \"offload-0\"",
            "offload-2: ",
            "offload-3: no thread id reported",
        ];
        assert_eq!(wrong.len(), want.len(), "{wrong:?}");
        assert!(
            wrong
                .iter()
                .zip(want)
                .all(|(got, want)| got.starts_with(want)),
            "{wrong:?}"
        );
    }

    #[test_id(thl4b0q)]
    #[test]
    fn worker_names_read_while_other_threads_exit_are_all_found() {
        const POOL: usize = 64;
        const ROUNDS: usize = 10;
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let churn = {
            let stop = stop.clone();
            std::thread::spawn(move || {
                while !stop.load(Ordering::SeqCst) {
                    std::thread::spawn(|| ()).join().unwrap();
                }
            })
        };
        let red = (1..=ROUNDS)
            .map(|round| (round, misnamed(&ThreadJobs::new(POOL, 1))))
            .find(|(_, wrong)| !wrong.is_empty());
        stop.store(true, Ordering::SeqCst);
        churn.join().unwrap();
        assert!(red.is_none(), "(round, workers not named): {red:?}");
    }

    fn sim(seed: u64) -> (VirtualClock, Arc<SimFs>, Arc<SimJobs>, Arc<Pool>) {
        let clock = VirtualClock::new(0);
        let fs = SimFs::new(
            seed,
            ports::SimFaults {
                delay_ms: (1, 100),
                ..Default::default()
            },
            clock.clone(),
        );
        ports::Fs::create_dir(fs.as_ref(), std::path::Path::new("d")).unwrap();
        let jobs = SimJobs::new(clock.clone(), fs.clone(), 8);
        let pool = Pool::over(jobs.clone());
        (clock, fs, jobs, pool)
    }

    fn append_job(pool: &Pool, fs: &Arc<SimFs>, what: &'static str) -> Offloaded<()> {
        let fs = fs.clone();
        pool.offload(what, None, move || {
            ports::Fs::append(fs.as_ref(), std::path::Path::new("d/log"), what.as_bytes()).unwrap();
        })
        .unwrap()
    }

    fn completion_order(seed: u64) -> Vec<&'static str> {
        let (_, fs, jobs, pool) = sim(seed);
        let (_a, _b) = (append_job(&pool, &fs, "a"), append_job(&pool, &fs, "b"));
        jobs.run_all()
    }

    #[test_id(tb0u6dq)]
    #[test]
    fn a_seeded_delay_reorders_two_completions_and_the_same_seed_repeats_it() {
        let orders: Vec<_> = (0..16).map(completion_order).collect();
        assert!(
            orders.iter().any(|o| o == &["a", "b"]),
            "some seed leaves them in order: {orders:?}"
        );
        assert!(
            orders.iter().any(|o| o == &["b", "a"]),
            "some seed reorders them: {orders:?}"
        );
        for seed in 0..16 {
            assert_eq!(
                completion_order(seed),
                orders[seed as usize],
                "seed {seed} repeats"
            );
        }
    }

    #[test_id(tj1k8sx)]
    #[test]
    fn a_sim_job_completes_at_the_virtual_time_its_fs_calls_cost() {
        let (clock, fs, jobs, pool) = sim(3);
        let before = fs.accrued_ms();
        let mut done = append_job(&pool, &fs, "a");
        assert!(
            done.try_take().is_none(),
            "nothing is delivered before its time"
        );
        let (what, at) = jobs.run_next().unwrap();
        assert_eq!((what, at), ("a", fs.accrued_ms() - before));
        assert_eq!(clock.now_ms(), at);
        assert!(done.try_take().unwrap().is_ok());
    }

    #[test_id(t5pn2he)]
    #[test]
    fn a_sim_pool_refuses_past_its_depth_and_counts_the_spill() {
        let clock = VirtualClock::new(0);
        let fs = SimFs::new(1, Default::default(), clock.clone());
        let pool = Pool::over(SimJobs::new(clock, fs, 1));
        let _held = pool.offload("sim.depth", None, || ()).unwrap();
        let spill = pool.offload("sim.depth", None, || ()).err().unwrap();
        assert_eq!((spill.depth, spill.cap), (1, 1));
        assert_eq!(spilled_total("sim.depth"), 1);
    }

    #[test_id(tp0o1ta)]
    #[test]
    fn a_pool_job_that_reads_is_charged_its_reads_by_name_and_an_effect_job_is_not() {
        let d = testkit::TempDir::new("pool-spent");
        let file = d.path().join("f");
        std::fs::write(&file, "x").unwrap();
        let pool = Pool::new(1, 4);
        let reader = |what: &'static str| {
            let file = file.clone();
            let job = move || {
                for _ in 0..50 {
                    let _ = std::fs::read(&file);
                }
            };
            block_on(pool.offload(what, None, job).unwrap()).unwrap();
        };
        reader("t.reader");
        assert!(
            pool_spent("t.reader").0 >= 50,
            "{:?}",
            pool_spent("t.reader")
        );
        assert!(pool_spent_names().contains(&"t.reader"));
        reader("effect");
        assert_eq!(pool_spent("effect"), (0, 0));
        assert!(!pool_spent_names().contains(&"effect"));
    }

    #[test_id(tc0j1mz)]
    #[tokio::test]
    async fn a_thread_pool_whose_workers_are_gone_wakes_a_waiter_and_reports_closed() {
        let jobs = ThreadJobs::new(1, 1);
        assert!(!jobs.closed());
        let die: Run = Box::new(|| Box::new(|| panic!("a worker dies")));
        jobs.submit("t.die", die).unwrap();
        while !jobs.closed() {
            let woken = jobs.room().notified();
            tokio::pin!(woken);
            woken.as_mut().enable();
            if !jobs.closed() {
                woken.await;
            }
        }
    }

    fn block_on<T>(h: Offloaded<T>) -> std::result::Result<T, OffloadError> {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(h)
    }

    #[test_id(t7wd3ac)]
    #[test]
    fn a_job_blocked_in_the_sim_disk_completes_once_the_disk_releases_it() {
        let (_, fs, jobs, pool) = sim(1);
        fs.hold_next(1);
        let submitted = {
            let (fs, pool) = (fs.clone(), pool.clone());
            std::thread::spawn(move || append_job(&pool, &fs, "held"))
        };
        fs.wait_blocked(1);
        assert_eq!(jobs.pending(), 0, "the job has not finished");
        fs.release();
        let mut done = submitted.join().unwrap();
        jobs.run_all();
        assert!(done.try_take().unwrap().is_ok());
    }
}
