//! Sources: what submits events to the host from outside it (a file watch, a bus listener, a
//! mail listener). Each is a future on the scheduler's runtime and owns no thread: what waits is
//! an fd or a timer on the loop, what blocks goes through [`on_pool`]. It submits through the
//! host's bounded channel, so a full channel slows the source, not the loop. Under virtual time a source runs only if it is scripted: the driver asks it when it
//! next has something and takes what is due, so one seed gives one order.

use std::collections::BTreeSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::unix::AsyncFd;
use tokio::io::Interest;
use tokio::sync::mpsc;

use crate::changes::ScriptedChanges;
use crate::event::{FileChanged, StoreChanged, FILE_STREAM};
use crate::host::Submit;
use crate::offload::{self, OffloadError};
use crate::ports::{AlarmClock, Clock};
use crate::units::{BusWake, RanOutput, ScriptedUnits, UnitCompletions, UnitRan, Wake, UNIT_RAN};
use crate::{Result, RuntimeError};

/// What a source is while it runs: a future on the scheduler's runtime.
pub type Running = Pin<Box<dyn Future<Output = ()> + Send>>;

/// `f` on the global offload pool; see [`on_pool_over`].
pub async fn on_pool<T: Send + 'static>(
    what: &'static str,
    f: Arc<dyn Fn() -> T + Send + Sync>,
) -> std::result::Result<T, OffloadError> {
    on_pool_over(&offload::Pool::global(), what, f).await
}

/// `f` on `pool`. A refused submission waits for the pool to take a queued job and is offered
/// again then; a source never blocks the loop and never drops work because the queue was full.
pub async fn on_pool_over<T: Send + 'static>(
    pool: &offload::Pool,
    what: &'static str,
    f: Arc<dyn Fn() -> T + Send + Sync>,
) -> std::result::Result<T, OffloadError> {
    loop {
        let mut room = std::pin::pin!(pool.room().notified());
        room.as_mut().enable();
        let job = f.clone();
        match pool.offload(what, None, move || job()) {
            Ok(done) => return done.await,
            Err(_) if pool.closed() => {
                return Err(OffloadError {
                    what,
                    why: "no worker is left to run it".into(),
                })
            }
            Err(_) => room.await,
        }
    }
}

pub trait Source: Send {
    fn name(&self) -> &str;

    /// Submits until the source ends or `tx` closes.
    fn run(self: Box<Self>, tx: mpsc::Sender<Submit>) -> Running;

    /// The virtual-time face of this source; `None` for one that reads the real world.
    fn scripted(&mut self) -> Option<&mut dyn Scripted> {
        None
    }
}

pub trait Scripted {
    /// The earliest virtual time this source has a submission for.
    fn next_at(&self) -> Option<u64>;
    /// Every submission due at or before `now_ms`, in script order.
    fn take_due(&mut self, now_ms: u64) -> Vec<Submit>;
}

/// The host's sources, by unique name.
#[derive(Default)]
pub struct Sources {
    list: Vec<Box<dyn Source>>,
}

impl Sources {
    pub fn register(&mut self, s: Box<dyn Source>) -> Result<()> {
        if self.list.iter().any(|x| x.name() == s.name()) {
            return Err(RuntimeError::refused(format!(
                "source {} is already registered",
                s.name()
            )));
        }
        self.list.push(s);
        Ok(())
    }

    pub fn names(&self) -> Vec<String> {
        self.list.iter().map(|s| s.name().to_string()).collect()
    }

    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    /// One task per source on the current runtime, each submitting on `tx`. Panics outside a runtime.
    pub fn start(self, tx: mpsc::Sender<Submit>) -> Vec<tokio::task::JoinHandle<()>> {
        self.list
            .into_iter()
            .map(|s| tokio::spawn(s.run(tx.clone())))
            .collect()
    }

