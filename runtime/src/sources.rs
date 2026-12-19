//! Sources: what submits events to the host from outside it (a file watch, a bus listener, a
//! mail listener). Each is a future on the scheduler's runtime and owns no thread: what waits is
//! an fd, a wake or a timer on the loop, what blocks goes through [`on_pool`]. It submits through the
//! host's bounded channel, so a full channel slows the source, not the loop. Under virtual time a source runs only if it is scripted: the driver asks it when it
//! next has something and takes what is due, so one seed gives one order.

use std::collections::BTreeSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use tokio::io::unix::AsyncFd;
use tokio::io::Interest;
use tokio::sync::{mpsc, Notify};

use crate::changes::ScriptedChanges;
use crate::event::{FileChanged, StoreChanged, FILE_STREAM};
use crate::host::Submit;
use crate::offload::{self, OffloadError};
use crate::ports::{AlarmClock, Clock};
use crate::units::{
    BusWake, NextEnd, RanOutput, ScriptedUnits, UnitCompletions, UnitRan, Wake, UNIT_RAN,
};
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
    /// A backend that reads the world: drained on a wake that leaves something to drain.
    Woken(Waiter),
    /// The simulator's units: drained when the virtual clock reaches the next end.
    Scripted(Arc<ScriptedUnits>),
}

/// A backend's [`Wake`], registered on the loop.
enum Waiter {
    Bus {
        fd: AsyncFd<std::os::fd::OwnedFd>,
        pending: Arc<Notify>,
    },
    Owed(NextEnd),
}

impl Waiter {
    async fn woken(&self) -> std::io::Result<()> {
        match self {
            Waiter::Owed(next) => next().await,
            Waiter::Bus { fd, pending } => tokio::select! {
                ready = fd.readable() => ready?.clear_ready(),
                _ = pending.notified() => {}
            },
        }
        Ok(())
    }
}

/// False once the host has closed `tx`.
async fn send_all(tx: &mpsc::Sender<Submit>, all: Vec<Submit>) -> bool {
    for s in all {
        if tx.send(s).await.is_err() {
            return false;
        }
    }
    true
}

