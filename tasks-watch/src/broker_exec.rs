//! # broker.exec — contract
//!
//! Runs the `work` verbs that start a program. lc-serve records each as a request in the control
//! store (`work-request`) and answers at once with its id; this task takes the request, runs
//! `spira-lc work-exec <id>` in its own process under `timeout`, and deals with the fallout:
//! a runner that dies, times out or is lost to a restart leaves the request finished with exit
//! 124 and the stage it reached. Pattern P1.
//!
//! ## Tick
//!
//! - A tick runs when the store reports a request change, and at the time a running request goes
//!   stale (`Due`); it does not poll. Single-flight.
//!
//! ## Observe
//!
//! `broker.exec.observe` returns `Snapshot { queued, stale, next_stale_at }`: the queued requests, and the running
//! ones whose bound and a grace have passed with no answer recorded (the scheduler restarted while
//! their runner was alive, or the runner was lost). Each entry carries its id and its verb's bound.
//! `next_stale_at` is the earliest time a running request not yet stale becomes so.
//!
//! ## Decide
//!
//! One effect per queued request and one per stale one. No carry.
//!
//! ## Act
//!
//! | Effect | Class | Deadline | Idempotency key | Refuses |
//! |---|---|---|---|---|
//! | `broker.exec.observe` (probe) | store | 10 s | none | |
//! | `broker.exec.run` | broker | the verb's bound plus 20 s | `broker.exec:<request id>` (`:stale` for a stale one) | a request that is not queued: another runner has it |
//!
//! - **`broker.exec.run`** takes the request (`work-request take`, queued to running, refused when
//!   not queued), runs `timeout -k 5 <bound> spira-lc work-exec <id>`, then reads the record. A runner
//!   that recorded its answer is done. One that did not (killed, crashed, cut off at its bound) has
//!   the request finished with exit 124 and a reason naming how the runner ended. The effect runs
//!   under `Effects::once` on the request id, so a restart does not run a request twice; a request
//!   already taken is refused by the store whether or not the ledger survived.
//!
//! ## Silence
//!
//! An idle tick emits the probe only.
//!
//! ## Reverse
//!
//! Observe mode shadows `run`: requests stay queued and the `work` clients wait out their bound.

use std::time::Duration;

use runtime::event::*;
use serde::{Deserialize, Serialize};
use spira_store::lc_call::LcClient;

use crate::{pattern, Host};

pub const NAME: &str = "broker.exec";
pub const STREAM: &str = "broker.exec";
pub const TICK: EventKindTag = "broker.exec.tick";
pub const STATE: EventKindTag = "broker.exec.state";
pub const OBSERVE: &str = "broker.exec.observe";
pub const RUN: &str = "broker.exec.run";
pub const EFFECTS: &[&str] = &[OBSERVE, RUN];
pub const KEYS: &[&str] = &[];
pub const CADENCE_MS: u64 = 1_000;
const OBSERVE_DEADLINE_MS: u64 = 10_000;
/// A running request is stale this long after its bound, so a live runner is never taken for lost.
const STALE_GRACE_MS: u64 = 60_000;
/// What the effect's deadline allows beyond the verb's bound: the kill grace and the final read.
const MARGIN_MS: u64 = 20_000;
const REASON_TAIL: usize = 1_500;
const STORE_WAIT: Duration = Duration::from_secs(10);

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub id: String,
    pub bound_ms: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Snapshot {
    pub queued: Vec<Entry>,
    pub stale: Vec<Entry>,
    pub next_stale_at: Option<u64>,
}

/// What `run` takes: one request, and whether it is a stale running one.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Job {
    pub id: String,
    pub bound_ms: u64,
    pub stale: bool,
}