    /// Every source, for a virtual-time driver; refuses the set if any reads the real world.
    pub fn into_scripted(mut self) -> Result<Vec<Box<dyn Source>>> {
        let real: Vec<String> = self
            .list
            .iter_mut()
            .filter_map(|s| {
                if s.scripted().is_none() {
                    Some(s.name().to_string())
                } else {
                    None
                }
            })
            .collect();
        if !real.is_empty() {
            return Err(RuntimeError::refused(format!(
                "sources cannot run under virtual time: {}",
                real.join(", ")
            )));
        }
        Ok(self.list)
    }
}

/// The earliest `next_at` over scripted sources.
pub fn next_at(sources: &mut [Box<dyn Source>]) -> Option<u64> {
    sources
        .iter_mut()
        .filter_map(|s| s.scripted().and_then(|x| x.next_at()))
        .min()
}

/// Submissions at fixed times on its clock. Under a virtual driver they are taken when due;
/// on the runtime they are sent when the clock reaches them.
pub struct ScriptedSource {
    name: String,
    clock: Arc<dyn AlarmClock>,
    script: Vec<(u64, Submit)>,
}

impl ScriptedSource {
    /// Equal times keep the order given.
    pub fn new(name: &str, clock: Arc<dyn AlarmClock>, mut script: Vec<(u64, Submit)>) -> Self {
        script.sort_by_key(|(at, _)| *at);
        let mut seen = BTreeSet::new();
        script.retain(|(_, s)| seen.insert(s.id.clone()));
        ScriptedSource {
            name: name.into(),
            clock,
            script,
        }
    }
}

const WAIT_STEP_MS: u64 = 20;

impl Source for ScriptedSource {
    fn name(&self) -> &str {
        &self.name
    }

    fn run(self: Box<Self>, tx: mpsc::Sender<Submit>) -> Running {
        Box::pin(async move {
            for (at, s) in self.script {
                self.clock.reached(at).await;
                if tx.send(s).await.is_err() {
                    return;
                }
            }
        })
    }

    fn scripted(&mut self) -> Option<&mut dyn Scripted> {
        Some(self)
    }
}

impl Scripted for ScriptedSource {
    fn next_at(&self) -> Option<u64> {
        self.script.first().map(|(at, _)| *at)
    }

    fn take_due(&mut self, now_ms: u64) -> Vec<Submit> {
        let n = self
            .script
            .iter()
            .take_while(|(at, _)| *at <= now_ms)
            .count();
        self.script.drain(..n).map(|(_, s)| s).collect()
    }
}

/// The stream a `unit.ran` is submitted on when its unit names no task the source's resolver
/// knows (or the source has none). A run of a known task goes to that task's own stream
/// ([`UnitRanSource::routed`]), so the commands its handler answers with land there too; the
/// task still recognises its own runs by the unit's name ([`UnitRan::key_for`]).
pub const UNITS_STREAM: &str = "units";

/// Task name to the stream that task's handler owns; `None` for a task it does not host.
pub type StreamOf = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

enum Face {
    /// A backend that reads the world: drained on a wake that leaves something to
    /// drain, or every `every` when it has no bus wake.
    Polled { every: Duration },
    /// The simulator's units: drained when the virtual clock reaches the next end.
    Scripted(Arc<ScriptedUnits>),
}

/// Completions as events (S6, S9): every run a [`UnitCompletions`] backend reports is submitted
/// once as `unit.ran`, so a task that started a unit hears its end through the journal. A scope
/// run's stdout and stderr tails ride the same event ([`RanOutput::from_event_kind`]).
pub struct UnitRanSource {
    name: String,
    completions: Arc<dyn UnitCompletions>,
    clock: Arc<dyn Clock>,
    face: Face,
    stream_of: Option<StreamOf>,
}

impl UnitRanSource {
    /// A real backend (systemd, child processes), drained every `every`.
    pub fn polled(
        name: &str,
        completions: Arc<dyn UnitCompletions>,
        clock: Arc<dyn Clock>,
        every: Duration,
    ) -> Self {
        UnitRanSource {
            name: name.into(),
            completions,
            clock,
            face: Face::Polled { every },
            stream_of: None,
        }
    }

