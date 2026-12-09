//! `incident.file`: files the incident rows their raiser left unfiled. Pattern P1, stateless.
//!
//! # Tick
//!
//! At boot, when the store reports a change under `incidents/`, on a re-pin of a key it
//! declares, and when such a key is told again unchanged (`spira-config repo set` tells
//! `SPIRA_REPO_MAP` after rewriting the map's file: how a lanes change reaches it), and at the earliest retry time or
//! claim lapse the last look saw (`Due`). It does not poll. `incident.file.observe` lists the
//! rows from the in-process store view; when [`intake::file_pending`] would file none, the
//! tick ends. Otherwise `incident.file.run` runs it over at most `SPIRA_INCIDENT_DRAIN_BATCH`
//! rows. It has no world-halt guard of its own; a scheduler halt holds the run, a store write,
//! until the resume.
//!
//! # Act
//!
//! | Effect | Class | Deadline | Idempotency key |
//! |---|---|---|---|
//! | `incident.file.observe` (probe) | store | 30 s | tick id |
//! | `incident.file.run` | store | 600 s | constant: one pass at a time, however long it runs |
//!
//! A look or a pass the store did not answer is tried again after a minute.

use crate::Host;
use std::collections::BTreeMap;
use task_kernel::Settings;

use runtime::event::*;
use serde::{Deserialize, Serialize};
use spira_store::incident::{Payload, Row as IncidentRow};
use spira_store::lc_call::LcClient;

use incident::intake::{self, Env};
use incident::ports::Bd as _;

use super::trigger_groom::{config_input, config_of};
use task_kernel::answers::answered_effect;

pub const NAME: &str = "incident.file";
pub const STREAM: &str = "task.incident.file";
pub const TICK: EventKindTag = "incident.file.tick";

pub const OBSERVE: &str = "incident.file.observe";
pub const RUN: &str = "incident.file.run";
pub const EFFECTS: &[&str] = &[OBSERVE, RUN];

pub const MAP_KEY: &str = "SPIRA_REPO_MAP";
pub const KEYS: &[&str] = &[MAP_KEY, intake::BATCH_KEY];

/// The shortest time between two ticks.
pub const CADENCE_MS: u64 = 1_000;
const OBSERVE_DEADLINE_MS: u64 = 30_000;
const RUN_DEADLINE_MS: u64 = 600_000;
const AFTER_FAILURE_MS: u64 = 60_000;

/// One unfiled row, its text left behind, with what its repository admits now.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Waiting {
    pub row: IncidentRow,
    pub lanes_now: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub rows: Vec<Waiting>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    File,
    /// Nothing to file; look again at this time, if any row's cause moves with the clock.
    Wait(Option<u64>),
}

/// The pure decision over one snapshot at `now_ms`.
pub fn decide(snap: &Snapshot, now_ms: u64) -> Decision {
    let now = (now_ms / 1_000) as i64;
    if snap
        .rows
        .iter()
        .any(|w| intake::eligible(&w.row, w.lanes_now.as_deref(), now))
    {
        return Decision::File;
    }
    let due = snap.rows.iter().filter_map(|w| match w.row.state {
        spira_store::incident::State::Unread => w.row.retry_at,
        spira_store::incident::State::Filing => w.row.claim.as_ref().map(|c| c.until),
        _ => None,
    });
    Decision::Wait(due.min().map(|at| at.max(0) as u64 * 1_000))
}

/// What a pass answers.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Passed {
    pub line: String,
    /// Rows the pass took: each has moved, so another look is worth its cost.
    pub claimed: usize,
    /// Rows it tried to take or file and left unfiled.
    pub failed: usize,
}

/// When to look again after a pass that answered `passed` at `now_ms`; `None` for one that
/// found nothing to take.
pub fn after_pass(passed: &Passed, now_ms: u64) -> Option<u64> {
    if passed.claimed > 0 {
        Some(now_ms + CADENCE_MS)
    } else {
        (passed.failed > 0).then_some(now_ms + AFTER_FAILURE_MS)
    }
}

/// The intake's environment with the repository map this task pins.
fn env_of(config: &BTreeMap<String, String>) -> Env {
    let mut env = Env::load();
    env.repo_map = config
        .get(MAP_KEY)
        .filter(|p| !p.is_empty())
        .map(std::path::PathBuf::from);
    env.known_repos = env
        .repo_map
        .as_deref()
        .map(intake::repo_names_in)
        .unwrap_or_default();
    env
}

