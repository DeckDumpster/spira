//! `queue.step` through the scheduler's own call path: the row composed from its directory's
//! declaration alone, woken by the causes it declares, reading the open rounds as declared facts
//! from a served store, asking programs for the observe, the forge read, the push and the land,
//! and the store for the close of each member; and resuming the carry the earlier release
//! journaled.

use std::sync::{Arc, Mutex};

use decider::Decider;
use deciders::queue_step as qs;
use runtime::event::{EventKind, Registration};
use runtime::journal::{Journal, StateRow, Turn};
use runtime_host::facts::{store_call, StoreFacts, FETCH_BOUND, STORE_CALL};
use testkit::lc_store::LcStore;

use super::{declared_wake, registered, Pins};

const DECLARATION: &str = include_str!("../task.toml");
const ROW: &str = include_str!("../row.toml");
const TIP: &str = "tip1";
const HEAD: &str = "head1";

fn registration() -> (task_declaration::Declaration, Registration) {
    registered::<qs::Decide>(DECLARATION, ROW, &[])
}

fn bead_event(store: &LcStore, id: &str, expect: &str, version: &str, kind: &str) {
    store.ok(&[
        "event", "bead", id, "--expect", expect, "--version", version, "--actor", "test", "--kind", kind,
    ]);
}

