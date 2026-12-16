//! The wall-clock host: one tokio loop that owns the engine only between turns. A turn, and
//! every effect, runs on the offload pool; the loop awaits results, kicks and keeps time.
//! Work the pool refuses stays undone in the journal and is re-offered with a growing backoff.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use tokio::sync::{mpsc, oneshot, OwnedSemaphorePermit};

use crate::engine::{Engine, Executor, LateReturn, Outcome, PendingEffect, Spent};
use crate::event::{EffectSpec, EventKind};
use crate::offload::{self, Offloaded, Pool, Spill};
use crate::pools::{ClassPools, Deferred, EffectClass, PoolCaps};
use crate::ports::cpu_charge::{charging, Charge};
use crate::ports::{read_calls_since, thread_cpu_us, thread_read_calls, Clock, VirtualClock};
use crate::sources::{self, Source, Sources};
use crate::turnwait::{judge, Sample, Sampler, Wait};
use crate::wide::{Fields, WideSink};
use crate::{Result, RuntimeError};

/// How much engine time one turn spends on events before handing back.
pub const TURN_SLICE: Duration = Duration::from_secs(1);
/// A turn held longer than this leaves an overrun record.
pub const TURN_BUDGET: Duration = Duration::from_secs(5);
const BACKOFF_FIRST: Duration = Duration::from_millis(50);
const BACKOFF_MAX: Duration = Duration::from_secs(2);
const JOURNAL_BACKOFF_MAX: Duration = Duration::from_millis(500);

static JOURNAL_RETRIES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub trait EffectRunner: Send + Sync {
    /// Must be idempotent under `key`: a restart re-issues every effect that has no outcome.
    fn run(&self, key: &str, spec: &EffectSpec) -> std::result::Result<String, String>;

    /// [`run`](Self::run) for the effect `task` asked for; a runner that names its store calls
    /// by task overrides this.
    fn run_for_task(
        &self,
        _task: &str,
        key: &str,
        spec: &EffectSpec,
    ) -> std::result::Result<String, String> {
        self.run(key, spec)
    }

    /// The effector class whose cap `spec` runs under.
    fn class(&self, _spec: &EffectSpec) -> EffectClass {
        EffectClass::Host
    }
}

/// An event from outside the engine. `reply`, when set, hears `Ok` once the turn that handled the
/// event committed, `Err` when the engine or the store refused it. A dropped reply means the host
/// stopped before then.
pub struct Submit {
    pub id: String,
    pub stream: String,
    pub kind: EventKind,
    pub reply: Option<oneshot::Sender<std::result::Result<(), String>>>,
    /// Set only by [`Submit::fault`].
    pub fault: Option<String>,
}

impl Submit {
    pub fn new(id: &str, stream: &str, kind: EventKind) -> Self {
        Submit {
            id: id.into(),
            stream: stream.into(),
            kind,
            reply: None,
            fault: None,
        }
    }

    /// A source that can go no further. It is no event: the host takes nothing more, commits
    /// what it received before this and ends with `line`.
    pub fn fault(line: &str) -> Self {
        Submit {
            fault: Some(line.into()),
            ..Submit::new("", "", EventKind::new("", ""))
        }
    }

    /// The submission and the receiver that hears whether it was accepted.
    pub fn with_reply(
        id: &str,
        stream: &str,
        kind: EventKind,
    ) -> (Self, oneshot::Receiver<std::result::Result<(), String>>) {
        let (tx, rx) = oneshot::channel();
        (
            Submit {
                reply: Some(tx),
                ..Submit::new(id, stream, kind)
            },
            rx,
        )
    }
}

impl std::fmt::Debug for Submit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Submit")
            .field("id", &self.id)
            .field("stream", &self.stream)
            .field("kind", &self.kind)
            .field("reply", &self.reply.is_some())
            .finish()
    }
}

/// Queues `s`; its reply is answered when the turn handling it has committed, or at once if the store refuses it. A refusal is absorbed; a fault is returned, since it may clear on restart.
fn accept(engine: &mut Engine, s: Submit) -> Result<()> {
    if let Some(line) = s.fault {
        return Err(RuntimeError::new(line));
    }
    // loop-safe: accept runs on the offload pool (Host) or under virtual time (VirtualDriver), never on the loop thread
    let r = engine.submit(&s.id, &s.stream, s.kind);
    if let Some(reply) = s.reply {
        match &r {
            Ok(()) => engine.answer_on_commit(&s.id, reply),
            Err(e) => {
                let _ = reply.send(Err(e.to_string()));
            }
        }
    }
    match r {
        Err(e) if e.is_refused() => Ok(()),
        r => r,
    }
}

#[derive(Default)]
pub struct ServeOpts {
    /// Called at the top of every wake, on the loop's own thread, unless a handler is parked.
    pub kick: Option<Arc<dyn Fn() + Send + Sync>>,
    /// The longest the loop sleeps between wakes, so a kick is never later than this.
    pub max_sleep_ms: Option<u64>,
    /// Receives the loop's own records: long turns and offload spills. Must not block.
    pub sink: Option<Arc<dyn WideSink>>,
    /// The pool effects run on; the process-wide one when `None`. Engine turns never run
    /// here: each host gives its turns a worker of their own, so a pool full of long effects
    /// cannot hold the loop's turn.
    pub pool: Option<Arc<Pool>>,
    /// Called at the start of every turn, after the turn's submissions and outcomes are applied
    /// and before any handler runs: the one point where the engine is between ticks.
    pub before_turn: Option<TurnHook>,
    /// How long a turn may run before it leaves an overrun record; [`TURN_BUDGET`] when `None`.
    pub turn_budget: Option<Duration>,
    /// Reads what the turn thread is waiting on; without it a turn past `max_sleep_ms` is never kicked for.
    pub sampler: Option<Sampler>,
    /// The watchdog period: how long past `max_sleep_ms` a fault wait keeps the kick.
    pub watchdog_period_ms: Option<u64>,
}

/// See [`ServeOpts::before_turn`].
pub type TurnHook = Arc<dyn Fn(&mut Engine) + Send + Sync>;

enum Done {
    Started(String),
    Deferred(String, EffectClass),
    Outcome(String, Outcome, Spent),
    /// A runner written off at its deadline has returned: what it spent.
    Late(LateReturn),
    Spilled(String, Spill),
}

struct Turn {
    engine: Engine,
    subs: Vec<Submit>,
    done: Vec<Done>,
    in_flight: BTreeSet<String>,
    before: Option<TurnHook>,
}

struct TurnOut {
    engine: Engine,
    result: Result<()>,
    subs: Vec<Submit>,
    done: Vec<Done>,
    launch: Vec<PendingEffect>,
    next_timer_at: Option<u64>,
    more: bool,
}