/// One effect per queued request and per stale one, each keyed on the request id.
pub fn decide(snap: &Snapshot) -> Vec<EffectSpec> {
    let job = |e: &Entry, stale: bool| {
        let key = if stale {
            format!("{NAME}:{}:stale", e.id)
        } else {
            format!("{NAME}:{}", e.id)
        };
        let input = serde_json::to_string(&Job {
            id: e.id.clone(),
            bound_ms: e.bound_ms,
            stale,
        })
        .unwrap_or_default();
        EffectSpec::keyed(
            RUN,
            key,
            input,
            if stale {
                MARGIN_MS
            } else {
                e.bound_ms + MARGIN_MS
            },
        )
    };
    snap.queued
        .iter()
        .map(|e| job(e, false))
        .chain(snap.stale.iter().map(|e| job(e, true)))
        .collect()
}

fn entries(raw: &str) -> Result<Vec<serde_json::Value>, String> {
    serde_json::from_str(raw).map_err(|e| format!("work-request list: {e}"))
}

/// The probe: the queued requests and the running ones past their bound.
pub fn observe<E: Host>(e: &E, _key: &str, _spec: &EffectSpec) -> Result<String, String> {
    let lc = LcClient::socket(e.lc_socket()).within(STORE_WAIT);
    let listed = |state: &str| {
        lc.answer(&["work-request", "list", "--state", state])
            .map_err(|e| e.to_string())
            .and_then(|raw| entries(&raw))
    };
    let entry = |r: &serde_json::Value| Entry {
        id: r["id"].as_str().unwrap_or("").to_string(),
        bound_ms: r["bound_ms"].as_u64().unwrap_or(0),
    };
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    let queued = listed("queued")?.iter().map(entry).collect();
    let running = listed("running")?;
    let stale_at = |r: &serde_json::Value| {
        r["started_at"]
            .as_u64()
            .unwrap_or(0)
            .saturating_mul(1000)
            .saturating_add(r["bound_ms"].as_u64().unwrap_or(0))
            .saturating_add(STALE_GRACE_MS)
    };
    let stale = running
        .iter()
        .filter(|r| stale_at(r) < now_ms)
        .map(entry)
        .collect();
    let next_stale_at = running
        .iter()
        .map(stale_at)
        .filter(|at| *at >= now_ms)
        .min();
    serde_json::to_string(&Snapshot {
        queued,
        stale,
        next_stale_at,
    })
    .map_err(|e| e.to_string())
}

/// Takes the request and runs its `work-exec`; see the contract.
pub fn run<E: Host + Needs>(e: &E, key: &str, spec: &EffectSpec) -> Result<String, String> {
    let job: Job =
        serde_json::from_str(&spec.input).map_err(|e| format!("{RUN}: bad input: {e}"))?;
    let lc = LcClient::socket(e.lc_socket()).within(STORE_WAIT);
    e.once(key, || {
        run_job(&lc, &job, &|id, bound| e.exec_program(id, bound))
    })
}

/// How the runner ended: its exit code and what it printed. 124 is the bound.
type Exec<'a> = &'a dyn Fn(&str, u64) -> (i32, String);

fn run_job(lc: &LcClient, job: &Job, exec: Exec) -> Result<String, String> {
    if job.stale {
        let reason = "the scheduler lost the runner while the request was running (stage: running); nothing recorded its answer";
        return finish(lc, &job.id, reason).map(|()| format!("{}: finished stale", job.id));
    }
    match lc.call(&["work-request", "take", &job.id]) {
        Ok(r) if r.code == 0 => {}
        Ok(r) if r.code == 3 => return Ok(format!("{}: not queued, left to its runner", job.id)),
        Ok(r) => return Err(format!("{}: take: {}", job.id, r.text())),
        Err(e) => return Err(format!("{}: take: {e}", job.id)),
    }
    let (code, said) = exec(&job.id, job.bound_ms);
    if recorded(lc, &job.id)? {
        return Ok(format!("{}: ran, exit {code}", job.id));
    }
    let how = if code == 124 {
        "cut off at its bound".to_string()
    } else {
        format!("ended with exit {code} (a signal reads as 2) before recording an answer")
    };
    let tail: String = said
        .chars()
        .rev()
        .take(REASON_TAIL)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let reason = format!(
        "work-exec {how} (stage: running); {}",
        if tail.trim().is_empty() {
            "it printed nothing".to_string()
        } else {
            format!("it printed:\n{}", tail.trim_end())
        }
    );
    finish(lc, &job.id, &reason).map(|()| format!("{}: finished 124, runner {how}", job.id))
}