/// `incident.file.observe`: the unfiled rows, from the store view.
pub fn run_observe<E: Host>(e: &E, _key: &str, s: &EffectSpec) -> Result<String, String> {
    let env = env_of(&config_of(s)?);
    let lc = LcClient::socket(e.lc_socket());
    let reply = store_view::call_held(&lc, &["incidents", "list"])?;
    if reply.code != 0 {
        return Err(format!("incidents list: {}", reply.why()));
    }
    let rows = incident::real::rows_listed(&reply.out)?
        .into_iter()
        .map(|(_, row)| {
            let lanes_now = env.lanes_of(&intake::route_repo(&env, &row.payload));
            Waiting {
                row: IncidentRow {
                    payload: Payload {
                        reference: row.payload.reference.clone(),
                        ..Payload::default()
                    },
                    reason: None,
                    ..row
                },
                lanes_now,
            }
        })
        .collect();
    serde_json::to_string(&Snapshot { rows }).map_err(|e| e.to_string())
}

/// `incident.file.run`: one pass over the rows.
pub fn run_file<E: Host>(e: &E, _key: &str, s: &EffectSpec) -> Result<String, String> {
    let config = config_of(s)?;
    let batch = intake::parse_batch(
        config
            .get(intake::BATCH_KEY)
            .map(String::as_str)
            .unwrap_or_default(),
    )?;
    let env = env_of(&config);
    if env.db.is_none() {
        return Err("no SPIRA_DB: the incident rows cannot be filed".into());
    }
    let bd = incident::real::RealBd {
        lc: Some(LcClient::socket(e.lc_socket())),
    };
    let rows = bd.incident_rows();
    let report = intake::file_pending(
        &env,
        &*rows,
        &bd,
        &incident::real::RealMailer,
        &incident::real::RealClock,
        &|repo| env.lanes_of(repo),
        intake::now_epoch(),
        batch,
    );
    if let Some(why) = &report.unreadable {
        return Err(format!("the incident rows cannot be read: {why}"));
    }
    serde_json::to_string(&Passed {
        line: report.line(),
        claimed: report.claimed,
        failed: report.failed.len(),
    })
    .map_err(|e| e.to_string())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IncidentFile {
    pub config: BTreeMap<String, String>,
}

impl IncidentFile {
    pub fn from_settings(settings: &impl Settings) -> Result<Self, String> {
        Ok(IncidentFile {
            config: super::pinned(settings, KEYS)?,
        })
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("incident.file/boot", STREAM, EventKind::new(TICK, ""))
    }

    pub fn registration(self) -> Registration {
        Registration::new(NAME, self)
    }
}

impl Handler for IncidentFile {
    fn interests(&self) -> &[EventKindTag] {
        &[TICK, EFFECT_SUCCEEDED, EFFECT_FAILED]
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        if ev.stream.0 != STREAM {
            return vec![];
        }
        if ev.kind.tag == TICK {
            return vec![Command::Probe(EffectSpec::probe(
                OBSERVE,
                config_input(&self.config),
                OBSERVE_DEADLINE_MS,
            ))];
        }
        let Some(effect) = answered_effect(view, ev).filter(|n| n == OBSERVE || n == RUN) else {
            return vec![];
        };
        let again = |at: Option<u64>| at.map(|at| Command::Due { at }).into_iter().collect();
        if ev.kind.tag == EFFECT_FAILED {
            ctx.event().set("incident_file.failed", effect.as_str());
            return again(Some(ev.at + AFTER_FAILURE_MS));
        }
        if effect == RUN {
            let Ok(passed) = serde_json::from_str::<Passed>(&ev.kind.body) else {
                return vec![];
            };
            ctx.event().set("incident_file.pass", passed.line.as_str());
            return again(after_pass(&passed, ev.at));
        }
        let Ok(snap) = serde_json::from_str::<Snapshot>(&ev.kind.body) else {
            return vec![];
        };
        match decide(&snap, ev.at) {
            Decision::File => vec![Command::Effect(EffectSpec::keyed(
                RUN,
                NAME.to_string(),
                config_input(&self.config),
                RUN_DEADLINE_MS,
            ))],
            Decision::Wait(at) => again(at),
        }
    }
}

// ---- the task's row ----

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: crate::Host> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::Looks {
            wakes: &["incidents/"],
            looks: &["lifecycle/", "locks/lifecycle/", "planning/", "readiness/"],
        },
        plane: runtime::Plane::Work,
        signal: &[],
        boot: IncidentFile::boot,
        cadence_ms: |_| CADENCE_MS,
        files: |_| vec![],
        units: |_| vec![],
        forge: &[],
        topics: &[],
        period: None,
        effects: EFFECTS,
        runners: &[(OBSERVE, run_observe), (RUN, run_file)],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: |s| crate::refuse(NAME, IncidentFile::from_settings(s)).registration(),
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    ("incident.file.observe", runtime::pools::EffectClass::Store),
    ("incident.file.run", runtime::pools::EffectClass::Store),
];