    /// The simulator's backend: runs under a virtual-time driver, delivering each end when due.
    pub fn scripted(name: &str, units: Arc<ScriptedUnits>, clock: Arc<dyn Clock>) -> Self {
        UnitRanSource {
            name: name.into(),
            completions: units.clone(),
            clock,
            face: Face::Scripted(units),
            stream_of: None,
        }
    }

    /// Submit each run on the stream `stream_of` gives the task its unit name parses to
    /// ([`crate::units::parse_unit_name`]); a name that parses to no task, or to one `stream_of`
    /// does not know, stays on [`UNITS_STREAM`]. Either face.
    pub fn routed(
        mut self,
        stream_of: impl Fn(&str) -> Option<String> + Send + Sync + 'static,
    ) -> Self {
        self.stream_of = Some(Arc::new(stream_of));
        self
    }

    /// The stream `r` is submitted on.
    pub fn stream_for(&self, r: &UnitRan) -> String {
        let task = r.handle.owner().map(|(task, _)| task);
        task.and_then(|t| self.stream_of.as_ref().and_then(|f| f(&t)))
            .unwrap_or_else(|| UNITS_STREAM.to_string())
    }

    /// The real face: a drain at start, then one per wake (or per `every` for a backend with
    /// no bus wake), each submission awaited so a full channel holds the rest in the
    /// socket and the backend's pending signals.
    async fn run_polled(self, every: Duration, tx: mpsc::Sender<Submit>) {
        let wake = match self.completions.wake() {
            Ok(w) => w,
            Err(e) => {
                let line = format!(
                    "runtime: source {}: no wake, draining every {every:?}: {e}",
                    self.name
                );
                let _ = on_pool("source", Arc::new(move || eprintln!("{line}"))).await;
                None
            }
        };
        let (afd, pending) = match wake {
            Some(Wake::Bus(BusWake { fd, pending })) => {
                match AsyncFd::with_interest(fd, Interest::READABLE) {
                    Ok(afd) => (Some(afd), Some(pending)),
                    Err(e) => {
                        let line = format!("runtime: source {}: cannot wait on the bus, draining every {every:?}: {e}", self.name);
                        let _ = on_pool("source", Arc::new(move || eprintln!("{line}"))).await;
                        (None, None)
                    }
                }
            }
            Some(Wake::Owed(_)) | None => (None, None),
        };
        // The first drain, and each after a failed one, is made whatever the connection holds.
        let mut healthy = false;
        loop {
            if !(healthy && self.completions.settled()) {
                let done = self.completions.clone();
                let drained = on_pool("unit.ran", Arc::new(move || done.ended())).await;
                let now = self.clock.now_ms();
                healthy = matches!(drained, Ok(Ok(_)));
                let ends = drained.ok().and_then(|d| d.ok()).unwrap_or_default();
                for (r, out) in ends {
                    if tx.send(self.submit_of(&r, &out, now)).await.is_err() {
                        return;
                    }
                }
            }
            let retry = tokio::time::sleep(every); // clock-safe: paces the retry and the poll of a backend with no bus wake on the source's own task
            tokio::pin!(retry);
            match (&afd, &pending) {
                (Some(afd), Some(pending)) if healthy => tokio::select! {
                    ready = afd.readable() => match ready {
                        Ok(mut g) => g.clear_ready(),
                        Err(_) => retry.as_mut().await,
                    },
                    _ = pending.notified() => {}
                    _ = tx.closed() => return,
                },
                _ => tokio::select! {
                    _ = &mut retry => {}
                    _ = tx.closed() => return,
                },
            }
        }
    }

    fn submit_of(&self, r: &UnitRan, out: &RanOutput, now_ms: u64) -> Submit {
        Submit::new(
            &format!("{UNIT_RAN}/{}/{now_ms}", r.handle.name),
            &self.stream_for(r),
            r.event_kind_with(out),
        )
    }