async fn say(line: String) {
    let _ = on_pool("source", Arc::new(move || eprintln!("{line}"))).await;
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
    /// A real backend (systemd, child processes), drained at start and then on its wake.
    /// Refused when the backend has no wake or the loop cannot wait on it; a bus wake needs
    /// a tokio runtime to register on.
    pub fn polled(
        name: &str,
        completions: Arc<dyn UnitCompletions>,
        clock: Arc<dyn Clock>,
    ) -> Result<Self> {
        let refused = |why: String| {
            RuntimeError::refused(format!(
                "source {name}: cannot wake on the {} unit backend: {why}",
                completions.kind()
            ))
        };
        let waiter = match completions.wake().map_err(|e| refused(e.to_string()))? {
            Some(Wake::Owed(next)) => Waiter::Owed(next),
            Some(Wake::Bus(BusWake { fd, pending })) => Waiter::Bus {
                // SAFETY: the bus wake owns its descriptor for the life of the AsyncFd.
                fd: unsafe { AsyncFd::register_with_interest(fd, Interest::READABLE) }
                    .map_err(|e| refused(format!("cannot wait on the bus: {e}")))?,
                pending,
            },
            None => return Err(refused("it gives none".into())),
        };
        Ok(UnitRanSource {
            name: name.into(),
            completions,
            clock,
            face: Face::Woken(waiter),
            stream_of: None,
        })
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

    /// The real face: a drain at start, then one per wake, each submission awaited so a full
    /// channel holds the rest in the socket and the backend's pending signals.
    async fn run_woken(&self, waiter: &Waiter, tx: mpsc::Sender<Submit>) {
        // The first drain is made whatever the connection holds.
        let mut drain = true;
        loop {
            if drain {
                let done = self.completions.clone();
                match on_pool("unit.ran", Arc::new(move || done.ended())).await {
                    Ok(Ok(ends)) => {
                        if !send_all(&tx, self.submits(&ends)).await {
                            return;
                        }
                    }
                    Ok(Err(failed)) => {
                        if !send_all(&tx, self.submits(&failed.ends)).await {
                            return;
                        }
                        return self.fail(failed.error.to_string(), tx).await;
                    }
                    Err(e) => return self.fail(e.to_string(), tx).await,
                }
            }
            tokio::select! {
                woken = waiter.woken() => if let Err(e) = woken {
                    return self.fail(format!("waiting on the bus descriptor: {e}"), tx).await;
                },
                _ = tx.closed() => return,
            }
            drain = !self.completions.settled();
        }
    }

    /// The scripted face on the runtime: a drain at start, then one per wake.
    async fn run_scripted(&self, next: NextEnd, tx: mpsc::Sender<Submit>) {
        while send_all(&tx, self.drain()).await {
            tokio::select! {
                _ = next() => {}
                _ = tx.closed() => return,
            }
        }
    }

    /// Ends the host: the backend is not drained or asked anything again, so what it still
    /// holds goes first and the fault after it.
    async fn fail(&self, why: String, tx: mpsc::Sender<Submit>) {
        let line = format!("source {}: {why}", self.name);
        say(format!("runtime: {line}")).await;
        let done = self.completions.clone();
        let mut last = match on_pool("unit.ran", Arc::new(move || done.held())).await {
            Ok(Ok(ends)) => self.submits(&ends),
            Ok(Err(failed)) => {
                say(format!("runtime: source {}: {failed}", self.name)).await;
                self.submits(&failed.ends)
            }
            Err(e) => {
                say(format!("runtime: source {}: {e}", self.name)).await;
                Vec::new()
            }
        };
        last.push(Submit::fault(&line));
        send_all(&tx, last).await;
    }

    fn submits(&self, ends: &[(UnitRan, RanOutput)]) -> Vec<Submit> {
        let now = self.clock.now_ms();
        ends.iter()
            .map(|(r, out)| self.submit_of(r, out, now))
            .collect()
    }

    fn submit_of(&self, r: &UnitRan, out: &RanOutput, now_ms: u64) -> Submit {
        Submit::new(
            &format!("{UNIT_RAN}/{}/{now_ms}", r.handle.name),
            &self.stream_for(r),
            r.event_kind_with(out),
        )
    }

    /// Every run the simulator's units ended since the last drain, as submissions.
    fn drain(&self) -> Vec<Submit> {
        let ends = self
            .completions
            .ended()
            .unwrap_or_else(|failed| failed.ends);
        self.submits(&ends)
    }
}

impl Source for UnitRanSource {
    fn name(&self) -> &str {
        &self.name
    }

    fn run(self: Box<Self>, tx: mpsc::Sender<Submit>) -> Running {
        Box::pin(async move {
            match &self.face {
                Face::Woken(waiter) => self.run_woken(waiter, tx).await,
                Face::Scripted(units) => self.run_scripted(units.next_end(), tx).await,
            }
        })
    }

    fn scripted(&mut self) -> Option<&mut dyn Scripted> {
        match self.face {
            Face::Scripted(_) => Some(self),
            Face::Woken(_) => None,
        }
    }
}

impl Scripted for UnitRanSource {
    fn next_at(&self) -> Option<u64> {
        match &self.face {
            Face::Scripted(u) => u.next_end_at(),
            Face::Woken(_) => None,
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
    use std::time::Duration;

    use super::*;
    use crate::units::{Exit, Units as _};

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

    /// A backend that counts its drains, and the looks a source takes before one on the loop.
    struct Drains {
        of: Arc<dyn UnitCompletions>,
        made: AtomicU64,
        looks: AtomicU64,
        each: Notify,
    }

    impl Drains {
        fn over(of: Arc<dyn UnitCompletions>) -> Arc<Self> {
            Arc::new(Drains {
                of,
                made: AtomicU64::new(0),
                looks: AtomicU64::new(0),
                each: Notify::new(),
            })
        }

        fn made(&self) -> u64 {
            self.made.load(Ordering::SeqCst)
        }

        fn looks(&self) -> u64 {
            self.looks.load(Ordering::SeqCst)
        }
    }

    impl UnitCompletions for Drains {
        fn kind(&self) -> &'static str {
            self.of.kind()
        }

        fn wake(&self) -> Result<Option<Wake>> {
            self.of.wake()
        }

        fn ran(&self) -> Result<Vec<UnitRan>> {
            self.of.ran()
        }

        fn settled(&self) -> bool {
            self.looks.fetch_add(1, Ordering::SeqCst);
            self.of.settled()
        }

        fn ended(&self) -> crate::units::Drained {
            let ended = self.of.ended();
            self.made.fetch_add(1, Ordering::SeqCst);
            self.each.notify_one();
            ended
        }
    }

    /// A backend with whatever wake it is given.
    struct Woke(fn() -> Result<Option<Wake>>);

    impl UnitCompletions for Woke {
        fn kind(&self) -> &'static str {
            "process"
        }

        fn wake(&self) -> Result<Option<Wake>> {
            (self.0)()
        }

        fn ran(&self) -> Result<Vec<UnitRan>> {
            Ok(Vec::new())
        }
    }

    fn real_face(completions: Arc<dyn UnitCompletions>) -> UnitRanSource {
        let clock = Arc::new(crate::ports::VirtualClock::new(0));
        UnitRanSource::polled("unit.ran", completions, clock).unwrap()
    }

    /// Ten seconds of tokio time in which the source drains nothing and submits nothing.
    async fn stays_still(drains: &Drains, rx: &mut mpsc::Receiver<Submit>) {
        let before = (drains.looks(), drains.made());
        tokio::time::sleep(Duration::from_secs(10)).await;
        assert_eq!((drains.looks(), drains.made()), before, "a drain on time");
        assert!(rx.try_recv().is_err(), "submitted with no end");
    }

    fn ran(s: &Submit) -> UnitRan {
        UnitRan::from_event_kind(&s.kind).expect("a unit.ran")
    }

    fn one_run(units: &ScriptedUnits, duration_ms: u64) -> crate::units::UnitHandle {
        units.script("sweep", duration_ms, Exit::Code(0));
        let spec = crate::units::UnitSpec {
            task: "sweep".into(),
            key: "k".into(),
            argv: vec!["x".into()],
            env: vec![],
            cwd: None,
        };
        units.start(&spec).unwrap()
    }

    #[test_id(tu7oku1)]
    #[tokio::test(start_paused = true)]
    async fn the_real_face_drains_at_start_and_then_only_on_its_backends_wake() {
        let clock = crate::ports::VirtualClock::new(0);
        let units = Arc::new(ScriptedUnits::new(Arc::new(clock.clone())));
        let first = one_run(&units, 10_000);
        units.stop(&first).unwrap();
        let drains = Drains::over(units.clone());
        let (tx, mut rx) = mpsc::channel(4);
        let running = tokio::spawn(Box::new(real_face(drains.clone())).run(tx));
        let got = rx.recv().await.expect("the drain at start");
        assert_eq!(ran(&got).handle, first);
        let h = one_run(&units, 500);
        stays_still(&drains, &mut rx).await;
        assert_eq!(drains.made(), 1, "the drain at start");
        clock.advance_to(500);
        units.detail(&h).unwrap();
        let got = rx.recv().await.expect("the run's end");
        assert_eq!(ran(&got).handle, h);
        stays_still(&drains, &mut rx).await;
        assert_eq!(drains.made(), 2);
        drop(rx);
        running.await.unwrap();
    }

    /// A real child, so `law-a-unit-test-calls-no-binary` does not hold here: the wake is the
    /// process backend's own.
    #[cfg(unix)]
    #[test_id(t4pbc78)]
    #[tokio::test(start_paused = true)]
    async fn a_process_units_end_is_submitted_on_its_wake_and_nothing_is_drained_before_it() {
        let units = Arc::new(crate::units::ProcessUnits::new(Arc::new(
            crate::ports::VirtualClock::new(0),
        )));
        let start = |key: &str| {
            units
                .start(&crate::units::UnitSpec {
                    task: "sweep".into(),
                    key: key.into(),
                    argv: vec!["sleep".into(), "30".into()],
                    env: vec![],
                    cwd: None,
                })
                .unwrap()
        };
        let first = start("first");
        units.stop(&first).unwrap();
        let drains = Drains::over(units.clone());
        let (tx, mut rx) = mpsc::channel(4);
        let running = tokio::spawn(Box::new(real_face(drains.clone())).run(tx));
        let got = rx.recv().await.expect("the drain at start");
        assert_eq!(ran(&got).handle, first);
        let h = start("second");
        stays_still(&drains, &mut rx).await;
        units.stop(&h).unwrap();
        let got = rx.recv().await.expect("the run's end");
        assert_eq!(ran(&got).handle, h);
        drop(rx);
        running.await.unwrap();
    }

    /// The scripted face, run as a task over a clock at 0, once it is waiting.
    async fn waiting_scripted_face() -> (
        crate::ports::VirtualClock,
        Arc<ScriptedUnits>,
        Arc<Drains>,
        mpsc::Receiver<Submit>,
    ) {
        let clock = crate::ports::VirtualClock::new(0);
        let units = Arc::new(ScriptedUnits::new(Arc::new(clock.clone())));
        let drains = Drains::over(units.clone());
        let mut source =
            UnitRanSource::scripted("unit.ran", units.clone(), Arc::new(clock.clone()));
        source.completions = drains.clone();
        let (tx, rx) = mpsc::channel(4);
        tokio::spawn(Box::new(source).run(tx));
        drains.each.notified().await;
        tokio::time::sleep(Duration::from_millis(1)).await;
        (clock, units, drains, rx)
    }

    #[test_id(tcvfquv)]
    #[tokio::test(start_paused = true)]
    async fn the_scripted_face_hears_a_run_started_after_it_began_waiting() {
        let (clock, units, drains, mut rx) = waiting_scripted_face().await;
        let h = one_run(&units, 500);
        stays_still(&drains, &mut rx).await;
        clock.advance_to(500);
        let got = rx.recv().await.expect("the run's end");
        assert_eq!(ran(&got).handle, h);
        stays_still(&drains, &mut rx).await;
    }

    #[test_id(thtx8ip)]
    #[tokio::test(start_paused = true)]
    async fn the_scripted_face_submits_a_stopped_run_with_no_time_advanced() {
        let (clock, units, _drains, mut rx) = waiting_scripted_face().await;
        let h = one_run(&units, 10_000);
        clock.advance_to(100);
        let at = tokio::time::Instant::now();
        units.stop(&h).unwrap();
        let got = ran(&rx.recv().await.expect("the run's end"));
        assert_eq!(at.elapsed(), Duration::ZERO, "heard on a timer");
        assert_eq!((got.exit, got.duration_ms), (Exit::Signal(15), 100));
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(rx.try_recv().is_err(), "submitted once");
    }

    #[test_id(t886oj6)]
    #[tokio::test]
    async fn a_backend_whose_wake_cannot_be_had_or_waited_on_refuses_the_source() {
        let failing: fn() -> Result<Option<Wake>> = || Err(RuntimeError::new("no descriptor left"));
        let unregistrable: fn() -> Result<Option<Wake>> = || {
            // epoll refuses a regular file.
            let file = std::fs::File::open(std::env::current_exe().unwrap()).unwrap();
            Ok(Some(Wake::Bus(BusWake {
                fd: file.into(),
                pending: Arc::default(),
            })))
        };
        for (wake, why) in [
            (failing, "no descriptor left"),
            (|| Ok(None), "it gives none"),
            (unregistrable, "cannot wait on the bus"),
        ] {
            let clock = Arc::new(crate::ports::VirtualClock::new(0));
            let refused = UnitRanSource::polled("unit.ran", Arc::new(Woke(wake)), clock);
            let line = refused.err().expect("refused").to_string();
            assert!(
                line.contains("source unit.ran")
                    && line.contains("process unit backend")
                    && line.contains(why),
                "{line}"
            );
        }
    }
}