/// Applies the turn's submissions and outcomes in order. On an error what it had not applied stays
/// in `t`, so a turn that is retried loses nothing; a submission that failed was answered.
fn apply(t: &mut Turn) -> Result<()> {
    let mut subs = std::mem::take(&mut t.subs).into_iter();
    while let Some(s) = subs.next() {
        let again = s
            .reply
            .is_none()
            .then(|| Submit::new(&s.id, &s.stream, s.kind.clone()));
        if let Err(e) = accept(&mut t.engine, s) {
            t.subs = again
                .filter(|_| e.is_cannot_tell())
                .into_iter()
                .chain(subs)
                .collect();
            return Err(e);
        }
    }
    let mut done = std::mem::take(&mut t.done).into_iter();
    while let Some(d) = done.next() {
        match d {
            Done::Started(key) => t.engine.note_attempt(&key),
            Done::Outcome(key, o, spent) => {
                t.engine.note_spent(&key, spent.clone());
                if let Err(e) = t.engine.complete(&key, o.clone()) {
                    // loop-safe: runs on the offload pool
                    t.done = std::iter::once(Done::Outcome(key, o, spent))
                        .chain(done)
                        .collect();
                    return Err(e);
                }
            }
            Done::Late(late) => t.engine.note_late_return(&late),
            Done::Deferred(key, class) => t.engine.note_deferred(&key, class.name()),
            Done::Spilled(..) => {}
        }
    }
    Ok(())
}

fn run_turn(mut t: Turn) -> TurnOut {
    let mut more = false;
    t.engine.steps().begin_turn();
    let result = apply(&mut t).and_then(|()| {
        if let Some(before) = &t.before {
            before(&mut t.engine);
        }
        more = t.engine.run_slice(TURN_SLICE.as_millis() as u64)?; // loop-safe: runs on the offload pool
        Ok(())
    });
    let launch: Vec<PendingEffect> = t
        .engine
        .pending_effects()
        .into_iter()
        .filter(|p| !t.in_flight.contains(&p.key))
        .collect();
    // The host now owns each of these until it starts: its deadline waits for the runner.
    for p in &launch {
        t.engine.note_queued(&p.key);
    }
    let next_timer_at = t.engine.next_timer_at();
    TurnOut {
        engine: t.engine,
        result,
        subs: t.subs,
        done: t.done,
        launch,
        next_timer_at,
        more,
    }
}

/// Runs until `submissions` closes and no effect is in flight, or until a [`Submit::fault`].
pub async fn serve(
    engine: Engine,
    clock: Arc<dyn Clock>,
    runner: Arc<dyn EffectRunner>,
    caps: impl Into<PoolCaps>,
    submissions: mpsc::Receiver<Submit>,
) -> Result<()> {
    serve_with(
        engine,
        clock,
        runner,
        caps,
        submissions,
        ServeOpts::default(),
    )
    .await
}

fn spill_record(s: &Spill) -> Fields {
    let mut f = Fields::new();
    f.insert("unit".into(), "offload.spill".into());
    f.insert("what".into(), s.what.into());
    f.insert("offload.depth".into(), s.depth.into());
    f.insert("offload.cap".into(), s.cap.into());
    f.insert(
        "offload.spilled_total".into(),
        offload::spilled_total(s.what).into(),
    );
    f
}

const SPENT_EVERY_MS: u64 = 60_000;

/// What the pool has spent outside effects, raised as the increase since the last record for
/// each name, at most once a minute per name.
#[derive(Default)]
struct SpentLedger {
    raised: BTreeMap<&'static str, (u64, u64, u64)>,
}

impl SpentLedger {
    fn due(&mut self, now_ms: u64) -> Vec<Fields> {
        let mut out = Vec::new();
        for what in offload::pool_spent_names() {
            let (reads, cpu) = offload::pool_spent(what);
            let (r0, c0, at) = self.raised.get(what).copied().unwrap_or((0, 0, 0));
            let waited =
                self.raised.contains_key(what) && now_ms.saturating_sub(at) < SPENT_EVERY_MS;
            if waited || (reads, cpu) == (r0, c0) {
                continue;
            }
            self.raised.insert(what, (reads, cpu, now_ms));
            let mut f = Fields::new();
            f.insert("unit".into(), "offload.spent".into());
            f.insert("what".into(), what.into());
            f.insert("offload.read_calls".into(), reads.saturating_sub(r0).into());
            f.insert("offload.cpu_us".into(), cpu.saturating_sub(c0).into());
            out.push(f);
        }
        out
    }
}

struct Running {
    handle: Offloaded<TurnOut>,
    began: tokio::time::Instant,
    overrun: bool,
    /// How long past `max_sleep` a fault has kept the kick; `None` while none has.
    excused_ms: Option<u64>,
    deadlined: bool,
}

fn wait_fields(
    f: &mut Fields,
    thread: Option<u64>,
    last: Option<&Sample>,
    excused_ms: Option<u64>,
) {
    let wait = last.map_or(Wait::Unread, Sample::wait);
    f.insert("turn.wait".into(), wait.name().into());
    if let Wait::Syscall(n) = wait {
        f.insert("turn.wait_syscall".into(), n.into());
    }
    if let Some(t) = thread.or(last.map(|s| s.thread)) {
        f.insert("turn.thread".into(), t.into());
    }
    if let Some(s) = last {
        f.insert("turn.major_faults".into(), s.major_faults.into());
    }
    f.insert("turn.excused_ms".into(), excused_ms.unwrap_or(0).into());
}