#[cfg(test)]
mod tests {
    use super::*;
    use spira_store::incident::{Claim, State};

    fn waiting(state: State, retry_at: Option<i64>, claim_until: Option<i64>) -> Waiting {
        Waiting {
            row: IncidentRow {
                state,
                retry_at,
                claim: claim_until.map(|until| Claim {
                    until,
                    ..Claim::default()
                }),
                ..IncidentRow::default()
            },
            lanes_now: None,
        }
    }

    fn snapshot(rows: Vec<Waiting>) -> Snapshot {
        Snapshot { rows }
    }

    fn event(tag: &str, body: &str, at: u64, id: &str, cause: Option<&str>) -> Event {
        Event {
            id: EventId(id.into()),
            stream: StreamKey(STREAM.into()),
            kind: EventKind::new(tag, body),
            at,
            cause: cause.map(|c| EventId(c.into())),
            correlation: CorrelationId("c".into()),
        }
    }

    fn requested(id: &str, name: &str) -> Event {
        let spec = EffectSpec::probe(name, "", 1);
        let body = serde_json::json!({ "stream": STREAM, "spec": spec }).to_string();
        event(EFFECT_REQUESTED, &body, 1, id, None)
    }

    fn task() -> IncidentFile {
        IncidentFile {
            config: [("SPIRA_REPO_MAP".to_string(), "map-here".to_string())].into(),
        }
    }

    fn answer(asked: &str, tag: &str, body: &str, at: u64) -> Vec<Command> {
        let ev = event(tag, body, at, "ans", Some("req"));
        let mut view = Projection::default();
        view.push(&requested("req", asked));
        view.push(&ev);
        task().handle(&Ctx::new(at, 1), &view, &ev)
    }

    fn due_at(out: &[Command]) -> Vec<u64> {
        out.iter()
            .filter_map(|c| match c {
                Command::Due { at } => Some(*at),
                _ => None,
            })
            .collect()
    }

    #[test_id(t0rmo1f)]
    #[test]
    fn a_pending_row_is_filed_and_nothing_waits() {
        let s = snapshot(vec![waiting(State::Pending, None, None)]);
        assert_eq!(decide(&s, 5_000), Decision::File);
    }

    #[test_id(tj6f97z)]
    #[test]
    fn an_unread_row_is_filed_once_its_retry_time_has_come_and_waits_for_it_before() {
        let s = snapshot(vec![waiting(State::Unread, Some(100), None)]);
        assert_eq!(decide(&s, 99_000), Decision::Wait(Some(100_000)));
        assert_eq!(decide(&s, 100_000), Decision::File);
    }

    #[test_id(t7pv3uk)]
    #[test]
    fn a_row_under_a_live_claim_waits_for_the_claim_to_lapse() {
        let s = snapshot(vec![waiting(State::Filing, None, Some(50))]);
        assert_eq!(decide(&s, 49_999), Decision::Wait(Some(50_000)));
        assert_eq!(decide(&s, 50_000), Decision::File);
    }

    #[test_id(tz2u6zw)]
    #[test]
    fn the_earliest_of_several_causes_is_when_the_next_look_is_due() {
        let s = snapshot(vec![
            waiting(State::Unread, Some(300), None),
            waiting(State::Filing, None, Some(200)),
            waiting(State::Unread, Some(400), None),
        ]);
        assert_eq!(decide(&s, 0), Decision::Wait(Some(200_000)));
    }

    #[test_id(tdyo8wf)]
    #[test]
    fn a_refused_row_waits_on_no_clock_and_is_filed_only_when_its_lanes_changed() {
        let mut w = waiting(State::Refused, None, None);
        w.row.lanes = Some("a".into());
        w.lanes_now = Some("a".into());
        assert_eq!(decide(&snapshot(vec![w.clone()]), 0), Decision::Wait(None));
        w.lanes_now = Some("b".into());
        assert_eq!(decide(&snapshot(vec![w]), 0), Decision::File);
        assert_eq!(decide(&snapshot(vec![]), 0), Decision::Wait(None));
    }