/// Whether the request has its answer: a runner that wrote it is never overwritten.
fn recorded(lc: &LcClient, id: &str) -> Result<bool, String> {
    let shown = lc
        .answer(&["work-request", "show", id])
        .map_err(|e| format!("{id}: show: {e}"))?;
    let record: serde_json::Value =
        serde_json::from_str(&shown).map_err(|e| format!("{id}: show: {e}"))?;
    Ok(record["state"] == "done")
}

/// Finishes the request with exit 124 and `reason`; a request already finished is left as it is.
fn finish(lc: &LcClient, id: &str, reason: &str) -> Result<(), String> {
    match lc.call_stdin(&["work-request", "finish", id, "--code", "124"], reason) {
        Ok(r) if r.code == 0 || r.code == 3 => Ok(()),
        Ok(r) => Err(format!("{id}: finish: {}", r.text())),
        Err(e) => Err(format!("{id}: finish: {e}")),
    }
}

pub struct BrokerExec;

impl BrokerExec {
    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("broker.exec/boot", STREAM, EventKind::new(TICK, ""))
    }

    pub fn registration(self) -> Registration {
        Registration::new(NAME, self)
    }
}

impl Handler for BrokerExec {
    fn interests(&self) -> &[EventKindTag] {
        &[TICK, EFFECT_SUCCEEDED]
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        if ev.stream.0 != STREAM {
            return vec![];
        }
        if ev.kind.tag == TICK {
            return pattern::tick(
                ev,
                OBSERVE,
                String::new(),
                OBSERVE_DEADLINE_MS,
                ev.at + CADENCE_MS,
            );
        }
        let mut cmds = pattern::on_answer(
            ctx,
            view,
            ev,
            OBSERVE,
            STATE,
            &Ok::<(), String>(()),
            |_: &(), snap: &Snapshot, _, _: &()| ((), decide(snap)),
        );
        if let Some(at) =
            pattern::answer::<Snapshot>(view, ev, OBSERVE).and_then(|s| s.next_stale_at)
        {
            cmds.push(Command::Due { at });
        }
        cmds
    }
}

// ---- the task's row ----

/// What this task needs of the host beyond the group's `Host`.
pub trait Needs: 'static {
    /// Runs `act` once per request `key`: a restart re-issues an effect that has no outcome.
    fn once(
        &self,
        key: &str,
        act: impl FnOnce() -> Result<String, String>,
    ) -> Result<String, String>;
    /// Runs the work request `id` to its bound: its exit code and what it printed.
    fn exec_program(&self, id: &str, bound_ms: u64) -> (i32, String);
}

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: Host + Needs> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::Only(&["work-requests/", "work-request-index/"]),
        plane: runtime::Plane::Work,
        signal: &[],
        boot: BrokerExec::boot,
        cadence_ms: |_| CADENCE_MS,
        files: |_| vec![],
        units: |_| vec![],
        forge: &[],
        topics: &[],
        period: None,
        effects: EFFECTS,
        runners: &[(OBSERVE, observe), (RUN, run)],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: |_| BrokerExec.registration(),
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    ("broker.exec.observe", runtime::pools::EffectClass::Store),
    ("broker.exec.run", runtime::pools::EffectClass::Broker),
];

#[cfg(test)]
mod tests {
    use super::*;
    use runtime::taskrig::TaskRig;

    fn entry(id: &str, bound_ms: u64) -> Entry {
        Entry {
            id: id.into(),
            bound_ms,
        }
    }

    fn job_of(spec: &EffectSpec) -> Job {
        serde_json::from_str(&spec.input).unwrap()
    }

    fn rig(snapshot: Snapshot) -> TaskRig {
        let raw = serde_json::to_string(&snapshot).unwrap();
        let mut rig = TaskRig::new(7, BrokerExec.registration())
            .unwrap()
            .double(OBSERVE, move |_| Ok(raw.clone()))
            .double(RUN, |_| Ok("ran".into()));
        rig.tick(STREAM, EventKind::new(TICK, "")).unwrap();
        rig
    }