pub async fn serve_with(
    engine: Engine,
    clock: Arc<dyn Clock>,
    runner: Arc<dyn EffectRunner>,
    caps: impl Into<PoolCaps>,
    mut submissions: mpsc::Receiver<Submit>,
    opts: ServeOpts,
) -> Result<()> {
    let workers = opts.pool.clone().unwrap_or_else(Pool::global);
    // One turn runs at a time, so one worker and one slot are enough.
    let turns = Pool::new(1, 1);
    let engine = classified(engine, &runner);
    let busy = engine.busy();
    let steps = engine.steps();
    let budget = opts.turn_budget.unwrap_or(TURN_BUDGET);
    let max_sleep = opts.max_sleep_ms.map(Duration::from_millis);
    let pools = ClassPools::new(caps.into());
    let (done_tx, mut done_rx) = mpsc::unbounded_channel::<Done>();
    // Each effect in flight, with the stream (the task) that asked for it.
    let mut in_flight: BTreeMap<String, String> = BTreeMap::new();
    let mut engine = Some(engine);
    let mut running: Option<Running> = None;
    let (mut subs, mut done): (Vec<Submit>, Vec<Done>) = (vec![], vec![]);
    let mut open = true;
    let mut fault: Option<String> = None;
    // The last turn committed and left no event queued.
    let mut settled = false;
    let mut dirty = true;
    let mut next_timer: Option<u64> = None;
    let (mut backoff, mut retry_at) = (BACKOFF_FIRST, Instant::now());
    let mut journal_backoff = BACKOFF_FIRST;
    let period = opts.watchdog_period_ms.map(Duration::from_millis);
    let mut sampling: Option<Offloaded<Option<Sample>>> = None;
    let mut sample_due = true;
    let mut last_sample: Option<Sample> = None;
    let mut spent = SpentLedger::default();
    let emit = |f: Fields| {
        if let Some(s) = &opts.sink {
            s.emit(&f); // loop-safe: try_send, drops when full
        }
    };
    let back_off = |backoff: &mut Duration, retry_at: &mut Instant| {
        *retry_at = Instant::now() + *backoff;
        *backoff = (*backoff * 2).min(BACKOFF_MAX);
    };
    let spilled = |s: &Spill, backoff: &mut Duration, retry_at: &mut Instant| {
        emit(spill_record(s));
        back_off(backoff, retry_at);
    };
    let thread_of = || opts.sampler.as_ref().and_then(|s| s.probe.thread());
    let settle = |res: Option<Sample>, last: &mut Option<Sample>, running: &mut Option<Running>| {
        let (Some(k), Some(m), Some(p), Some(r)) =
            (&opts.kick, max_sleep, period, running.as_mut())
        else {
            *last = res.or(*last);
            return;
        };
        let held = busy.held_for();
        if held > m {
            let j = judge(last.as_ref(), res.as_ref(), held, m, p);
            if j.kick {
                r.excused_ms = Some(j.excused_ms);
                k();
            }
            if j.deadline && r.excused_ms.is_some() && !r.deadlined {
                r.deadlined = true;
                let mut f = Fields::new();
                f.insert("unit".into(), "loop.turn".into());
                f.insert("outcome".into(), "fault_deadline".into());
                f.insert(
                    "turn.elapsed_ms".into(),
                    (r.began.elapsed().as_millis() as u64).into(),
                );
                wait_fields(&mut f, thread_of(), res.as_ref(), r.excused_ms);
                emit(f);
            }
        }
        *last = res.or(*last);
    };
    loop {
        if let Some(k) = &opts.kick {
            if max_sleep.is_none_or(|m| busy.held_for() <= m) {
                k();
            }
        }
        if let (Some(s), Some(_), true) = (&opts.sampler, period, std::mem::take(&mut sample_due)) {
            if sampling.is_none() {
                let probe = s.probe.clone();
                sampling = s
                    .pool
                    .offload("turn.sample", None, move || probe.sample())
                    .ok();
            }
            if let Some(res) = sampling.as_mut().and_then(Offloaded::try_take) {
                sampling = None;
                settle(res.ok().flatten(), &mut last_sample, &mut running);
            }
        }
        if running.is_none() && next_timer.is_some_and(|t| t <= clock.now_ms()) {
            dirty = true;
        }
        let wakes = |done: &[Done]| {
            done.iter()
                .any(|d| !matches!(d, Done::Deferred(..) | Done::Started(_)))
        };
        if let Some(e) = engine.take_if(|_| {
            running.is_none()
                && (dirty || !subs.is_empty() || wakes(&done))
                && Instant::now() >= retry_at
        }) {
            while let Ok(d) = done_rx.try_recv() {
                absorb(&d, &mut in_flight, &mut backoff, &mut retry_at, &spilled);
                done.push(d);
            }
            let turn = Turn {
                engine: e,
                subs: std::mem::take(&mut subs),
                done: std::mem::take(&mut done),
                in_flight: in_flight.keys().cloned().collect(),
                before: opts.before_turn.clone(),
            };
            let slot = Arc::new(Mutex::new(Some(turn)));
            let s = slot.clone();
            let probe = opts.sampler.as_ref().map(|s| s.probe.clone());
            let job = move || {
                if let Some(p) = &probe {
                    p.turn_started();
                }
                run_turn(
                    s.lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .take()
                        .expect("the turn is put in the slot before it is offered"),
                )
            }; // loop-safe: the slot is uncontended; the pool takes it after the offer
            match turns.offload("engine.turn", None, job) {
                Ok(handle) => {
                    backoff = BACKOFF_FIRST;
                    dirty = false;
                    last_sample = None;
                    running = Some(Running {
                        handle,
                        began: tokio::time::Instant::now(),
                        overrun: false,
                        excused_ms: None,
                        deadlined: false,
                    });
                }
                Err(sp) => {
                    let t = slot
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .take()
                        .expect("a refused turn never ran"); // loop-safe: the job never ran, so nothing holds the slot
                    (engine, subs, done) = (Some(t.engine), t.subs, t.done);
                    spilled(&sp, &mut backoff, &mut retry_at);
                }
            }
        }
        if running.is_none() && subs.is_empty() && settled {
            if let Some(line) = fault.take() {
                return Err(RuntimeError::new(line));
            }
        }
        if !open
            && fault.is_none()
            && in_flight.is_empty()
            && running.is_none()
            && subs.is_empty()
            && !wakes(&done)
            && !dirty
        {
            return Ok(());
        }
        let now = Instant::now();
        let mut wait = next_timer
            .filter(|_| running.is_none())
            .map_or(Duration::from_secs(3600), |t| {
                Duration::from_millis(t.saturating_sub(clock.now_ms()))
            });
        if let Some(m) = max_sleep {
            wait = wait.min(m);
        }
        if let Some(r) = &running {
            if !r.overrun {
                wait = wait
                    .min((r.began + budget).saturating_duration_since(tokio::time::Instant::now()));
            }
        } else if dirty || !subs.is_empty() || wakes(&done) {
            wait = wait.min(retry_at.saturating_duration_since(now));
        }
        let mut from_sample = false;
        tokio::select! {
            res = async { (&mut sampling.as_mut().expect("guarded")).await }, if sampling.is_some() => {
                from_sample = true;
                sampling = None;
                settle(res.ok().flatten(), &mut last_sample, &mut running);
            }
            s = submissions.recv(), if open => match s {
                Some(Submit { fault: Some(line), .. }) => {
                    fault = Some(line);
                    open = false;
                }
                Some(s) => subs.push(s),
                None => open = false,
            },
            Some(d) = done_rx.recv() => {
                absorb(&d, &mut in_flight, &mut backoff, &mut retry_at, &spilled);
                if !matches!(d, Done::Started(_)) {
                    dirty = true;
                }
                done.push(d);
            }
            res = async { (&mut running.as_mut().expect("guarded").handle).await }, if running.is_some() => {
                let r = running.take().expect("guarded");
                let out = res.map_err(|e| RuntimeError::new(format!("engine turn: {e}")))?;
                for f in spent.due(clock.now_ms()) {
                    emit(f);
                }
                let mut f = Fields::new();
                if r.overrun {
                    f.insert("unit".into(), "loop.turn".into());
                    f.insert("outcome".into(), (if out.result.is_ok() { "ok" } else { "error" }).into());
                    f.insert("turn.elapsed_ms".into(), (r.began.elapsed().as_millis() as u64).into());
                    wait_fields(&mut f, thread_of(), last_sample.as_ref(), r.excused_ms);
                    if let Some((name, ran)) = steps.longest() {
                        f.insert("turn.longest_step".into(), name.into());
                        f.insert("turn.longest_step_ms".into(), (ran.as_millis() as u64).into());
                    }
                    emit(f);
                }
                let retry = match out.result {
                    Err(e) if e.is_cannot_tell() => Some(e),
                    r => {
                        r?;
                        journal_backoff = BACKOFF_FIRST;
                        None
                    }
                };
                if let Some(e) = &retry {
                    subs.extend(out.subs);
                    done.extend(out.done);
                    dirty = true;
                    retry_at = Instant::now() + journal_backoff;
                    let mut f = Fields::new();
                    f.insert("unit".into(), "journal.retry".into());
                    f.insert("journal.retries_total".into(), (JOURNAL_RETRIES.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1).into());
                    f.insert("journal.retry_in_ms".into(), (journal_backoff.as_millis() as u64).into());
                    f.insert("error".into(), e.0.as_str().into());
                    emit(f);
                    journal_backoff = (journal_backoff * 2).min(JOURNAL_BACKOFF_MAX);
                }
                for p in out.launch {
                    let class = runner.class(&p.spec);
                    let mine = in_flight.values().filter(|s| **s == p.stream.0).count();
                    if mine >= task_fan_out(pools.cap(class)) {
                        // Held back unrefused: one of the task's own outcomes wakes the next offer.
                        continue;
                    }
                    match pools.try_take(class) {
                        Ok(permit) => {
                            in_flight.insert(p.key.clone(), p.stream.0.clone());
                            launch_effect(&workers, permit, &runner, &done_tx, p);
                        }
                        Err(d) => {
                            emit(deferred_record(&p, &d, pools.deferred_total(d.class)));
                            done.push(Done::Deferred(p.key.clone(), d.class));
                        }
                    }
                }
                settled = retry.is_none() && !out.more;
                dirty |= out.more;
                next_timer = out.next_timer_at;
                engine = Some(out.engine);
            }
            _ = tokio::time::sleep(wait) => {
                if let Some(r) = running.as_mut() {
                    if !r.overrun && r.began.elapsed() >= budget {
                        r.overrun = true;
                        let mut f = Fields::new();
                        f.insert("unit".into(), "loop.turn".into());
                        f.insert("outcome".into(), "overrun".into());
                        f.insert("turn.elapsed_ms".into(), (r.began.elapsed().as_millis() as u64).into());
                        f.insert("handler.in_flight".into(), (busy.held_for() > Duration::ZERO).into());
                        wait_fields(&mut f, thread_of(), last_sample.as_ref(), r.excused_ms);
                        if let Some(step) = steps.now() {
                            f.insert("turn.step".into(), step.name.into());
                            if !step.of.is_empty() {
                                f.insert("turn.step_of".into(), step.of.as_str().into());
                            }
                            f.insert("turn.step_ms".into(), (step.ran.as_millis() as u64).into());
                        }
                        emit(f);
                    }
                }
            }
        }
        sample_due = !from_sample;
    }
}