/// Bead `id` certified at `TIP` and cut into an open forge batch `b-1` of `spira`, so it is
/// IN_DELIVERY.
fn batch_in_delivery(store: &LcStore, id: &str) {
    store.ok(&["create-bead", id, "--repo", "spira", "--submitted-tip", TIP]);
    let row: serde_json::Value =
        serde_json::from_str(&store.ok(&["list", "--ids", id])).expect("list is json");
    let version = row[0]["version"].to_string().trim_matches('"').to_string();
    let pass = format!(r#"{{"GatePass":{{"tip":"{TIP}","gate_key":"k1"}}}}"#);
    bead_event(store, id, "SUBMITTED", &version, &pass);
    let round = serde_json::json!({
        "forge.phase": "armed", "owner": "batcher", "branch": "queue/b-1", "head": HEAD,
        "members": format!("{id}:{TIP}"), "pr": "41", "opened": "100",
    })
    .to_string();
    store.ok(&[
        "cut", "b-1", "--repo", "spira", "--head", HEAD, "--base", "base0", "--members",
        &format!("{id}:{TIP}"), "--actor", "test", "--round", &round,
    ]);
}

/// The registry, files and git as they stand: one repository landing on a local ref at `base1`.
fn registry_and_git(_: &str) -> Result<String, String> {
    let repo = qs::Repo {
        mode: "queue.local".into(),
        base_sha: "base1".into(),
        ..qs::Repo::default()
    };
    serde_json::to_string(&qs::Snapshot {
        repos: [("spira".to_string(), repo)].into(),
        world_running: true,
        batches_on_store: true,
    })
    .map_err(|e| e.to_string())
}

/// A green pull request for every batch the forge read is asked about.
fn green_forge(input: &str) -> Result<String, String> {
    let ask: qs::ForgeAsk = serde_json::from_str(input).map_err(|e| e.to_string())?;
    let said = |reads: &qs::RepoReads| match reads.batch {
        Some(qs::ForgePlan::Read(_)) => qs::RepoAnswer {
            pr_state: Some("OPEN".into()),
            status: Some("green".into()),
            ..qs::RepoAnswer::default()
        },
        _ => qs::RepoAnswer::default(),
    };
    serde_json::to_string(&qs::ForgeAnswer {
        repos: ask.repos.iter().map(|(n, r)| (n.clone(), said(r))).collect(),
    })
    .map_err(|e| e.to_string())
}

type Called = Arc<Mutex<Vec<(Vec<String>, Option<String>, Result<String, String>)>>>;

/// The rig over `store`, a store call run on that store as the scheduler runs it and kept.
fn rig(store: &LcStore, reg: Registration) -> (runtime::taskrig::TaskRig, Called) {
    let called: Called = Arc::default();
    let (socket, kept) = (store.socket().to_path_buf(), called.clone());
    let rig = runtime::taskrig::TaskRig::new(1, reg)
        .expect("the row boots")
        .with_facts(Arc::new(StoreFacts {
            lc_socket: store.socket().to_path_buf(),
            bound: FETCH_BOUND,
        }))
        .double(qs::OBSERVE, registry_and_git)
        .double(qs::FORGE_READ, green_forge)
        .double(qs::PUSH, |_| Ok("{}".into()))
        .double(qs::LAND, |_| Ok("{}".into()))
        .double(STORE_CALL, move |input| {
            let said = runtime::ports::task_scope::as_task(qs::NAME, || {
                store_call(&socket, FETCH_BOUND, input)
            });
            kept.lock().unwrap().push((
                decider::store_argv(input).unwrap_or_default(),
                decider::store_body(input),
                said.clone(),
            ));
            said
        });
    (rig, called)
}

fn boot(declared: &task_declaration::Declaration) -> (String, EventKind) {
    let (_, stream, tick) = task_kernel::decide::boot_on(
        &declared.name,
        declared.stream.as_deref(),
        declared.tick.as_deref(),
    );
    (stream.to_string(), tick)
}

fn asked(rig: &runtime::taskrig::TaskRig) -> Vec<(String, String)> {
    rig.requested().iter().map(|q| (q.name.clone(), q.key.clone())).collect()
}

#[test_id(tbf2ad4)]
#[test]
fn the_directory_alone_declares_what_wakes_the_row_what_it_reads_and_the_requests_it_asks() {
    let (declared, _) = registration();
    assert_eq!(declared.name, qs::NAME);
    assert_eq!(declared.stream.as_deref(), Some("task.queue.step"));
    assert_eq!(declared.wakes, ["batches/", "lifecycle/"]);
    assert_eq!(declared.reads, ["planning/", "readiness/"]);
    assert_eq!(declared.effects.len(), qs::EFFECTS.len());
    for effect in qs::EFFECTS {
        assert!(declared.effects.iter().any(|e| e == effect), "{effect}");
    }
    assert!(declared.effects.iter().any(|e| e == STORE_CALL), "the close is a store call");
    assert_eq!(declared.period, None, "a task runs on a cause, not on a period");
    for settled in [qs::LAND, qs::NOTIFY, qs::OBSERVE, qs::RECONCILE, qs::SWEEP, qs::EJECT] {
        assert_eq!(declared.pools.get(settled), Some(&task_declaration::Pool::Store), "{settled}");
    }
    assert_eq!(declared.pools.get(qs::PUSH), Some(&task_declaration::Pool::Git));
    assert_eq!(declared.pools.get(qs::JUDGEMENT), Some(&task_declaration::Pool::Unit));
    assert_eq!(declared.pools.get(qs::PR_TOPIC), Some(&task_declaration::Pool::Host));
    assert_eq!(declared.pools.get(STORE_CALL), None, "the store call has the scheduler's own class");
}

#[test_id(trqqums)]
#[test]
fn the_row_is_woken_by_the_land_ref_the_worlds_state_a_stop_and_the_files_and_forge_changes_it_declares() {
    let (declared, _) = registration();
    let run = testkit::TempDir::new("queue-step-wake");
    let keys: Vec<(&str, &str)> = declared.keys.iter().map(|k| (k.as_str(), "1")).collect();
    let pins = Pins::of(&keys, run.path());
    let wake = declared_wake::<qs::Decide>(&declared, &pins);
    assert_eq!(wake.reads, ["batches/", "lifecycle/"]);
    assert_eq!(wake.topics, ["ref/@land", "world/state", "stop/#"]);
    assert_eq!(wake.min_gap_ms, 120_000);
    for dir in [run.path().to_path_buf(), run.path().join("stack-conflict")] {
        assert!(wake.files.contains(&dir), "{dir:?} in {:?}", wake.files);
    }
    assert!(wake.files.contains(&pins.repo_map));
    assert_eq!(
        <qs::Decide as Decider>::FORGE,
        [decider::ForgeKind::Check, decider::ForgeKind::PullRequest]
    );
    for heard in [qs::SETTLE_WANTED, unit_model::UNIT_RAN] {
        assert!(<qs::Decide as Decider>::HEARS.contains(&heard), "{heard}");
    }
}

#[test_id(t18vqsh)]
#[test]
fn a_green_batch_in_the_store_is_pushed_then_landed_and_each_member_is_closed_by_a_store_call_under_the_task(
) {
    let store = LcStore::serving("queue-step-it");
    batch_in_delivery(&store, "sp-a");
    let (declared, reg) = registration();
    let (mut rig, called) = rig(&store, reg);
    let (stream, tick) = boot(&declared);
    rig.tick(&stream, tick).expect("the tick runs");
    let asked = asked(&rig);
    let position = |name: &str| {
        asked
            .iter()
            .position(|(n, _)| n == name)
            .unwrap_or_else(|| panic!("no {name}: {asked:?}"))
    };
    assert_eq!(asked[position(qs::PUSH)].1, format!("spira/queue/b-1/{HEAD}"));
    assert_eq!(asked[position(qs::LAND)].1, "b-1/0");
    assert!(position(qs::PUSH) < position(qs::LAND), "{asked:?}");
    assert!(position(qs::LAND) < position(STORE_CALL), "{asked:?}");
    let called = called.lock().unwrap();
    let (argv, body, said) = &called[0];
    assert_eq!(
        argv,
        &["close", "sp-a", "--reason-file", "-", "--actor", qs::NAME].map(String::from).to_vec()
    );
    assert_eq!(body.as_deref(), Some(round_codes::land_close_reason(HEAD).as_str()));
    let why = said.as_ref().expect_err("the store refuses to close a member it has not landed");
    assert!(why.contains("sp-a"), "the served store answered for the member: {why}");
    let read: serde_json::Value =
        serde_json::from_str(&store.ok(&["task-reads"])).expect("task-reads is json");
    assert!(
        read[qs::NAME].to_string().contains("lifecycle/"),
        "no read recorded under {}: {read}",
        qs::NAME
    );
}

#[test_id(tczw2cv)]
#[test]
fn a_store_holding_no_open_batch_asks_the_forge_nothing_and_pushes_nothing() {
    let store = LcStore::serving("queue-step-idle");
    let (declared, reg) = registration();
    let (mut rig, _) = rig(&store, reg);
    let (stream, tick) = boot(&declared);
    rig.tick(&stream, tick).expect("the tick runs");
    let names: Vec<String> = asked(&rig).into_iter().map(|(n, _)| n).collect();
    assert_eq!(names, [qs::OBSERVE]);
}

/// The rows the earlier release journaled for a repository held in `state` with its judgement leg
/// `leg` running and pull request 41 told as open, as `local/main` writes them.
fn journaled_rows(state: &str, leg: Option<&str>) -> Vec<StateRow> {
    let repo = serde_json::json!({
        "state": state, "lock_skips": 0, "fault_retries": 0, "red_streak": 0, "alarmed_head": null,
        "last_check": "red", "batch": "b-1:3", "leg": leg, "leg_at_ms": 1_000,
        "told": { "41": { "state": "OPENED", "fail": "", "at": 7 } },
    });
    [
        ("repos/spira", serde_json::json!({ "key": "spira", "value": repo })),
        ("watch", serde_json::json!({ "held": [], "published": {} })),
    ]
    .into_iter()
    .map(|(skey, value)| StateRow {
        task: qs::NAME.into(),
        skey: skey.into(),
        value: value.to_string(),
        at: 0,
    })
    .collect()
}

#[test_id(t0uixyg)]
#[test]
fn the_first_turn_after_activation_hands_the_observe_the_topics_told_and_reads_the_leg_in_flight_that_the_earlier_release_journaled(
) {
    let store = LcStore::serving("queue-step-resume");
    let (declared, reg) = registration();
    let (mut rig, _) = rig(&store, reg);
    rig.journal
        .commit(&Turn {
            state: journaled_rows("Judging", Some("verdict.spira.b-1.1")),
            tasks: [qs::NAME.to_string()].into(),
            ..Turn::default()
        })
        .expect("the carry is stored");
    rig.reopen(registration().1).expect("the runtime restarts");
    let (stream, tick) = boot(&declared);
    rig.tick(&stream, tick).expect("the tick runs");
    let requested = rig.requested();
    let observe = requested.iter().find(|q| q.name == qs::OBSERVE).expect("the observe is asked");
    let said: qs::ObserveIn = serde_json::from_str(&observe.input).unwrap();
    assert_eq!(said.tracked["pr/spira/41"]["state"], "OPENED", "the told state is resumed");
    let leg = requested
        .iter()
        .find(|q| q.name == unit_model::UNIT_FACTS)
        .expect("the leg in flight is read, so one whose unit.ran was lost still ends");
    assert!(leg.input.contains("verdict.spira.b_2d1.1"), "{}", leg.input);
}

#[test_id(tdlmhn3)]
#[test]
fn a_land_whose_answer_was_lost_at_a_restart_is_asked_again_of_the_program_that_settles_it_from_the_batchs_record(
) {
    let step = qs::Step {
        repo: "spira".into(),
        batch: "b-1".into(),
        version: 3,
        head: HEAD.into(),
        key: "b-1/3".into(),
        ..qs::Step::default()
    };
    let lost = decider::Event::Answered {
        asked: decider::Asked {
            name: qs::LAND.into(),
            input: serde_json::to_string(&step).unwrap(),
        },
        outcome: decider::Outcome::TimedOut { lost_at_restart: true },
    };
    let rows = journaled_rows("Landing", None);
    let repo: qs::RepoCarry =
        serde_json::from_str::<serde_json::Value>(&rows[0].value).map(|v| serde_json::from_value(v["value"].clone()).unwrap()).unwrap();
    let carried = qs::Carry { repos: [("spira".to_string(), repo)].into(), ..qs::Carry::default() };
    let turn = qs::Decide::default().decide(&decider::Input {
        event: &lost,
        now_ms: 5_000,
        facts: Err("an answer reads no store fact"),
        delivered: &[],
        carried: &carried,
        config: &qs::Config::default(),
    });
    let again: Vec<&str> = turn
        .effects
        .iter()
        .filter_map(|e| match e {
            decider::Effect::Request(r) => Some(r.name.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(again, [qs::LAND], "no close is asked until the land is answered");
}
