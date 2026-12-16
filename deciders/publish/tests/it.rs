//! `publish` through the scheduler's own call path: the row composed from its directory's
//! declaration alone, woken by the causes it declares, reading the open rounds as a declared fact
//! from a served store, asking programs for the observe, the push and the pull request; and
//! resuming the carry the earlier release journaled.

use std::sync::Arc;

use decider::Decider;
use deciders::publish as p;
use runtime::event::{EventKind, Registration};
use runtime::journal::{Journal, StateRow, Turn};
use runtime_host::facts::{StoreFacts, FETCH_BOUND};
use testkit::lc_store::LcStore;

use super::{declared_wake, deliver_forge, registered, times_asked, woken_by_forge, Pins};

const DECLARATION: &str = include_str!("../task.toml");
const ROW: &str = include_str!("../row.toml");

fn registration() -> (task_declaration::Declaration, Registration) {
    registered::<p::Decide>(DECLARATION, ROW, &[("SPIRA_PUBLISH_SETTLE_DEFER_MAX", "3")])
}

/// One repository on a local land ref at `h2`, its forge branch at `forge`.
fn repo_at(forge: &'static str) -> impl Fn(&str) -> Result<String, String> {
    move |_| {
        let repo = p::Repo {
            mode: "queue.local".into(),
            publish_mode: "pr".into(),
            forge_sha: Some(forge.into()),
            head_sha: "h2".into(),
            diverged: Some(false),
            observed_at: 1_000,
            ..p::Repo::default()
        };
        serde_json::to_string(&p::Snapshot {
            repos: [("spira".to_string(), repo)].into(),
            world_running: true,
        })
        .map_err(|e| e.to_string())
    }
}

/// A bead cut into an open round of `elsewhere`, so the store holds a round to list.
fn a_round_cut_for_another_repository(store: &LcStore) {
    store.ok(&["create-bead", "sp-a", "--repo", "elsewhere", "--submitted-tip", "tip1"]);
    let round = serde_json::json!({"owner": "batcher", "head": "head1", "opened": "100"}).to_string();
    store.ok(&[
        "cut", "b-1", "--repo", "elsewhere", "--head", "head1", "--base", "base0", "--members",
        "sp-a:tip1", "--actor", "test", "--round", &round,
    ]);
}

fn rig(store: &LcStore, reg: Registration) -> runtime::taskrig::TaskRig {
    runtime::taskrig::TaskRig::new(1, reg)
        .expect("the row boots")
        .with_facts(Arc::new(StoreFacts {
            lc_socket: store.socket().to_path_buf(),
            bound: FETCH_BOUND,
        }))
}

fn boot(declared: &task_declaration::Declaration) -> (String, EventKind) {
    let (_, stream, tick) = task_kernel::decide::boot_on(
        &declared.name,
        declared.stream.as_deref(),
        declared.tick.as_deref(),
    );
    (stream.to_string(), tick)
}

#[test_id(t3bm06x)]
#[test]
fn the_directory_alone_declares_what_wakes_the_row_what_it_reads_and_the_requests_it_asks() {
    let (declared, _) = registration();
    assert_eq!(declared.name, p::NAME);
    assert_eq!(declared.stream.as_deref(), Some("task.publish"));
    assert_eq!(declared.wakes, ["batches/", "lifecycle/", "planning/", "readiness/"]);
    assert_eq!(declared.reads, ["deliveries/"]);
    assert_eq!(declared.effects, p::EFFECTS);
    assert_eq!(declared.period, None, "a task runs on a cause, not on a period");
    assert_eq!(declared.pools.get(p::PUSH_BRANCH), Some(&task_declaration::Pool::Git));
    assert_eq!(declared.pools.get(p::PR_CREATE), Some(&task_declaration::Pool::Forge));
    assert_eq!(declared.pools.get(p::NOTIFY), Some(&task_declaration::Pool::Store));
    assert_eq!(declared.pools.get(p::PR_TOPIC), Some(&task_declaration::Pool::Host));
    assert_eq!(declared.pools.get(p::RECORD), Some(&task_declaration::Pool::Host));
}

#[test_id(teamu5g)]
#[test]
fn the_row_is_woken_by_a_hand_off_the_land_ref_the_worlds_state_a_stop_and_the_files_and_forge_changes_it_declares(
) {
    let (declared, _) = registration();
    let run = testkit::TempDir::new("publish-wake");
    let keys: Vec<(&str, &str)> = declared.keys.iter().map(|k| (k.as_str(), "1")).collect();
    let pins = Pins::of(&keys, run.path());
    let wake = declared_wake::<p::Decide>(&declared, &pins);
    assert_eq!(wake.topics, ["ref/@land", "world/state", "stop/#"]);
    assert_eq!(wake.min_gap_ms, p::MIN_GAP_MS);
    assert!(wake.files.contains(&run.path().to_path_buf()), "{:?}", wake.files);
    assert!(wake.files.contains(&pins.repo_map));
    assert_eq!(
        <p::Decide as Decider>::FORGE,
        [decider::ForgeKind::PullRequest, decider::ForgeKind::Push]
    );
    let delivers_keys = <p::Decide as Decider>::DELIVERS_KEYS;
    assert!(delivers_keys, "it is told which keys moved");
    assert!(<p::Decide as Decider>::HEARS.contains(&p::PUBLISH_WANTED));
}