fn absorb(
    d: &Done,
    in_flight: &mut BTreeMap<String, String>,
    backoff: &mut Duration,
    retry_at: &mut Instant,
    spilled: &impl Fn(&Spill, &mut Duration, &mut Instant),
) {
    match d {
        Done::Started(_) => *backoff = BACKOFF_FIRST,
        Done::Deferred(..) | Done::Late(..) => {}
        Done::Outcome(key, ..) => {
            in_flight.remove(key);
        }
        Done::Spilled(key, sp) => {
            in_flight.remove(key);
            spilled(sp, backoff, retry_at);
        }
    }
}

/// The most effects one task may have in flight in a class of cap `cap`: half of it, at least
/// one, so a task fanning out one effect per item (sweep.archive stores one per transcript)
/// leaves the rest of the class to the others. The rest stay pending and are offered again as
/// the task's own effects finish.
pub fn task_fan_out(cap: usize) -> usize {
    (cap / 2).max(1)
}

/// The engine reports each effect under the class the runner gives it.
fn classified(engine: Engine, runner: &Arc<dyn EffectRunner>) -> Engine {
    let r = runner.clone();
    engine.with_classifier(Arc::new(move |spec: &EffectSpec| {
        r.class(spec).name().to_string()
    }))
}

/// A class at its cap refused `p`. It stays pending and is offered again when a slot frees: any outcome starts a turn.
fn deferred_record(p: &PendingEffect, d: &Deferred, total: u64) -> Fields {
    let mut f = Fields::new();
    f.insert("unit".into(), "effect.deferred".into());
    f.insert("task".into(), p.stream.0.as_str().into());
    f.insert("effect".into(), p.spec.name.as_str().into());
    f.insert("class".into(), d.class.name().into());
    f.insert("class.in_use".into(), d.in_use.into());
    f.insert("class.cap".into(), d.cap.into());
    f.insert("class.deferred_total".into(), total.into());
    f.insert(
        "waits_for".into(),
        format!("{}.slot", d.class.name()).into(),
    );
    f
}