    #[test_id(tjkpq86)]
    #[test]
    fn a_pass_that_claimed_rows_is_looked_at_again_in_a_second_and_one_that_only_failed_in_a_minute(
    ) {
        let pass = |claimed, failed| Passed {
            line: String::new(),
            claimed,
            failed,
        };
        assert_eq!(after_pass(&pass(2, 0), 10), Some(10 + CADENCE_MS));
        assert_eq!(after_pass(&pass(1, 3), 10), Some(10 + CADENCE_MS));
        assert_eq!(after_pass(&pass(0, 1), 10), Some(10 + AFTER_FAILURE_MS));
        assert_eq!(after_pass(&pass(0, 0), 10), None);
    }

    #[test_id(t64v27v)]
    #[test]
    fn a_tick_probes_the_rows_with_the_pinned_config_and_arms_no_timer() {
        let ev = event(TICK, "", 7, "t", None);
        let mut view = Projection::default();
        view.push(&ev);
        let out = task().handle(&Ctx::new(7, 1), &view, &ev);
        let [Command::Probe(p)] = &out[..] else {
            panic!("expected one probe")
        };
        assert_eq!(
            (p.name.as_str(), p.deadline_ms),
            (OBSERVE, OBSERVE_DEADLINE_MS)
        );
        assert_eq!(config_of(p).unwrap(), task().config);
    }

    #[test_id(t0agftn)]
    #[test]
    fn an_observe_answer_with_a_row_to_file_asks_for_one_run_under_a_constant_key() {
        let s = snapshot(vec![waiting(State::Pending, None, None)]);
        let out = answer(
            OBSERVE,
            EFFECT_SUCCEEDED,
            &serde_json::to_string(&s).unwrap(),
            9,
        );
        let [Command::Effect(e)] = &out[..] else {
            panic!("expected one effect")
        };
        assert_eq!(
            (e.name.as_str(), e.key.as_str(), e.deadline_ms),
            (RUN, NAME, RUN_DEADLINE_MS)
        );
    }

    #[test_id(tm07fbe)]
    #[test]
    fn an_observe_answer_with_only_a_retry_pending_asks_to_be_woken_then() {
        let s = snapshot(vec![waiting(State::Unread, Some(100), None)]);
        let out = answer(
            OBSERVE,
            EFFECT_SUCCEEDED,
            &serde_json::to_string(&s).unwrap(),
            9,
        );
        assert_eq!(due_at(&out), [100_000]);
        assert_eq!(out.len(), 1);
    }

    #[test_id(t7omrd3)]
    #[test]
    fn a_failed_look_or_pass_is_tried_again_a_minute_later() {
        for effect in [OBSERVE, RUN] {
            let out = answer(effect, EFFECT_FAILED, "no", 1_000);
            assert_eq!(due_at(&out), [1_000 + AFTER_FAILURE_MS]);
        }
    }

    #[test_id(tv87mx7)]
    #[test]
    fn a_pass_that_claimed_rows_asks_for_a_second_look_and_one_that_found_none_asks_for_nothing() {
        let body = |claimed| {
            serde_json::to_string(&Passed {
                line: "l".into(),
                claimed,
                failed: 0,
            })
            .unwrap()
        };
        assert_eq!(
            due_at(&answer(RUN, EFFECT_SUCCEEDED, &body(3), 500)),
            [500 + CADENCE_MS]
        );
        assert!(answer(RUN, EFFECT_SUCCEEDED, &body(0), 500).is_empty());
    }

    #[test_id(t1qlfaw)]
    #[test]
    fn an_unreadable_answer_an_unknown_effect_and_another_stream_are_ignored() {
        assert!(answer(OBSERVE, EFFECT_SUCCEEDED, "not json", 1).is_empty());
        assert!(answer(RUN, EFFECT_SUCCEEDED, "not json", 1).is_empty());
        assert!(answer("other.effect", EFFECT_SUCCEEDED, "{}", 1).is_empty());
        let mut ev = event(TICK, "", 1, "t", None);
        ev.stream = StreamKey("other".into());
        let mut view = Projection::default();
        view.push(&ev);
        assert!(task().handle(&Ctx::new(1, 1), &view, &ev).is_empty());
    }
}
