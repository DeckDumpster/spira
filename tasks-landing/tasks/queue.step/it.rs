//! `queue.step` through the scheduler's own call path: its row as the host composes it, the
//! engine fetching the store reads it declares from a served `spira-lc` store, and the registry,
//! git and forge reads answered by doubles.

#[macro_use]
extern crate spira_test_id;

use std::sync::{Arc, Mutex};

use runtime::taskrig::TaskRig;
use runtime_host::facts::StoreFacts;
use tasks_landing::queue_step as qs;
use testkit::lc_store::LcStore;

const TIP: &str = "tip1";
const HEAD: &str = "head1";

fn bead_event(store: &LcStore, id: &str, expect: &str, version: &str, kind: &str) {
    store.ok(&[
        "event",
        "bead",
        id,
        "--expect",
        expect,
        "--version",
        version,
        "--actor",
        "test",
        "--kind",
        kind,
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
        "cut",
        "b-1",
        "--repo",
        "spira",
        "--head",
        HEAD,
        "--base",
        "base0",
        "--members",
        &format!("{id}:{TIP}"),
        "--actor",
        "test",
        "--round",
        &round,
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

/// A green pull request for every repository asked about; the batches it was asked about are kept.
fn green_forge(
    seen: Arc<Mutex<Vec<qs::OpenBatch>>>,
) -> impl Fn(&str) -> Result<String, String> + Send + Sync + 'static {
    move |input| {
        let ask: qs::ForgeAsk = serde_json::from_str(input).map_err(|e| e.to_string())?;
        seen.lock().unwrap().extend(
            ask.snapshot
                .repos
                .values()
                .filter_map(|r| r.open_batch.clone()),
        );
        green_answer(&ask)
    }
}

fn green_answer(ask: &qs::ForgeAsk) -> Result<String, String> {
    let said = |reads: &qs::RepoReads| match reads.batch {
        Some(qs::ForgePlan::Read(_)) => qs::RepoAnswer {
            pr_state: Some("OPEN".into()),
            status: Some("green".into()),
            ..qs::RepoAnswer::default()
        },
        _ => qs::RepoAnswer::default(),
    };
    serde_json::to_string(&qs::ForgeAnswer {
        repos: ask
            .repos
            .iter()
            .map(|(n, r)| (n.clone(), said(r)))
            .collect(),
    })
    .map_err(|e| e.to_string())
}

fn pinned() -> std::collections::BTreeMap<String, String> {
    qs::KEYS
        .iter()
        .map(|k| (k.to_string(), String::new()))
        .collect()
}

#[test_id(tpm6z2e)]
#[test]
fn a_green_batch_in_the_store_is_pushed_by_its_branch_and_head_then_landed_and_the_store_records_the_read_under_the_task(
) {
    let store = LcStore::serving("queue-step-it");
    batch_in_delivery(&store, "sp-a");
    let batches = Arc::new(Mutex::new(vec![]));
    let mut rig = TaskRig::new(1, qs::registration(pinned()))
        .expect("the row boots")
        .with_facts(Arc::new(StoreFacts {
            lc_socket: store.socket().to_path_buf(),
            bound: runtime_host::facts::FETCH_BOUND,
        }))
        .double(qs::OBSERVE, registry_and_git)
        .double(qs::FORGE_READ, green_forge(batches.clone()))
        .double(qs::PUSH, |_| Ok("{}".into()))
        .double(qs::LAND, |_| Ok("{}".into()))
        .double(qs::CLOSE_BEAD, |_| Ok("{}".into()));
    let (_, stream, tick) = qs::boot();
    rig.tick(stream, tick).expect("the tick runs");
    let asked: Vec<(String, String)> = rig
        .requested()
        .iter()
        .map(|q| (q.name.clone(), q.key.clone()))
        .collect();
    let push = asked
        .iter()
        .position(|(n, k)| n == qs::PUSH && k == &format!("spira/queue/b-1/{HEAD}"))
        .unwrap_or_else(|| panic!("no push keyed by branch and head: {asked:?}"));
    let land = asked
        .iter()
        .position(|(n, _)| n == qs::LAND)
        .unwrap_or_else(|| panic!("no land after the push: {asked:?}"));
    assert!(push < land, "{asked:?}");
    assert_eq!(asked[land].1, "b-1/0", "{asked:?}");
    assert_eq!(
        batches.lock().unwrap().first(),
        Some(&qs::OpenBatch {
            id: "b-1".into(),
            pr: Some(41),
            branch: "queue/b-1".into(),
            sealed_head: HEAD.into(),
            members: vec!["sp-a".into()],
            batcher_owned: true,
            owner: "batcher".into(),
            ..qs::OpenBatch::default()
        }),
        "the store's round as the decider decoded it"
    );
    let landed = asked
        .iter()
        .position(|(n, _)| n == qs::CLOSE_BEAD)
        .expect("each member is closed once it landed");
    assert!(land < landed, "{asked:?}");
    let read: serde_json::Value =
        serde_json::from_str(&store.ok(&["task-reads"])).expect("task-reads is json");
    let prefixes = read[qs::NAME].to_string();
    assert!(
        prefixes.contains("lifecycle/"),
        "no read recorded under {}: {read}",
        qs::NAME
    );
}

#[test_id(tzc3wq9)]
#[test]
fn a_store_holding_no_open_batch_asks_the_forge_nothing_and_pushes_nothing() {
    let store = LcStore::serving("queue-step-idle");
    let mut rig = TaskRig::new(1, qs::registration(pinned()))
        .expect("the row boots")
        .with_facts(Arc::new(StoreFacts {
            lc_socket: store.socket().to_path_buf(),
            bound: runtime_host::facts::FETCH_BOUND,
        }))
        .double(qs::OBSERVE, registry_and_git);
    let (_, stream, tick) = qs::boot();
    rig.tick(stream, tick).expect("the tick runs");
    let asked: Vec<String> = rig.requested().iter().map(|q| q.name.clone()).collect();
    assert_eq!(asked, [qs::OBSERVE], "{asked:?}");
}

#[test_id(tj9ya4h)]
#[test]
fn what_the_decider_copies_of_the_queues_and_the_kits_rules_decide_is_what_the_originals_decide() {
    assert_eq!(qs::CARRY_BYTES, task_kernel::CARRY_BYTES);
    let samples = [
        "red\nred-suite: unit lint\nred-suite: unit",
        "green",
        "red-suite: \n",
        "",
    ];
    for s in samples {
        assert_eq!(
            qs::red_suites_csv(s),
            queue::ops::verdict::red_suites_csv(s),
            "{s:?}"
        );
    }
    for status in ["provision_fault", "green", "red", "pending", ""] {
        assert_eq!(
            qs::normalize_status(status),
            queue::ops::verdict::normalize_status(status)
        );
    }
    for (owner, actor) in [
        ("concierge", "verdict"),
        ("concierge", "concierge"),
        ("batcher", "verdict"),
    ] {
        assert_eq!(
            qs::concierge_claimed(owner, actor),
            queue::ops::concierge_claimed(owner, actor),
            "{owner} {actor}"
        );
    }
    for (retries, max) in [(0, 2), (1, 2), (2, 2), (3, 2)] {
        assert_eq!(
            qs::classify_fault_rerun(retries, max),
            queue::ops::verdict::classify_fault_rerun(retries, max)
        );
    }
    for tag in [qs::CUT_WANTED, qs::PUBLISH_WANTED, qs::SETTLE_WANTED, "x"] {
        let ours: Vec<&str> = qs::hand_off_targets(tag).to_vec();
        let theirs: Vec<&str> = task_kernel::shape::targets(tag).to_vec();
        assert_eq!(
            ours,
            if tag == qs::SETTLE_WANTED {
                vec![]
            } else {
                theirs
            },
            "{tag}"
        );
    }
    assert_eq!(qs::STREAM, task_kernel::shape::QUEUE_STEP_STREAM);
    assert_eq!(
        qs::unit_key("r", "b1", "judgement", 1),
        task_kernel::akit::unit_key("r", "b1", "judgement", 1)
    );
}

#[test_id(tk5vb8w)]
#[test]
fn the_forge_read_says_a_red_check_naming_tests_is_one_the_flip_rerun_takes_and_one_naming_a_suite_is_not(
) {
    let plan = qs::Reads {
        pr: "41".into(),
        branch: "queue/b-1".into(),
        batcher_owned: true,
        held: None,
        check_when_ended: false,
    };
    let forge = |status: &'static str| {
        move |verb: &str, _: &[&str]| -> Result<String, String> {
            Ok(match verb {
                "pr-state" => "OPEN".into(),
                _ => status.into(),
            })
        }
    };
    let named = "red\nfailed-step: Tests\nstep-log: FAILED tests/test_a.py::test_one - boom\nstep-log: 1 failed";
    assert!(
        queue::ops::verdict::flip_candidate(named).is_some(),
        "the sample names one test"
    );
    let (_, status, candidate) = qs::read_plan(&forge(named), &plan).unwrap();
    assert_eq!((status.as_deref(), candidate), (Some(named), true));
    let suite = "red\nred-suite: unit";
    assert!(!qs::read_plan(&forge(suite), &plan).unwrap().2);
}

#[test_id(tl2cu7r)]
#[test]
fn what_the_decider_tells_of_a_pull_request_and_what_it_holds_on_the_held_row_is_what_the_kits_say()
{
    let ours = &mut qs::told::Told::default();
    let theirs = &mut task_kernel::pr_told::Told::default();
    let steps = [
        (7, "OPENED", "", 10),
        (7, "OPENED", "", 20),
        (7, "FAIL RED", "build", 30),
        (7, "FAIL RED", "lint,build", 40),
        (7, "FAIL RED", "build,lint", 50),
        (7, "GREEN", "", 60),
        (8, "OPENED", "", 70),
        (7, "MERGED", "", 80),
    ];
    for (pr, state, fail, at) in steps {
        assert_eq!(
            ours.say("r", pr, state, "", fail, at),
            theirs.say("r", pr, state, "", fail, at),
            "{pr} {state} {fail}"
        );
        assert_eq!(ours.open_topics("r"), theirs.open_topics("r"));
    }
    ours.forget_open_except(0);
    theirs.forget_open_except(0);
    assert_eq!(ours.open_topics("r"), theirs.open_topics("r"));
    let topics = theirs.open_topics("r");
    let (a, b) = (
        qs::told::act("queue.step.pr_topic", &topics),
        task_kernel::pr_told::act("queue.step.pr_topic", &topics),
    );
    assert_eq!((a.key, a.input), (b.key, b.input));
    let standing = |id: &str, subject: &str, line: &str| {
        (id.to_string(), subject.to_string(), line.to_string())
    };
    let held = [
        standing("b1:1:concierge", "r", "batch b1 held"),
        standing("b2:1:concierge", "s", &"long ".repeat(400)),
        standing("b3:1:concierge", "r", "batch b3 held"),
    ];
    let (mut mine, mut kit) = (
        qs::watched::Watched::default(),
        task_kernel::watch_topics::Watched::default(),
    );
    for now in [1_000, 2_000] {
        let mine_held = held
            .iter()
            .map(|(id, subject, line)| mine.kept(id, subject, || line.clone()))
            .collect();
        let kit_held = held
            .iter()
            .map(|(id, subject, line)| kit.kept(id, subject, || line.clone()))
            .collect();
        let (a, b) = (
            mine.pass("queue-held", mine_held, now),
            kit.pass("queue-held", kit_held, now),
        );
        assert_eq!(
            a.map(|a| (a.key, a.input)),
            b.map(|b| (b.key, b.input)),
            "at {now}"
        );
    }
}

/// The carry the decider makes of a red batch of `r` read at 1 000 ms, with `q` holding none.
fn judging_carry() -> qs::Carry {
    use decider::{Asked, Decider, Event, Input, Outcome};
    let batch = qs::OpenBatch {
        id: "b1".into(),
        version: 3,
        pr: Some(41),
        branch: "queue/b1".into(),
        sealed_head: HEAD.into(),
        batcher_owned: true,
        owner: "batcher".into(),
        ..qs::OpenBatch::default()
    };
    let repo = |open_batch| qs::Repo {
        mode: "queue.local".into(),
        lc_ok: true,
        base_sha: "base1".into(),
        open_batch,
        ..qs::Repo::default()
    };
    let reads = qs::RepoReads {
        batch: Some(qs::ForgePlan::Read(qs::Reads {
            pr: "41".into(),
            branch: "queue/b1".into(),
            batcher_owned: true,
            held: None,
            check_when_ended: false,
        })),
        ..qs::RepoReads::default()
    };
    let ask = qs::ForgeAsk {
        snapshot: qs::Snapshot {
            repos: [
                ("r".to_string(), repo(Some(batch))),
                ("q".to_string(), repo(None)),
            ]
            .into(),
            world_running: true,
            batches_on_store: true,
        },
        repos: [
            ("r".to_string(), reads),
            ("q".to_string(), qs::RepoReads::default()),
        ]
        .into(),
    };
    let red = qs::RepoAnswer {
        pr_state: Some("OPEN".into()),
        status: Some("red".into()),
        ..qs::RepoAnswer::default()
    };
    let event = Event::Answered {
        asked: Asked {
            name: qs::FORGE_READ.into(),
            input: serde_json::to_string(&ask).unwrap(),
        },
        outcome: Outcome::Succeeded(
            serde_json::to_string(&qs::ForgeAnswer {
                repos: [("r".to_string(), red)].into(),
            })
            .unwrap(),
        ),
    };
    qs::Decide::default()
        .decide(&Input {
            event: &event,
            now_ms: 1_000,
            facts: Err("a forge answer reads no store fact"),
            delivered: &[],
            carried: &qs::Carry::default(),
            config: &qs::Config::default(),
        })
        .carry
}

#[test_id(tte48kn)]
#[test]
fn the_task_table_shows_one_wait_per_waiting_repo_of_the_carry_and_one_fault_for_a_body_it_cannot_read(
) {
    let body = serde_json::to_string(&judging_carry()).unwrap();
    let waits = tasks_landing::waits_of(qs::NAME, &body).expect("queue.step reads its waits");
    let seen: Vec<_> = waits
        .iter()
        .map(|w| (w.on.as_str(), w.repo.as_deref(), w.since_ms))
        .collect();
    assert_eq!(seen, [("unit", Some("r"), Some(1_000))]);
    assert_eq!(tasks_landing::waits_of(qs::NAME, ""), Some(vec![]));
    let unreadable = tasks_landing::waits_of(qs::NAME, "{not json").unwrap();
    let ids: Vec<&str> = unreadable.iter().map(|w| w.id.as_str()).collect();
    assert_eq!(ids, ["carry unreadable"]);
}