/// Runs `p` on `workers` under `permit`. Its deadline counts from the moment a worker starts the
/// runner, so time spent queued for a worker is not charged to it. The permit is given back when
/// the runner returns or when the deadline writes it off, whichever is first: a runner still
/// stuck past its deadline no longer holds its class's capacity.
fn launch_effect(
    workers: &Arc<Pool>,
    permit: OwnedSemaphorePermit,
    runner: &Arc<dyn EffectRunner>,
    tx: &mpsc::UnboundedSender<Done>,
    p: PendingEffect,
) {
    let (workers, runner, tx) = (workers.clone(), runner.clone(), tx.clone());
    let deadline = Duration::from_millis(p.spec.deadline_ms);
    let permit = Arc::new(Mutex::new(Some(permit)));
    let started = spira_config::bounded::Tally::for_effect(p.task.as_str(), &p.spec.name);
    let cpu = Arc::new(OnceLock::new());
    let read_calls = Arc::new(OnceLock::new());
    tokio::spawn(async move {
        let outcome = async {
            let (r, k, spec, held, task) = (
                runner,
                p.key.clone(),
                p.spec.clone(),
                permit.clone(),
                p.task.clone(),
            );
            let (began_tx, began) = oneshot::channel::<()>();
            let (job_tally, job_cpu, job_reads) =
                (started.clone(), cpu.clone(), read_calls.clone());
            let carried = Charge::default();
            let job = move || {
                let _ = began_tx.send(());
                let reads_before = thread_read_calls();
                let before = thread_cpu_us();
                let out = charging(carried.clone(), || {
                    spira_config::bounded::in_tally(Some(job_tally), || {
                        r.run_for_task(&task, &k, &spec)
                    })
                });
                if let (Some(before), Some(after)) = (before, thread_cpu_us()) {
                    let _ = job_cpu.set(after.saturating_sub(before) + carried.take());
                }
                if let Some(own) = reads_before.and_then(read_calls_since) {
                    let _ = job_reads.set(own + carried.take_read_calls());
                }
                drop(held.lock().unwrap_or_else(|e| e.into_inner()).take()); // loop-safe: runs on the offload pool; the lock is held only to take the permit
                out
            };
            let mut h = match workers.offload("effect", None, job) {
                Ok(h) => h,
                Err(sp) => {
                    drop(permit.lock().unwrap_or_else(|e| e.into_inner()).take()); // loop-safe: the job never ran, so nothing else holds the lock
                    let _ = tx.send(Done::Spilled(p.key.clone(), sp));
                    return None;
                }
            };
            // A job dropped unrun answers `h` with an error at once, so this wait always ends.
            let _ = began.await;
            let _ = tx.send(Done::Started(p.key.clone()));
            Some(match tokio::time::timeout(deadline, &mut h).await {
                Err(_) => {
                    drop(permit.lock().unwrap_or_else(|e| e.into_inner()).take()); // loop-safe: uncontended except for the instant the runner returns
                    (Outcome::TimedOut, Some(h))
                }
                Ok(Ok(Ok(d))) => (Outcome::Succeeded(d), None),
                Ok(Ok(Err(e))) => (Outcome::Failed(e), None),
                Ok(Err(e)) => (Outcome::Failed(format!("effect task: {e}")), None),
            })
        }
        .await;
        if let Some((outcome, overrunning)) = outcome {
            let children = started.close(); // loop-safe: its lock is held only to take or add a count
            let late = overrunning.map(|h| {
                (
                    h,
                    LateReturn {
                        key: p.key.clone(),
                        task: p.task.clone(),
                        effect: p.spec.name.clone(),
                        effect_key: p.spec.key.clone(),
                        cpu_us: None,
                        read_calls: None,
                    },
                )
            });
            let _ = tx.send(Done::Outcome(
                p.key,
                outcome,
                Spent {
                    children,
                    cpu_us: cpu.get().copied(),
                    read_calls: read_calls.get().copied(),
                },
            ));
            if let Some((h, late)) = late {
                let _ = h.await;
                let _ = tx.send(Done::Late(LateReturn {
                    cpu_us: cpu.get().copied(),
                    read_calls: read_calls.get().copied(),
                    ..late
                }));
            }
        }
    });
}

/// Which timeline the host runs on. `Wall` is the tokio loop above. `Virtual` jumps the clock
/// to the next timer or source time and answers every effect synchronously through the runner,
/// so the same registrations and the same runner (with doubles in it) run under either.
pub enum Driver {
    Wall(Arc<dyn Clock>),
    Virtual { clock: VirtualClock, until_ms: u64 },
}

/// Runs `engine` on `driver`. Under `Wall`, `sources` are started as tasks on this runtime and
/// submit beside `submissions`; it returns once both are closed and nothing is in flight.
/// Under `Virtual` it returns at `until_ms`, having taken whatever `submissions` held at each
/// step: virtual time does not wait for the wall.
pub async fn drive(
    driver: Driver,
    engine: Engine,
    runner: Arc<dyn EffectRunner>,
    caps: impl Into<PoolCaps>,
    mut submissions: mpsc::Receiver<Submit>,
    sources: Sources,
    opts: ServeOpts,
) -> Result<()> {
    match driver {
        Driver::Wall(clock) => {
            if sources.is_empty() {
                return serve_with(engine, clock, runner, caps, submissions, opts).await;
            }
            let (tx, rx) = mpsc::channel(SOURCE_QUEUE);
            let _sources = sources.start(tx.clone());
            tokio::spawn(async move {
                while let Some(s) = submissions.recv().await {
                    if tx.send(s).await.is_err() {
                        return;
                    }
                }
            });
            serve_with(engine, clock, runner, caps, rx, opts).await
        }
        Driver::Virtual { clock, until_ms } => {
            let mut v = VirtualDriver::new(engine, clock, runner).with_sources(sources)?;
            loop {
                while let Ok(s) = submissions.try_recv() {
                    v.submit(s)?;
                }
                if !v.step(until_ms)? {
                    return Ok(());
                }
            }
        }
    }
}

/// The bound on submissions queued between the sources and the wall-clock loop.
pub const SOURCE_QUEUE: usize = 256;

/// One virtual instant's work is refused past this many effect rounds: a handler answering
/// every outcome with a new effect never lets virtual time move.
pub const SETTLE_LIMIT: usize = 10_000;

/// The virtual-time host: no threads, no sleeps, no pool. Effects run in key order on the
/// caller's thread, so one seed and one script give one trace.
pub struct VirtualDriver {
    engine: Engine,
    clock: VirtualClock,
    runner: Arc<dyn EffectRunner>,
    sources: Vec<Box<dyn Source>>,
    held: BTreeSet<String>,
    programs: Option<Arc<dyn crate::programs::Programs>>,
    withheld: BTreeSet<String>,
    effects_run: u64,
    instants: u64,
    sink: Option<Arc<dyn WideSink>>,
    spent: SpentLedger,
}

impl VirtualDriver {
    pub fn new(engine: Engine, clock: VirtualClock, runner: Arc<dyn EffectRunner>) -> Self {
        let engine = classified(engine, &runner);
        VirtualDriver {
            engine,
            clock,
            runner,
            sources: Vec::new(),
            held: BTreeSet::new(),
            programs: None,
            withheld: BTreeSet::new(),
            effects_run: 0,
            instants: 0,
            sink: None,
            spent: SpentLedger::default(),
        }
    }

    /// Answers the effects that are messages to these programs with them, not with the runner. An
    /// answer they withhold leaves the effect pending and the clock where it is: it is asked again
    /// at every settle.
    pub fn with_programs(mut self, programs: Arc<dyn crate::programs::Programs>) -> Self {
        self.programs = Some(programs);
        self
    }

    /// The messages still waiting for an answer.
    pub fn withheld(&self) -> Vec<String> {
        self.withheld.iter().cloned().collect()
    }

    /// Refuses a set holding any source that reads the real world.
    pub fn with_sources(mut self, sources: Sources) -> Result<Self> {
        self.sources.extend(sources.into_scripted()?);
        Ok(self)
    }

    /// Receives the records the wall-clock loop would: here, the pool's spend outside effects.
    pub fn with_sink(mut self, sink: Arc<dyn WideSink>) -> Self {
        self.sink = Some(sink);
        self
    }

    /// Effects with these names are left pending for the caller to complete; the runner never sees them.
    pub fn with_held(mut self, names: impl IntoIterator<Item = String>) -> Self {
        self.held.extend(names);
        self
    }

    pub fn engine(&self) -> &Engine {
        &self.engine
    }

    pub fn engine_mut(&mut self) -> &mut Engine {
        &mut self.engine
    }

    pub fn into_engine(self) -> Engine {
        self.engine
    }

    pub fn clock(&self) -> &VirtualClock {
        &self.clock
    }

    /// Effects and probes answered by the runner so far.
    pub fn effects_run(&self) -> u64 {
        self.effects_run
    }

    /// Instants the clock has been moved to by `step`.
    pub fn instants(&self) -> u64 {
        self.instants
    }