    fn runs(rig: &TaskRig) -> Vec<(String, String, u64)> {
        rig.requested()
            .iter()
            .filter(|r| r.name == RUN)
            .map(|r| (r.key.clone(), r.input.clone(), r.at))
            .collect()
    }

    #[test_id(tohgygo)]
    #[test]
    fn a_queued_request_is_run_keyed_on_its_id_with_its_bound_plus_the_margin_as_deadline() {
        let acts = decide(&Snapshot {
            queued: vec![entry("r1", 30_000)],
            ..Default::default()
        });
        assert_eq!(acts.len(), 1);
        assert_eq!(acts[0].name, RUN);
        assert_eq!(acts[0].key, "broker.exec:r1");
        assert_eq!(acts[0].deadline_ms, 30_000 + MARGIN_MS);
        assert_eq!(
            job_of(&acts[0]),
            Job {
                id: "r1".into(),
                bound_ms: 30_000,
                stale: false
            }
        );
    }

    #[test_id(tl1rrmu)]
    #[test]
    fn a_stale_request_is_run_under_its_own_key_marked_stale_with_only_the_margin_as_deadline() {
        let acts = decide(&Snapshot {
            stale: vec![entry("r2", 900_000)],
            ..Default::default()
        });
        assert_eq!(acts.len(), 1);
        assert_eq!(acts[0].key, "broker.exec:r2:stale");
        assert_eq!(acts[0].deadline_ms, MARGIN_MS);
        assert!(job_of(&acts[0]).stale);
    }

    #[test_id(tbh5hcv)]
    #[test]
    fn a_request_both_queued_and_stale_gets_two_distinct_keys_so_neither_run_swallows_the_other() {
        let acts = decide(&Snapshot {
            queued: vec![entry("r3", 1)],
            stale: vec![entry("r3", 1)],
            ..Default::default()
        });
        let keys: Vec<&str> = acts.iter().map(|a| a.key.as_str()).collect();
        assert_eq!(keys, ["broker.exec:r3", "broker.exec:r3:stale"]);
    }

    #[test_id(t87x4tu)]
    #[test]
    fn queued_requests_come_before_stale_ones_each_in_listed_order() {
        let acts = decide(&Snapshot {
            queued: vec![entry("b", 1), entry("a", 1)],
            stale: vec![entry("c", 1)],
            ..Default::default()
        });
        let ids: Vec<String> = acts.iter().map(|a| job_of(a).id).collect();
        assert_eq!(ids, ["b", "a", "c"]);
    }

    #[test_id(tkieffm)]
    #[test]
    fn an_empty_snapshot_decides_no_effect() {
        assert!(decide(&Snapshot::default()).is_empty());
        assert!(decide(&Snapshot {
            next_stale_at: Some(5),
            ..Default::default()
        })
        .is_empty());
    }

    #[test_id(ti0gy8p)]
    #[test]
    fn a_tick_asks_the_observe_probe_with_its_deadline_and_asks_nothing_else() {
        let rig = rig(Snapshot::default());
        let probes: Vec<_> = rig
            .requested()
            .iter()
            .filter(|r| r.name == OBSERVE)
            .collect();
        assert_eq!(probes.len(), 1);
        assert!(!probes[0].journaled);
        assert_eq!(rig.requested().len(), 1);
    }

