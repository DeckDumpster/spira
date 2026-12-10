//! `incident.file`'s row: the decision is the `incident-file` decider's, called on the decider
//! contract. Here are the look, which reads the incident view and the repository map, and the
//! pass's runner body, which files the rows.

use std::collections::BTreeMap;

use crate::Host;
use decider::{Decider, Values};
pub use deciders::incident_file::*;
use runtime::event::*;
use spira_store::lc_call::LcClient;
use task_kernel::decide::{Decides, Wiring};

use incident::intake::{self, Env};
use incident::ports::Bd as _;

use super::trigger_groom::config_of;

/// The decider on its own stream: it asks for no fact.
pub fn registration(pinned: &BTreeMap<String, String>) -> Registration {
    let values = Values::of(pinned.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    let config = Decide::configure(&values).unwrap_or_else(|e| panic!("{NAME}: {e}"));
    let wiring = Wiring {
        stream: STREAM,
        wake: TICK,
        state: STATE,
        heard: "incident.file.heard",
        source: None,
    };
    Registration::new(NAME, Decides::new(Decide, config, wiring))
}

pub fn boot() -> (&'static str, &'static str, EventKind) {
    ("incident.file/boot", STREAM, EventKind::new(TICK, ""))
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

fn waiting(row: &spira_store::incident::Row, lanes_now: Option<String>) -> Waiting {
    Waiting {
        state: row.state.as_str().into(),
        retry_at: row.retry_at,
        claim_until: row.claim.as_ref().map(|c| c.until),
        lanes: row.lanes.clone(),
        lanes_now,
    }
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
        .map(|(_, row)| waiting(&row, env.lanes_of(&intake::route_repo(&env, &row.payload))))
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

// ---- the task's row ----

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: crate::Host> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::Looks {
            wakes: &["incidents/"],
            looks: &["facts/", "lifecycle/", "locks/lifecycle/", "planning/", "readiness/"],
        },
        plane: runtime::Plane::Work,
        signal: &[],
        boot,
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
        build: |s| registration(&task_kernel::shape::pin(s, NAME, KEYS)),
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

    #[test_id(t8fewtd)]
    #[test]
    fn the_batch_key_the_decider_pins_is_the_one_the_pass_reads() {
        assert_eq!(BATCH_KEY, intake::BATCH_KEY);
    }

    #[test_id(tk59pk6)]
    #[test]
    fn each_state_a_row_can_be_in_is_one_the_decider_files_when_its_cause_has_come() {
        use spira_store::incident::State;
        for state in [State::Pending, State::Filing, State::Refused, State::Unread] {
            let rows = vec![Waiting {
                state: state.as_str().into(),
                lanes: Some("then".into()),
                lanes_now: Some("now".into()),
                ..Waiting::default()
            }];
            assert_eq!(judge(&Snapshot { rows }, 1_000), Verdict::File, "{state:?}");
        }
    }

    #[test_id(t19vcam)]
    #[test]
    fn a_refused_row_is_filed_once_its_repository_admits_other_lanes_than_it_was_judged_against() {
        let row = spira_store::incident::Row {
            state: spira_store::incident::State::Refused,
            lanes: Some("then".into()),
            ..Default::default()
        };
        let verdict = |now: &str| {
            let rows = vec![waiting(&row, Some(now.into()))];
            judge(&Snapshot { rows }, 1_000)
        };
        assert_eq!(verdict("now"), Verdict::File);
        assert_ne!(verdict("then"), Verdict::File);
    }

    #[test_id(tsorgl0)]
    #[test]
    fn a_claimed_row_is_waited_on_until_its_claim_runs_out() {
        let row = spira_store::incident::Row {
            state: spira_store::incident::State::Filing,
            claim: Some(spira_store::incident::Claim {
                by: "b".into(),
                until: 5_000,
                events: 1,
            }),
            ..Default::default()
        };
        let at = |now_ms| judge(&Snapshot { rows: vec![waiting(&row, None)] }, now_ms);
        assert_ne!(at(1_000), Verdict::File);
        assert_eq!(at(6_000_000), Verdict::File);
    }
}