    pub fn submit(&mut self, s: Submit) -> Result<()> {
        accept(&mut self.engine, s)
    }

    /// Runs the engine and answers every pending effect until none is left at this instant.
    pub fn settle(&mut self) -> Result<()> {
        let settled = self.settle_effects();
        if let Some(sink) = &self.sink {
            for f in self.spent.due(self.clock.now_ms()) {
                sink.emit(&f);
            }
        }
        settled
    }

    fn settle_effects(&mut self) -> Result<()> {
        self.withheld.clear();
        for _ in 0..SETTLE_LIMIT {
            // loop-safe: VirtualDriver runs under virtual time (sim and tests); it has no event loop
            self.engine.run_until_idle()?;
            let pending: Vec<PendingEffect> = self
                .engine
                .pending_effects()
                .into_iter()
                .filter(|p| !self.held.contains(&p.spec.name) && !self.withheld.contains(&p.key))
                .collect();
            if pending.is_empty() {
                return Ok(());
            }
            for p in pending {
                self.engine.note_attempt(&p.key);
                let message = self
                    .programs
                    .as_deref()
                    .and_then(|l| crate::programs::route(l, &p.spec, self.clock.now_ms()));
                let outcome = match (&self.programs, message) {
                    (Some(link), Some(m)) => match link.ask(&m) {
                        crate::programs::Reply::Answered(d) => Outcome::Succeeded(d),
                        crate::programs::Reply::Failed(e) => Outcome::Failed(e),
                        crate::programs::Reply::Withheld => {
                            self.withheld.insert(p.key.clone());
                            continue;
                        }
                    },
                    _ => match self.runner.run_for_task(&p.task, &p.key, &p.spec) {
                        Ok(d) => Outcome::Succeeded(d),
                        Err(e) => Outcome::Failed(e),
                    },
                };
                self.effects_run += 1;
                // loop-safe: VirtualDriver runs under virtual time (sim and tests); it has no event loop
                self.engine.complete(&p.key, outcome)?;
            }
        }
        Err(RuntimeError::new(format!(
            "virtual time {} did not settle within {SETTLE_LIMIT} effect rounds",
            self.clock.now_ms()
        )))
    }

    fn deliver_due(&mut self) -> Result<()> {
        let now = self.clock.now_ms();
        let mut due = Vec::new();
        for s in self.sources.iter_mut() {
            if let Some(x) = s.scripted() {
                due.extend(x.take_due(now));
            }
        }
        if let Some(programs) = &self.programs {
            due.extend(programs.take_published(now).into_iter().map(|(_, p)| {
                Submit::new(&p.id, &p.stream, crate::EventKind::new(&p.tag, &p.body))
            }));
        }
        for s in due {
            accept(&mut self.engine, s)?;
        }
        Ok(())
    }

    /// Settles now, moves the clock to the next timer or source time at or before `limit_ms`
    /// and settles there. `false` once nothing is due by then; the clock is left at `limit_ms`,
    /// or where it is while an answer is withheld.
    pub fn step(&mut self, limit_ms: u64) -> Result<bool> {
        self.deliver_due()?;
        self.settle()?;
        if !self.withheld.is_empty() {
            return Ok(false);
        }
        let now = self.clock.now_ms();
        let next = [
            self.engine.next_timer_at(),
            sources::next_at(&mut self.sources),
            self.programs.as_deref().and_then(|p| p.published_at()),
        ]
        .into_iter()
        .flatten()
        .min();
        let more = matches!(next, Some(t) if t <= limit_ms && now < limit_ms);
        self.instants += u64::from(more);
        self.clock.advance_to(match next {
            Some(t) if more => t.max(now + 1),
            _ => limit_ms,
        });
        self.deliver_due()?;
        self.settle()?;
        Ok(more)
    }

    pub fn run_until(&mut self, limit_ms: u64) -> Result<()> {
        while self.step(limit_ms)? {}
        Ok(())
    }
}

#[cfg(test)]
mod fan_out_tests {
    use super::task_fan_out;

    #[test_id(tdzvr57)]
    #[test]
    fn a_task_holds_half_its_class_and_at_least_one() {
        assert_eq!([0, 1, 2, 4, 5].map(task_fan_out), [1, 1, 1, 2, 2]);
    }
}

#[cfg(test)]
mod store_changed_tests {
    use std::sync::Arc;

    use super::*;
    use crate::changes::{Changes, ScriptedChanges};
    use crate::sources::ScriptedStoreChanges;
    use crate::{
        Command, Ctx, Event, EventKindTag, Handler, MemJournal, Projection, Registration,
        StoreChanged, STORE_CHANGED, STORE_STREAM,
    };

    struct Watcher(Arc<std::sync::Mutex<Vec<StoreChanged>>>);
    impl Handler for Watcher {
        fn interests(&self) -> &[EventKindTag] {
            &[STORE_CHANGED]
        }
        fn handle(&self, _: &Ctx, _: &Projection, ev: &Event) -> Vec<Command> {
            self.0
                .lock()
                .unwrap()
                .extend(StoreChanged::parse(&ev.kind.body));
            vec![]
        }
    }

    struct NoEffects;
    impl EffectRunner for NoEffects {
        fn run(&self, _: &str, _: &crate::EffectSpec) -> std::result::Result<String, String> {
            Ok(String::new())
        }
    }

    #[test_id(tbgidwj)]
    #[test]
    fn a_swallowed_store_change_advances_the_table_and_reaches_no_handler_and_no_journal() {
        let (journal, clock) = (MemJournal::new(), VirtualClock::new(0));
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let engine = Engine::open(
            journal.clone(),
            Arc::new(clock.clone()),
            vec![Registration::new("watcher", Watcher(seen.clone()))],
            1,
        )
        .unwrap();
        let changes = Arc::new(ScriptedChanges::default());
        let entry = |rev| StoreChanged {
            rev,
            keys: vec![format!("lifecycle/sp-{rev}")],
            reload: false,
            ..Default::default()
        };
        let script = vec![(1_000, entry(5)), (2_000, entry(7))];
        let mut sources = Sources::default();
        sources
            .register(Box::new(
                ScriptedStoreChanges::new(Arc::new(clock.clone()), changes.clone(), script)
                    .swallowing(1),
            ))
            .unwrap();
        let mut v = VirtualDriver::new(engine, clock.clone(), Arc::new(NoEffects))
            .with_sources(sources)
            .unwrap();
        assert_eq!(changes.rev(), None);
        v.run_until(2_000).unwrap();
        assert_eq!(
            seen.lock()
                .unwrap()
                .iter()
                .map(|c| c.rev)
                .collect::<Vec<_>>(),
            [5]
        );
        assert_eq!(changes.rev(), Some(7));
        assert!(
            journal.log().iter().all(|e| e.stream.0 != STORE_STREAM),
            "a store change is never journaled"
        );
    }
}

#[cfg(test)]
mod spent_tests {
    use super::*;
    use crate::{MemJournal, Registration, Value};