    /// Every run ended since the last drain, as submissions; a backend fault drains nothing and
    /// is retried on the next drain.
    fn drain(&self) -> Vec<Submit> {
        let now = self.clock.now_ms();
        let ends = self.completions.ended().unwrap_or_default();
        ends.iter()
            .map(|(r, out)| self.submit_of(r, out, now))
            .collect()
    }
}

impl Source for UnitRanSource {
    fn name(&self) -> &str {
        &self.name
    }

    fn run(self: Box<Self>, tx: mpsc::Sender<Submit>) -> Running {
        match self.face {
            Face::Polled { every } => Box::pin(self.run_polled(every, tx)),
            Face::Scripted(_) => Box::pin(async move {
                while !tx.is_closed() {
                    for s in self.drain() {
                        if tx.send(s).await.is_err() {
                            return;
                        }
                    }
                    tokio::time::sleep(Duration::from_millis(WAIT_STEP_MS)).await;
                    // clock-safe: paces the drain on the source's own task; the backend stamps each run
                }
            }),
        }
    }

    fn scripted(&mut self) -> Option<&mut dyn Scripted> {
        match self.face {
            Face::Scripted(_) => Some(self),
            Face::Polled { .. } => None,
        }
    }
}

impl Scripted for UnitRanSource {
    fn next_at(&self) -> Option<u64> {
        match &self.face {
            Face::Scripted(u) => u.next_end_at(),
            Face::Polled { .. } => None,
        }
    }

    /// Drained every turn the driver takes: whatever ended by now, each once.
    fn take_due(&mut self, _now_ms: u64) -> Vec<Submit> {
        self.drain()
    }
}

/// The `store.changed` source's virtual-time stand-in: at each entry's time it advances `changes`
/// to the entry's revision and submits the event, except the swallowed entry, which only advances
/// `changes`.
pub struct ScriptedStoreChanges {
    clock: Arc<dyn AlarmClock>,
    changes: Arc<ScriptedChanges>,
    script: Vec<(u64, StoreChanged, bool)>,
}

impl ScriptedStoreChanges {
    pub const NAME: &'static str = "store.changed";

    /// Equal times keep the order given.
    pub fn new(
        clock: Arc<dyn AlarmClock>,
        changes: Arc<ScriptedChanges>,
        mut script: Vec<(u64, StoreChanged)>,
    ) -> Self {
        script.sort_by_key(|(at, _)| *at);
        ScriptedStoreChanges {
            clock,
            changes,
            script: script.into_iter().map(|(at, c)| (at, c, false)).collect(),
        }
    }

    /// The entry at `index` (in time order) advances the changes but is never submitted.
    pub fn swallowing(mut self, index: usize) -> Self {
        if let Some(e) = self.script.get_mut(index) {
            e.2 = true;
        }
        self
    }

    fn deliver(&self, c: &StoreChanged, swallowed: bool) -> Option<Submit> {
        self.changes.set(c.rev);
        (!swallowed).then(|| c.submit())
    }
}

impl Source for ScriptedStoreChanges {
    fn name(&self) -> &str {
        Self::NAME
    }

    fn run(self: Box<Self>, tx: mpsc::Sender<Submit>) -> Running {
        Box::pin(async move {
            for (at, c, swallowed) in &self.script {
                self.clock.reached(*at).await;
                if let Some(s) = self.deliver(c, *swallowed) {
                    if tx.send(s).await.is_err() {
                        return;
                    }
                }
            }
        })
    }

    fn scripted(&mut self) -> Option<&mut dyn Scripted> {
        Some(self)
    }
}

impl Scripted for ScriptedStoreChanges {
    fn next_at(&self) -> Option<u64> {
        self.script.first().map(|(at, _, _)| *at)
    }

    fn take_due(&mut self, now_ms: u64) -> Vec<Submit> {
        let n = self
            .script
            .iter()
            .take_while(|(at, _, _)| *at <= now_ms)
            .count();
        let due: Vec<_> = self.script.drain(..n).collect();
        due.iter()
            .filter_map(|(_, c, swallowed)| self.deliver(c, *swallowed))
            .collect()
    }
}