    #[test_id(tk1g026)]
    #[test]
    fn the_observe_answer_with_a_queued_request_runs_it_once_at_the_tick_time() {
        let rig = rig(Snapshot {
            queued: vec![entry("r1", 5_000)],
            ..Default::default()
        });
        let runs = runs(&rig);
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].0, "broker.exec:r1");
        assert_eq!(runs[0].2, 0);
    }

    #[test_id(t1r06he)]
    #[test]
    fn the_task_rearms_its_tick_one_cadence_later_and_observes_again_then() {
        let mut rig = rig(Snapshot::default());
        let before = rig.requested().len();
        rig.advance(CADENCE_MS - 1).unwrap();
        assert_eq!(rig.requested().len(), before);
        rig.advance(1).unwrap();
        assert_eq!(rig.requested().len(), before + 1);
        assert_eq!(rig.requested().last().unwrap().at, CADENCE_MS);
    }

    #[test_id(tgftk3a)]
    #[test]
    fn a_next_stale_time_wakes_the_task_then_and_not_before_to_observe_again() {
        let snap = Snapshot {
            next_stale_at: Some(400),
            ..Default::default()
        };
        let raw = serde_json::to_string(&snap).unwrap();
        let reg = BrokerExec.registration().with_wake(Wake::default());
        let mut rig = TaskRig::new(7, reg)
            .unwrap()
            .with_sweep()
            .double(OBSERVE, move |_| Ok(raw.clone()));
        rig.tick(STREAM, EventKind::new(TICK, "")).unwrap();
        rig.advance(399).unwrap();
        assert_eq!(rig.requested().len(), 1);
        rig.advance(1).unwrap();
        assert_eq!(rig.requested().len(), 2);
        assert_eq!(rig.requested()[1].at, 400);
    }

    #[test_id(to8epfg)]
    #[test]
    fn a_failed_observe_runs_nothing_and_the_next_tick_still_asks_again() {
        let mut rig = TaskRig::new(7, BrokerExec.registration())
            .unwrap()
            .double(OBSERVE, |_| Err("store down".into()));
        rig.tick(STREAM, EventKind::new(TICK, "")).unwrap();
        assert!(runs(&rig).is_empty());
        rig.advance(CADENCE_MS).unwrap();
        let asked = rig.requested().iter().filter(|r| r.name == OBSERVE).count();
        assert_eq!(asked, 2);
        assert!(runs(&rig).is_empty());
    }

    #[test_id(tumnvsv)]
    #[test]
    fn a_timed_out_observe_runs_nothing() {
        let mut rig = TaskRig::new(7, BrokerExec.registration())
            .unwrap()
            .timing_out();
        rig.tick(STREAM, EventKind::new(TICK, "")).unwrap();
        assert!(runs(&rig).is_empty());
    }

    #[test_id(tclhz6o)]
    #[test]
    fn a_succeeded_run_does_not_ask_for_another_run_or_a_fresh_snapshot_by_itself() {
        let rig = rig(Snapshot {
            queued: vec![entry("r1", 5_000)],
            ..Default::default()
        });
        let observes = rig.requested().iter().filter(|r| r.name == OBSERVE).count();
        assert_eq!(observes, 1);
        assert_eq!(runs(&rig).len(), 1);
    }

    #[test_id(tekv8av)]
    #[test]
    fn an_event_on_another_stream_is_ignored() {
        let mut rig = TaskRig::new(7, BrokerExec.registration()).unwrap();
        rig.deliver("watch.mend", EventKind::new(TICK, "")).unwrap();
        assert!(rig.requested().is_empty());
    }

    #[test_id(t4rksxj)]
    #[test]
    fn a_run_with_unreadable_input_fails_before_touching_the_store() {
        struct NoHost;
        impl Host for NoHost {
            fn run_dir(&self) -> &std::path::Path {
                unreachable!()
            }
            fn lc_socket(&self) -> &std::path::Path {
                unreachable!()
            }
            fn metrics_endpoint(&self) -> Option<&str> {
                unreachable!()
            }
        }
        impl Needs for NoHost {
            fn once(
                &self,
                _: &str,
                _: impl FnOnce() -> Result<String, String>,
            ) -> Result<String, String> {
                unreachable!()
            }
            fn exec_program(&self, _: &str, _: u64) -> (i32, String) {
                unreachable!()
            }
        }
        let spec = EffectSpec::keyed(RUN, "k", "not json", 1);
        let err = run(&NoHost, "k", &spec).unwrap_err();
        assert!(err.starts_with("broker.exec.run: bad input"), "{err}");
    }
}