    struct NoEffects;
    impl EffectRunner for NoEffects {
        fn run(&self, _: &str, _: &crate::EffectSpec) -> std::result::Result<String, String> {
            Ok(String::new())
        }
    }

    #[derive(Default)]
    struct Records(Mutex<Vec<Fields>>);
    impl WideSink for Records {
        fn emit(&self, f: &Fields) {
            self.0.lock().unwrap().push(f.clone());
        }
    }

    fn spent_for(r: &Records, what: &str) -> Vec<Fields> {
        let all = r.0.lock().unwrap();
        all.iter()
            .filter(|f| {
                f.get("unit") == Some(&"offload.spent".into())
                    && f.get("what") == Some(&what.into())
            })
            .cloned()
            .collect()
    }

    #[test_id(tsp3nt1)]
    #[test]
    fn a_turn_after_pool_work_raises_one_spent_event_with_the_increase_and_a_quiet_turn_none() {
        let d = testkit::TempDir::new("host-spent");
        let file = d.path().join("f");
        std::fs::write(&file, "x").unwrap();
        let clock = VirtualClock::new(0);
        let engine = Engine::open(
            MemJournal::new(),
            Arc::new(clock.clone()),
            Vec::<Registration>::new(),
            1,
        )
        .unwrap();
        let records = Arc::new(Records::default());
        let mut v = VirtualDriver::new(engine, clock.clone(), Arc::new(NoEffects))
            .with_sink(records.clone());
        v.step(1_000).unwrap();
        let before = offload::pool_spent("t.host_reader").0;
        let pool = Pool::new(1, 4);
        let job = move || {
            for _ in 0..50 {
                let _ = std::fs::read(&file);
            }
        };
        let mut h = pool.offload("t.host_reader", None, job).unwrap();
        while h.try_take().is_none() {
            std::thread::yield_now();
        }
        let gained = offload::pool_spent("t.host_reader").0 - before;
        v.step(2_000).unwrap();
        let got = spent_for(&records, "t.host_reader");
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(
            got[0].get("offload.read_calls"),
            Some(&Value::Int(gained as i64))
        );
        assert!(gained >= 50);
        clock.advance_to(70_000);
        v.step(80_000).unwrap();
        assert_eq!(
            spent_for(&records, "t.host_reader").len(),
            1,
            "no new pool work, no new event"
        );
    }

    #[test_id(tsp5erv)]
    #[tokio::test]
    async fn the_wall_clock_loop_raises_a_spent_event_after_a_turn_that_follows_pool_work() {
        let d = testkit::TempDir::new("serve-spent");
        let file = d.path().join("f");
        std::fs::write(&file, "x").unwrap();
        let job = move || {
            for _ in 0..50 {
                let _ = std::fs::read(&file);
            }
        };
        block_pool_job("t.serve_reader", job);
        let engine = Engine::open(
            MemJournal::new(),
            Arc::new(VirtualClock::new(0)),
            Vec::<Registration>::new(),
            1,
        )
        .unwrap();
        let records = Arc::new(Records::default());
        let (tx, rx) = mpsc::channel(1);
        drop(tx);
        let opts = ServeOpts {
            sink: Some(records.clone()),
            ..ServeOpts::default()
        };
        serve_with(
            engine,
            Arc::new(VirtualClock::new(0)),
            Arc::new(NoEffects),
            PoolCaps::default(),
            rx,
            opts,
        )
        .await
        .unwrap();
        let got = spent_for(&records, "t.serve_reader");
        assert_eq!(got.len(), 1, "{got:?}");
    }

    fn block_pool_job(what: &'static str, job: impl FnOnce() + Send + 'static) {
        let mut h = Pool::new(1, 4).offload(what, None, job).unwrap();
        while h.try_take().is_none() {
            std::thread::yield_now();
        }
    }
}

#[cfg(test)]
mod fault_wait_tests {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Condvar;

    use super::*;
    use crate::offload::{Busy, Jobs, Run};
    use crate::turnwait::{Syscall, TurnProbe};
    use crate::{Command, Ctx, Event, EventKindTag, Handler, MemJournal, Projection, Registration};

    const MAX_SLEEP_MS: u64 = 1_000;
    const PERIOD_MS: u64 = 20_000;
    const RELEASE_AT: Duration = Duration::from_millis(40_000);

    /// `(entered, open)`: the handler has begun, and may return.
    #[derive(Default)]
    struct Gate(Mutex<(bool, bool)>, Condvar);
    impl Gate {
        fn open(&self) {
            self.0.lock().unwrap().1 = true;
            self.1.notify_all();
        }
        fn enter_and_hold(&self) {
            let mut st = self.0.lock().unwrap();
            st.0 = true;
            self.1.notify_all();
            while !st.1 {
                st = self.1.wait(st).unwrap();
            }
        }
        fn await_entered(&self) {
            let st = self.0.lock().unwrap();
            // clock-safe: caps the wait for the handler's own signal
            let _ = self
                .1
                .wait_timeout_while(st, Duration::from_secs(5), |st| !st.0)
                .unwrap();
        }
    }

    struct Held(Arc<Gate>);
    impl Handler for Held {
        fn interests(&self) -> &[EventKindTag] {
            &["held"]
        }
        fn handle(&self, _: &Ctx, _: &Projection, _: &Event) -> Vec<Command> {
            self.0.enter_and_hold();
            vec![]
        }
    }

    #[derive(Default)]
    struct Inline(tokio::sync::Notify);
    impl Jobs for Inline {
        fn room(&self) -> &tokio::sync::Notify {
            &self.0
        }
        fn submit(&self, _: &'static str, run: Run) -> std::result::Result<(), usize> {
            run()();
            Ok(())
        }
        fn cap(&self) -> usize {
            1
        }
    }

    struct Script {
        busy: Arc<Busy>,
        gate: Arc<Gate>,
        now_ms: Arc<AtomicU64>,
        calls: AtomicU64,
        turns: AtomicU64,
        sample: fn(u64, Duration) -> Option<Sample>,
    }
    impl TurnProbe for Script {
        fn turn_started(&self) {
            self.turns.fetch_add(1, Ordering::SeqCst);
        }
        fn sample(&self) -> Option<Sample> {
            self.now_ms.fetch_add(MAX_SLEEP_MS, Ordering::SeqCst);
            // Virtual time runs ahead of the real thread: hold the loop until the handler is in.
            // The first turn is empty; the submitted event is in the second.
            if self.turns.load(Ordering::SeqCst) >= 2 {
                self.gate.await_entered();
            }
            if self.busy.held_for() >= RELEASE_AT {
                self.gate.open();
            }
            (self.sample)(
                self.calls.fetch_add(1, Ordering::SeqCst),
                self.busy.held_for(),
            )
        }
    }

    struct NoEffects;
    impl EffectRunner for NoEffects {
        fn run(&self, _: &str, _: &crate::EffectSpec) -> std::result::Result<String, String> {
            Ok(String::new())
        }
    }