/// The `file.changed` source's virtual-time stand-in: each entry is submitted at its time, so `sim`
/// and the task rig deliver the files a real watch would name.
pub fn scripted_file_changes(
    clock: Arc<dyn AlarmClock>,
    script: Vec<(u64, FileChanged)>,
) -> ScriptedSource {
    ScriptedSource::new(
        FILE_STREAM,
        clock,
        script.into_iter().map(|(at, c)| (at, c.submit())).collect(),
    )
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    #[test_id(tmtca9q)]
    #[test]
    fn the_scripted_file_source_submits_each_change_at_its_time_under_the_reserved_stream() {
        let mut s = scripted_file_changes(
            Arc::new(crate::ports::VirtualClock::new(0)),
            vec![(
                5,
                FileChanged {
                    seq: 1,
                    paths: vec!["d/x".into()],
                    overflow: false,
                    ..Default::default()
                },
            )],
        );
        assert_eq!(s.name(), "file.changed");
        let scripted = s.scripted().unwrap();
        assert!(scripted.take_due(4).is_empty());
        let due = scripted.take_due(5);
        assert_eq!((due.len(), due[0].stream.as_str()), (1, "file.changed"));
    }

    /// A virtual clock that counts how often it is read.
    #[derive(Default)]
    struct Counting {
        clock: crate::ports::VirtualClock,
        reads: AtomicU64,
    }

    impl Clock for Counting {
        fn now_ms(&self) -> u64 {
            self.reads.fetch_add(1, Ordering::SeqCst);
            self.clock.now_ms()
        }
    }

    impl AlarmClock for Counting {
        fn reached(&self, at_ms: u64) -> crate::ports::Reached {
            self.clock.reached(at_ms)
        }
    }

    /// Runs `source`, whose one entry is at 1000 ms, on a clock left at 0 for a second of tokio
    /// time, then moves the clock there.
    async fn woken_by_its_clock(
        clock: Arc<Counting>,
        source: impl Source + 'static,
        reads_while_still: u64,
    ) {
        let (tx, mut rx) = mpsc::channel(1);
        let running = tokio::spawn(Box::new(source).run(tx));
        tokio::time::sleep(Duration::from_secs(1)).await;
        let reads = clock.reads.load(Ordering::SeqCst);
        assert!(
            reads <= reads_while_still,
            "{reads} reads of a clock standing still"
        );
        assert!(rx.try_recv().is_err(), "submitted before its time");
        clock.clock.advance_to(1_000);
        let got = tokio::time::timeout(Duration::from_secs(1), rx.recv()).await;
        assert!(matches!(got, Ok(Some(_))), "not submitted at its time");
        running.await.unwrap();
    }

    #[test_id(tmf7h5z)]
    #[tokio::test(start_paused = true)]
    async fn a_scripted_source_is_woken_by_its_clock_reaching_the_entry() {
        let clock = Arc::new(Counting::default());
        let change = FileChanged {
            seq: 1,
            paths: vec!["d/x".into()],
            ..Default::default()
        };
        let source = scripted_file_changes(clock.clone(), vec![(1_000, change)]);
        woken_by_its_clock(clock, source, 2).await;
    }

    #[test_id(tod2xvp)]
    #[tokio::test(start_paused = true)]
    async fn scripted_store_changes_are_woken_by_their_clock_reaching_the_entry() {
        let clock = Arc::new(Counting::default());
        let change = StoreChanged {
            rev: 1,
            ..Default::default()
        };
        let source = ScriptedStoreChanges::new(
            clock.clone(),
            Arc::new(ScriptedChanges::default()),
            vec![(1_000, change)],
        );
        woken_by_its_clock(clock, source, 0).await;
    }

    #[test_id(tv6hrjv)]
    #[tokio::test]
    async fn on_pool_returns_what_its_work_returned() {
        let got = on_pool("probe", Arc::new(|| 7)).await.unwrap();
        assert_eq!(got, 7);
    }

    #[test_id(tc0j1mx)]
    #[tokio::test(start_paused = true)]
    async fn a_source_refused_by_a_full_pool_is_offered_once_and_submits_when_a_job_is_taken() {
        use crate::offload::{Pool, SimJobs};
        let clock = crate::ports::VirtualClock::new(0);
        let fs = ports::SimFs::new(1, Default::default(), clock.clone());
        let jobs = SimJobs::new(clock, fs, 2);
        let pool = Pool::over(jobs.clone());
        let held: Vec<_> = (0..2)
            .map(|_| pool.offload("room.held", None, || ()).unwrap())
            .collect();
        let before = offload::spilled_total("room.waits");
        let waiting = tokio::spawn({
            let pool = pool.clone();
            async move { on_pool_over(&pool, "room.waits", Arc::new(|| 9)).await }
        });
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(offload::spilled_total("room.waits") - before, 1);
        assert_eq!(jobs.pending(), 2);
        jobs.run_next().unwrap();
        tokio::time::sleep(Duration::from_millis(1)).await;
        assert_eq!(jobs.pending(), 2, "the waiting job was submitted");
        jobs.run_all();
        assert_eq!(waiting.await.unwrap(), Ok(9));
        drop(held);
    }

    struct Gone(tokio::sync::Notify);
    impl offload::Jobs for Gone {
        fn submit(&self, _: &'static str, _: offload::Run) -> std::result::Result<(), usize> {
            Err(1)
        }
        fn cap(&self) -> usize {
            1
        }
        fn room(&self) -> &tokio::sync::Notify {
            &self.0
        }
        fn closed(&self) -> bool {
            true
        }
    }

    #[test_id(tc0j1my)]
    #[tokio::test]
    async fn a_source_refused_because_no_worker_is_left_gets_the_error_at_once() {
        let pool = offload::Pool::over(Arc::new(Gone(Default::default())));
        let err = on_pool_over(&pool, "room.gone", Arc::new(|| 1))
            .await
            .unwrap_err();
        assert_eq!(err.what, "room.gone");
        assert!(err.why.contains("no worker is left"), "{err}");
    }

    #[test_id(tc0j1n0)]
    #[tokio::test]
    async fn a_source_waiting_on_a_thread_pool_submits_when_a_worker_takes_a_queued_job() {
        use std::sync::mpsc::channel;
        let pool = offload::Pool::new(1, 1);
        let (started, running) = channel();
        let (release, held) = channel::<()>();
        let _busy = pool
            .offload("room.thread", None, move || {
                started.send(()).unwrap();
                held.recv().unwrap();
            })
            .unwrap();
        running.recv().unwrap();
        let _queued = pool.offload("room.thread", None, || ()).unwrap();
        let waiting = tokio::spawn({
            let pool = pool.clone();
            async move { on_pool_over(&pool, "room.thread", Arc::new(|| 5)).await }
        });
        release.send(()).unwrap();
        assert_eq!(waiting.await.unwrap(), Ok(5));
    }

    #[test_id(tc0j1n1)]
    #[tokio::test]
    async fn a_source_over_a_thread_pool_whose_workers_died_gets_an_error_not_a_wait() {
        let jobs = Arc::new(offload::ThreadJobs::new(1, 1));
        let pool = offload::Pool::over(jobs.clone());
        let die: offload::Run = Box::new(|| Box::new(|| panic!("a worker dies")));
        offload::Jobs::submit(&*jobs, "room.dead", die).unwrap();
        while !pool.closed() {
            let woken = pool.room().notified();
            tokio::pin!(woken);
            woken.as_mut().enable();
            if !pool.closed() {
                woken.await;
            }
        }
        let err = on_pool_over(&pool, "room.dead", Arc::new(|| 1))
            .await
            .unwrap_err();
        assert_eq!(err.what, "room.dead");
    }
}
