//! Virtual-time simulation on the runtime scheduler. Every decision between actor runs
//! (tie order, run durations, jitter) comes from one seeded PRNG.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;
pub mod doubles;
pub mod programs;
pub mod replay;
pub mod units;
pub mod weather;

use runtime::host::{EffectRunner, VirtualDriver};
use runtime::ports::{Clock, VirtualClock};
use runtime::scheduler::Scheduler;
use runtime::{
    CorrelationId, Engine, EventKind as RtKind, Executor, MemJournal, Outcome as WfOutcome,
    Projection, Registration, ScheduleRow, StreamKey,
};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Rng(seed)
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform in `lo..=hi`.
    pub fn range(&mut self, lo: u64, hi: u64) -> u64 {
        assert!(lo <= hi, "empty range");
        let span = hi - lo + 1;
        if span == 0 {
            return self.next_u64();
        }
        lo + self.next_u64() % span
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum EventKind {
    Due(String),
    Complete(String),
    Step(String),
    Submit(String),
    Start(String),
    Tick,
}

impl EventKind {
    fn encode(&self) -> RtKind {
        match self {
            EventKind::Due(n) => RtKind::new("due", n),
            EventKind::Complete(n) => RtKind::new("complete", n),
            EventKind::Step(n) => RtKind::new("step", n),
            EventKind::Submit(p) => RtKind::new("submit", p),
            EventKind::Start(p) => RtKind::new("start", p),
            EventKind::Tick => RtKind::new("tick", ""),
        }
    }

    fn decode(k: &RtKind) -> Self {
        let b = k.body.clone();
        match k.tag.as_str() {
            "due" => EventKind::Due(b),
            "complete" => EventKind::Complete(b),
            "step" => EventKind::Step(b),
            "submit" => EventKind::Submit(b),
            "start" => EventKind::Start(b),
            "tick" => EventKind::Tick,
            t => panic!("unknown sim event {t}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Traced {
    pub time: u64,
    pub kind: EventKind,
    pub coalesced: bool,
}

pub type World = BTreeMap<String, String>;

#[derive(Default)]
pub struct Outcome {
    pub writes: Vec<(String, String)>,
    pub duration: u64,
}

pub type ActorFn = Box<dyn FnMut(&World, &mut Rng) -> Outcome>;
pub type ScenarioFn = Box<dyn FnMut(&mut Sim)>;

struct Actor {
    run: ActorFn,
    running: bool,
}

struct Workflows {
    clock: VirtualClock,
    journal: Arc<MemJournal>,
    driver: Option<VirtualDriver>,
    regs: Vec<Registration>,
    effects: Arc<dyn EffectRunner>,
    launched: BTreeMap<String, String>,
    ticks: BTreeSet<u64>,
    /// The files and directories the registrations declare, with what each looked like when last polled: the watch the service runs on them, one poll for each pass of the loop.
    watched: BTreeMap<std::path::PathBuf, String>,
    file_seq: u64,
    sweep: bool,
}

/// What a watch would notice change about `path`: its own stamp, and for a directory each entry's.
fn stamp(path: &std::path::Path) -> String {
    let one = |p: &std::path::Path| {
        std::fs::symlink_metadata(p)
            .map(|m| format!("{:?}/{}", m.modified().ok(), m.len()))
            .unwrap_or_default()
    };
    let mut s = one(path);
    if let Ok(entries) = std::fs::read_dir(path) {
        let mut names: Vec<String> = entries
            .flatten()
            .map(|e| format!("{}={}", e.file_name().to_string_lossy(), one(&e.path())))
            .collect();
        names.sort();
        s.push_str(&names.join(";"));
    }
    s
}

const SEP: char = '\u{1f}';
const SIM_STREAM: &str = "sim";

pub struct Sim {
    pub seed: u64,
    pub now: u64,
    pub world: World,
    pub trace: Vec<Traced>,
    pub rng: Rng,
    sched: Scheduler,
    seq: u64,
    actors: BTreeMap<String, Actor>,
    scenarios: BTreeMap<String, ScenarioFn>,
    wf: Workflows,
}

impl Sim {
    /// Prints the seed first, before any event can occur.
    pub fn new(seed: u64) -> Self {
        println!("sim seed: {seed}");
        Sim {
            seed,
            now: 0,
            world: World::new(),
            trace: Vec::new(),
            rng: Rng::new(seed),
            sched: Scheduler::new(seed),
            seq: 0,
            actors: BTreeMap::new(),
            scenarios: BTreeMap::new(),
            wf: Workflows {
                clock: VirtualClock::new(0),
                journal: MemJournal::new(),
                driver: None,
                regs: Vec::new(),
                effects: Arc::new(doubles::Doubles::default()),
                launched: BTreeMap::new(),
                ticks: BTreeSet::new(),
                watched: BTreeMap::new(),
                file_seq: 0,
                sweep: false,
            },
        }
    }

    pub fn add_actor(&mut self, name: &str, run: ActorFn) {
        let actor = Actor {
            run,
            running: false,
        };
        self.actors.insert(name.to_string(), actor);
    }

    pub fn add_scenario(&mut self, name: &str, f: ScenarioFn) {
        self.scenarios.insert(name.to_string(), f);
    }

    /// A handler-based workflow runs in-process on the same virtual clock. An effect named
    /// after an actor (registered before the first workflow event) runs as that actor; every
    /// other effect is answered at once by the runner from `set_effects`.
    pub fn add_workflow(&mut self, reg: Registration) {
        assert!(
            self.wf.driver.is_none(),
            "workflow added after the first workflow event"
        );
        self.wf.regs.push(reg);
    }

    /// Runs the workflow engine as the service does: a sweep over the store revision, and a poll of every declared file, so a row that keeps no period of its own wakes on what it reads.
    pub fn with_wakes(&mut self) {
        self.wf.sweep = true;
    }

    /// The runner in-process effects are answered by: doubles, so nothing is spawned. Without
    /// one, every such effect is refused as the production runner refuses an unknown name.
    pub fn set_effects(&mut self, runner: Arc<dyn EffectRunner>) {
        assert!(
            self.wf.driver.is_none(),
            "effects set after the first workflow event"
        );
        self.wf.effects = runner;
    }

    /// Hands `tag` to `stream`'s handlers at `at` without journaling it, the way the service
    /// boots its timers.
    pub fn boot_workflow(&mut self, at: u64, stream: &str, tag: &str, body: &str) {
        self.schedule(
            at,
            EventKind::Start([stream, tag, body].join(&SEP.to_string())),
        );
    }

    /// Every event the workflow journal holds, in order.
    pub fn workflow_trace(&self) -> Vec<(String, String, String, String, u64)> {
        runtime::conformance::trace(&*self.wf.journal)
    }

    /// Every turn the workflow journal committed, in order.
    pub fn workflow_commits(&self) -> Vec<runtime::journal::Turn> {
        self.wf.journal.commits()
    }

    /// Effects and probes the runner answered.
    pub fn effects_run(&self) -> u64 {
        self.wf
            .driver
            .as_ref()
            .map_or(0, VirtualDriver::effects_run)
    }

    pub fn submit(&mut self, at: u64, id: &str, stream: &str, tag: &str, body: &str) {
        self.schedule(
            at,
            EventKind::Submit([id, stream, tag, body].join(&SEP.to_string())),
        );
    }

    pub fn workflow_projection(&self) -> Option<&Projection> {
        self.wf.driver.as_ref().map(|d| d.engine().projection())
    }

    pub fn is_running(&self, actor: &str) -> bool {
        self.actors.get(actor).is_some_and(|a| a.running)
    }

    pub fn schedule(&mut self, at: u64, kind: EventKind) {
        assert!(at >= self.now, "event scheduled in the past");
        let tie = self.rng.next_u64();
        self.seq += 1;
        let row = ScheduleRow {
            id: format!("{:020}", self.seq),
            at,
            stream: StreamKey(SIM_STREAM.into()),
            kind: kind.encode(),
            cause: None,
            correlation: CorrelationId(SIM_STREAM.into()),
        };
        self.sched.insert_with_tie(row, tie);
    }

    pub fn schedule_due(&mut self, at: u64, actor: &str) {
        self.schedule(at, EventKind::Due(actor.to_string()));
    }

    pub fn schedule_step(&mut self, at: u64, scenario: &str) {
        self.schedule(at, EventKind::Step(scenario.to_string()));
    }

    pub fn next_time(&self) -> Option<u64> {
        self.sched.next_at()
    }

    /// Runs the next event; false when the queue is empty. Virtual time jumps
    /// straight to the event, so empty time costs nothing.
    pub fn step(&mut self) -> bool {
        let Some(row) = self.sched.pop_next() else {
            return false;
        };
        let kind = EventKind::decode(&row.kind);
        self.now = row.at;
        self.wf.clock.advance_to(self.now);
        let mut coalesced = false;
        match &kind {
            EventKind::Due(name) => coalesced = self.due(name),
            EventKind::Complete(name) => self.complete(name),
            EventKind::Step(name) => {
                let mut f = self
                    .scenarios
                    .remove(name)
                    .unwrap_or_else(|| panic!("unknown scenario {name}"));
                f(self);
                self.scenarios.insert(name.clone(), f);
            }
            EventKind::Submit(p) => self.workflow_submit(p),
            EventKind::Start(p) => self.workflow_start(p),
            EventKind::Tick => {}
        }
        if matches!(
            kind,
            EventKind::Submit(_) | EventKind::Start(_) | EventKind::Tick | EventKind::Complete(_)
        ) {
            self.pump_workflows();
        }
        self.trace.push(Traced {
            time: row.at,
            kind,
            coalesced,
        });
        true
    }

    pub fn run(&mut self) {
        while self.step() {}
    }

    pub fn run_until(&mut self, limit: u64) {
        while self.sched.next_at().is_some_and(|t| t <= limit) {
            self.step();
        }
    }

    fn due(&mut self, name: &str) -> bool {
        let actor = self
            .actors
            .get_mut(name)
            .unwrap_or_else(|| panic!("unknown actor {name}"));
        if actor.running {
            return true;
        }
        actor.running = true;
        let out = (actor.run)(&self.world, &mut self.rng);
        self.world.extend(out.writes);
        let at = self.now + out.duration;
        self.schedule(at, EventKind::Complete(name.to_string()));
        false
    }

    fn complete(&mut self, name: &str) {
        let actor = self.actors.get_mut(name).expect("completing unknown actor");
        actor.running = false;
        let keys: Vec<String> = self
            .wf
            .launched
            .iter()
            .filter(|(_, a)| a.as_str() == name)
            .map(|(k, _)| k.clone())
            .collect();
        for k in keys {
            self.wf.launched.remove(&k);
            if let Some(d) = self.wf.driver.as_mut() {
                d.engine_mut()
                    .complete(&k, WfOutcome::Succeeded(String::new()))
                    .expect("workflow journal");
            }
        }
    }

    fn engine(&mut self) -> &mut Engine {
        if self.wf.driver.is_none() {
            let regs = std::mem::take(&mut self.wf.regs);
            let clock: Arc<dyn Clock> = Arc::new(self.wf.clock.clone());
            let declared = regs.iter().any(|r| r.wake.is_some());
            self.wf.watched = regs
                .iter()
                .filter_map(|r| r.wake.as_ref())
                .flat_map(|w| w.files.iter())
                .map(|f| (f.clone(), stamp(f)))
                .filter(|_| self.wf.sweep)
                .collect();
            let mut engine = Engine::open(self.wf.journal.clone(), clock, regs, self.seed)
                .expect("workflow journal");
            if declared && self.wf.sweep {
                let changes = Arc::new(runtime::changes::ScriptedChanges::default());
                changes.set(1);
                engine = engine.with_sweep(60_000, changes);
            }
            let held: Vec<String> = self.actors.keys().cloned().collect();
            self.wf.driver = Some(
                VirtualDriver::new(engine, self.wf.clock.clone(), self.wf.effects.clone())
                    .with_held(held),
            );
        }
        self.wf
            .driver
            .as_mut()
            .expect("driver just opened")
            .engine_mut()
    }

    fn workflow_start(&mut self, payload: &str) {
        let p: Vec<&str> = payload.splitn(3, SEP).collect();
        self.engine().start(p[0], RtKind::new(p[1], p[2]));
    }

    fn workflow_submit(&mut self, payload: &str) {
        let p: Vec<&str> = payload.splitn(4, SEP).collect();
        self.engine()
            .submit(p[0], p[1], RtKind::new(p[2], p[3]))
            .expect("workflow journal");
    }

    fn pump_workflows(&mut self) {
        let moved: Vec<String> = self
            .wf
            .watched
            .iter_mut()
            .filter_map(|(path, last)| {
                let now = stamp(path);
                (now != *last).then(|| {
                    *last = now;
                    path.to_string_lossy().into_owned()
                })
            })
            .collect();
        let Some(d) = self.wf.driver.as_mut() else {
            return;
        };
        if !moved.is_empty() {
            let change = runtime::event::FileChanged {
                seq: self.wf.file_seq,
                paths: moved,
                overflow: false,
                ..Default::default()
            };
            self.wf.file_seq += 1;
            d.engine_mut()
                .submit(
                    &format!("sim/file/{}", change.seq),
                    runtime::event::FILE_STREAM,
                    change.kind(),
                )
                .expect("workflow journal");
        }
        d.settle().expect("workflow journal");
        let e = d.engine();
        let fresh: Vec<_> = e
            .pending_effects()
            .into_iter()
            .filter(|p| {
                !self.wf.launched.contains_key(&p.key) && self.actors.contains_key(&p.spec.name)
            })
            .map(|p| (p.key, p.spec.name))
            .collect();
        let next = e.next_timer_at();
        for (key, actor) in fresh {
            self.wf.launched.insert(key, actor.clone());
            self.schedule_due(self.now, &actor);
        }
        if let Some(t) = next {
            let t = t.max(self.now);
            if self.wf.ticks.insert(t) {
                self.schedule(t, EventKind::Tick);
            }
        }
    }

    pub fn trace_signature(&self) -> Vec<(u64, EventKind, bool)> {
        self.trace
            .iter()
            .map(|t| (t.time, t.kind.clone(), t.coalesced))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jittery(sim: &mut Sim, name: &str) {
        sim.add_actor(
            name,
            Box::new(|_, rng| Outcome {
                writes: vec![("k".into(), format!("v{}", rng.next_u64() % 100))],
                duration: rng.range(1, 50),
            }),
        );
    }

    #[test_id(t46gs1a)]
    #[test]
    fn simultaneous_ties_are_seeded() {
        let order = |seed| {
            let mut sim = Sim::new(seed);
            for n in ["a", "b", "c", "d"] {
                jittery(&mut sim, n);
                sim.schedule_due(10, n);
            }
            sim.run();
            sim.trace_signature()
        };
        assert_eq!(order(7), order(7));
        assert!((0..20).any(|s| order(s) != order(7)));
    }
}