    #[derive(Default)]
    struct Records(Mutex<Vec<Fields>>);
    impl WideSink for Records {
        fn emit(&self, f: &Fields) {
            self.0.lock().unwrap().push(f.clone());
        }
    }

    fn sample(state: char, syscall: Syscall, cpu: u64, faults: u64) -> Option<Sample> {
        Some(Sample {
            thread: 77,
            state,
            major_faults: faults,
            cpu_ticks: cpu,
            syscall,
        })
    }

    /// The kicks that came while the handler had been held past `max_sleep`, and the loop's records.
    async fn run(sample_at: fn(u64, Duration) -> Option<Sample>) -> (Vec<Duration>, Vec<Fields>) {
        let now_ms = Arc::new(AtomicU64::new(0));
        let busy = {
            let now_ms = now_ms.clone();
            Arc::new(Busy::reading(move || {
                Duration::from_millis(now_ms.load(Ordering::SeqCst))
            }))
        };
        let gate = Arc::new(Gate::default());
        let engine = Engine::open(
            MemJournal::new(),
            Arc::new(VirtualClock::new(0)),
            vec![Registration::new("held", Held(gate.clone()))],
            1,
        )
        .unwrap()
        .with_busy(busy.clone());
        let kicks = Arc::new(Mutex::new(Vec::new()));
        let kick: Arc<dyn Fn() + Send + Sync> = {
            let (kicks, busy) = (kicks.clone(), busy.clone());
            Arc::new(move || kicks.lock().unwrap().push(busy.held_for()))
        };
        let records = Arc::new(Records::default());
        let probe = Script {
            busy,
            gate,
            now_ms,
            calls: AtomicU64::new(0),
            turns: AtomicU64::new(0),
            sample: sample_at,
        };
        let (tx, rx) = mpsc::channel(1);
        tx.send(Submit::new("e1", "s1", EventKind::new("held", "x")))
            .await
            .unwrap();
        drop(tx);
        let opts = ServeOpts {
            kick: Some(kick),
            max_sleep_ms: Some(MAX_SLEEP_MS),
            sink: Some(records.clone()),
            turn_budget: Some(Duration::from_millis(2_000)),
            sampler: Some(Sampler {
                probe: Arc::new(probe),
                pool: Pool::over(Arc::new(Inline::default())),
            }),
            watchdog_period_ms: Some(PERIOD_MS),
            ..ServeOpts::default()
        };
        serve_with(
            engine,
            Arc::new(VirtualClock::new(0)),
            Arc::new(NoEffects),
            PoolCaps::default(),
            rx,
            opts,
        )
        .await
        .unwrap();
        let late: Vec<Duration> = kicks
            .lock()
            .unwrap()
            .iter()
            .copied()
            .filter(|h| *h > Duration::from_millis(MAX_SLEEP_MS))
            .collect();
        let records = records.0.lock().unwrap().clone();
        (late, records)
    }

    fn outcomes(records: &[Fields]) -> Vec<String> {
        records
            .iter()
            .filter(|f| f.get("unit") == Some(&"loop.turn".into()))
            .filter_map(|f| match f.get("outcome") {
                Some(crate::Value::Str(s)) => Some(s.clone()),
                _ => None,
            })
            .collect()
    }

    fn deadline() -> Duration {
        Duration::from_millis(MAX_SLEEP_MS + PERIOD_MS)
    }

    #[test_id(txktnbx)]
    #[tokio::test(start_paused = true)]
    async fn a_fault_wait_with_no_cpu_keeps_the_kick_until_one_watchdog_period_past_max_sleep() {
        let (late, records) = run(|_, _| sample('D', Syscall::Outside, 5, 1)).await;
        assert!(late.len() >= 2, "{late:?}");
        assert!(late.iter().all(|h| *h <= deadline()), "{late:?}");
        let ends = outcomes(&records);
        assert_eq!(
            ends.iter().filter(|o| *o == "fault_deadline").count(),
            1,
            "{ends:?}"
        );
    }

    #[test_id(tmnlx03)]
    #[tokio::test(start_paused = true)]
    async fn an_excused_turn_whose_thread_ran_before_the_deadline_still_leaves_the_deadline_record()
    {
        let (_, records) = run(|_, held| {
            if held < Duration::from_secs(10) {
                sample('D', Syscall::Outside, 5, 1)
            } else {
                sample('R', Syscall::Running, 5, 1)
            }
        })
        .await;
        let ends = outcomes(&records);
        assert_eq!(
            ends.iter().filter(|o| *o == "fault_deadline").count(),
            1,
            "{ends:?}"
        );
    }

    #[test_id(tmy1ib4)]
    #[tokio::test(start_paused = true)]
    async fn a_run_of_faults_with_growing_major_faults_and_no_cpu_keeps_the_kick() {
        let (late, _) = run(|n, _| sample('D', Syscall::Outside, 5, n + 1)).await;
        assert!(late.len() >= 2, "{late:?}");
    }

    #[test_id(tjui2ca)]
    #[tokio::test(start_paused = true)]
    async fn a_thread_on_cpu_in_a_system_call_looping_or_unread_is_withheld_past_max_sleep() {
        let on_cpu: fn(u64, Duration) -> Option<Sample> =
            |_, _| sample('R', Syscall::Running, 5, 0);
        let in_call: fn(u64, Duration) -> Option<Sample> =
            |_, _| sample('S', Syscall::Number(0), 5, 0);
        let looping: fn(u64, Duration) -> Option<Sample> =
            |n, _| sample('D', Syscall::Outside, 5 + n, n);
        let unread: fn(u64, Duration) -> Option<Sample> = |_, _| None;
        for (what, f) in [
            ("cpu", on_cpu),
            ("syscall", in_call),
            ("loop", looping),
            ("unread", unread),
        ] {
            let (late, records) = run(f).await;
            assert!(late.is_empty(), "{what}: {late:?}");
            assert!(
                !outcomes(&records).contains(&"fault_deadline".to_string()),
                "{what}"
            );
        }
    }

    #[test_id(t789ros)]
    #[tokio::test(start_paused = true)]
    async fn the_overrun_record_and_the_overrun_end_record_name_the_thread_the_wait_and_the_faults()
    {
        let (_, records) = run(|_, _| sample('D', Syscall::Outside, 5, 4)).await;
        let loops: Vec<&Fields> = records
            .iter()
            .filter(|f| matches!(f.get("outcome"), Some(crate::Value::Str(s)) if s == "overrun" || s == "ok"))
            .collect();
        assert!(loops.len() >= 2, "{records:?}");
        for f in loops {
            assert_eq!(f.get("turn.thread"), Some(&77u64.into()), "{f:?}");
            assert_eq!(f.get("turn.wait"), Some(&"fault".into()), "{f:?}");
            assert_eq!(f.get("turn.major_faults"), Some(&4u64.into()), "{f:?}");
            assert!(f.contains_key("turn.excused_ms"), "{f:?}");
        }
    }
}