#[test_id(tjy9s2b)]
#[test]
fn a_head_the_forge_lacks_is_pushed_and_then_a_pull_request_is_created_and_the_store_records_the_read_under_the_task(
) {
    let store = LcStore::serving("publish-it");
    a_round_cut_for_another_repository(&store);
    let (declared, reg) = registration();
    let mut rig = rig(&store, reg)
        .double(p::OBSERVE, repo_at("h1"))
        .double(p::PUSH_BRANCH, |_| Ok(r#"{"repo":"spira","branch":"spira/publish/1"}"#.into()))
        .double(p::PR_CREATE, |_| Ok(r#"{"pr":9}"#.into()))
        .double(p::RECORD, |_| Ok("{}".into()));
    let (stream, tick) = boot(&declared);
    rig.tick(&stream, tick).expect("the tick runs");
    let asked: Vec<(String, String)> =
        rig.requested().iter().map(|q| (q.name.clone(), q.key.clone())).collect();
    let push = asked
        .iter()
        .position(|(n, k)| n == p::PUSH_BRANCH && k == "spira/branch/h2")
        .unwrap_or_else(|| panic!("no push keyed by repo and head: {asked:?}"));
    let create = asked
        .iter()
        .position(|(n, _)| n == p::PR_CREATE)
        .unwrap_or_else(|| panic!("no pull request after the push: {asked:?}"));
    assert!(push < create, "{asked:?}");
    let read: serde_json::Value =
        serde_json::from_str(&store.ok(&["task-reads"])).expect("task-reads is json");
    assert!(read[p::NAME].to_string().contains("batches/"), "no read under {}: {read}", p::NAME);
}

#[test_id(thtm6mt)]
#[test]
fn a_head_the_forge_already_has_is_asked_for_nothing_beyond_the_observe() {
    let store = LcStore::serving("publish-idle");
    let (declared, reg) = registration();
    let mut rig = rig(&store, reg).double(p::OBSERVE, repo_at("h2"));
    let (stream, tick) = boot(&declared);
    rig.tick(&stream, tick).expect("the tick runs");
    let asked: Vec<String> = rig.requested().iter().map(|q| q.name.clone()).collect();
    assert_eq!(asked, [p::OBSERVE]);
}

#[test_id(tuk0s91)]
#[test]
fn the_first_turn_after_activation_hands_the_observe_the_topics_the_earlier_release_told() {
    let store = LcStore::serving("publish-resume");
    let (declared, reg) = registration();
    let mut rig = rig(&store, reg).double(p::OBSERVE, repo_at("h2"));
    let repo = serde_json::json!({
        "state": "Open", "deferred_ticks": 0, "spent": true,
        "told": { "9": { "state": "GREEN", "fail": "", "at": 7 } },
    });
    rig.journal
        .commit(&Turn {
            state: vec![StateRow {
                task: p::NAME.into(),
                skey: "repos/spira".into(),
                value: serde_json::json!({ "key": "spira", "value": repo }).to_string(),
                at: 0,
            }],
            tasks: [p::NAME.to_string()].into(),
            ..Turn::default()
        })
        .expect("the carry is stored");
    rig.reopen(registration().1).expect("the runtime restarts");
    let (stream, tick) = boot(&declared);
    rig.tick(&stream, tick).expect("the tick runs");
    let observe = rig.requested().iter().find(|q| q.name == p::OBSERVE).expect("the observe is asked");
    let said: p::ObserveIn = serde_json::from_str(&observe.input).unwrap();
    assert_eq!(said.tracked["pr/spira/9"]["state"], "GREEN", "the told state is resumed: {said:?}");
}

fn woken() -> Registration {
    let (declared, reg) = registration();
    woken_by_forge::<p::Decide>(&declared, reg, task_kernel::forge_of!(p::Decide))
}

#[test_id(ttkn7x0)]
#[test]
fn a_push_delivery_whose_read_a_restart_cut_is_read_again_with_no_store_reload() {
    let store = LcStore::serving("publish-restart");
    let (declared, _) = registration();
    let mut rig = rig(&store, woken())
        .double(p::OBSERVE, repo_at("h2"))
        .with_sweep()
        .hanging(p::OBSERVE);
    let (stream, tick) = boot(&declared);
    rig.declare(&declared.name, &stream, tick.clone());
    deliver_forge(&mut rig, "org/app", runtime::ForgeKind::Push, 6);
    rig.advance(1_000).unwrap();
    assert_eq!(times_asked(&rig, p::OBSERVE), 1, "{:?}", rig.requested());

    rig.reopen(woken()).expect("the runtime restarts");
    rig.declare(&declared.name, &stream, tick);
    rig.advance(1_000).unwrap();
    assert_eq!(times_asked(&rig, p::OBSERVE), 2, "{:?}", rig.requested());
    let again = rig.requested().iter().filter(|q| q.name == p::OBSERVE).nth(1).unwrap();
    let said: p::ObserveIn = serde_json::from_str(&again.input).unwrap();
    assert!(said.read, "the delivery's read: {said:?}");
}
