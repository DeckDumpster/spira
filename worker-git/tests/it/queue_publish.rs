// The requests queue.step and publish make of the git program, through the service's `Effects`:
// with the built program running each is answered by it, and with it not running each fails naming
// it while a request no program hosts still runs; and the land it settles from the batch's record.

use deciders::{publish as pb, queue_step as qs};
use testkit::lc_store::LcStore;

use runtime::EffectSpec;

use super::{ask, ask_in, hosted, World, OTHER_TASK, WORKER};

const HOSTED: &[&str] = &[
    qs::OBSERVE,
    qs::FORGE_READ,
    qs::PUSH,
    qs::LAND,
    qs::PR_CLOSE,
    qs::CANCEL_RUNS,
    qs::RERUN,
    qs::JUDGEMENT,
    qs::EJECT,
    qs::RECONCILE,
    qs::SWEEP,
    qs::RECORD,
    pb::OBSERVE,
    pb::PUSH_BRANCH,
    pb::PUSH_FORGE,
    pb::PR_CREATE,
    pb::PR_CLOSE,
    pb::CANCEL_RUNS,
    pb::RETIRE,
    pb::RERUN,
    pb::RECORD,
    pb::SETTLE,
    pb::START_CI,
];

#[test_id(ty5pl6n)]
#[test]
fn each_queue_step_and_publish_request_that_leaves_the_store_is_answered_by_the_running_program() {
    for name in HOSTED {
        if let Err(why) = ask(true, name, "not an input") {
            assert!(
                !why.contains("runs no effect") && !why.contains("not running"),
                "{name}: {why}"
            );
        }
    }
}

#[test_id(txb2ckd)]
#[test]
fn with_the_program_not_running_each_such_request_fails_naming_it_and_a_request_no_program_hosts_still_runs(
) {
    for name in HOSTED {
        let why = ask(false, name, "{}").unwrap_err();
        assert!(
            why.contains(WORKER) && why.contains("not running"),
            "{name}: {why}"
        );
    }
    let other = ask(false, OTHER_TASK, "");
    assert!(
        other.as_ref().err().is_none_or(|why| !why.contains(WORKER)),
        "{other:?}"
    );
}

/// Batch `b-1` of `spira` cut and brought to GREEN at version 3.
fn green_batch(store: &LcStore) {
    store.ok(&[
        "create-bead",
        "sp-a",
        "--repo",
        "spira",
        "--submitted-tip",
        "tip1",
    ]);
    let row: serde_json::Value =
        serde_json::from_str(&store.ok(&["list", "--ids", "sp-a"])).unwrap();
    let version = row[0]["version"].to_string().trim_matches('"').to_string();
    let pass = r#"{"GatePass":{"tip":"tip1","gate_key":"k1"}}"#;
    store.ok(&[
        "event",
        "bead",
        "sp-a",
        "--expect",
        "SUBMITTED",
        "--version",
        &version,
        "--actor",
        "test",
        "--kind",
        pass,
    ]);
    store.ok(&[
        "cut",
        "b-1",
        "--repo",
        "spira",
        "--head",
        "H",
        "--base",
        "B",
        "--members",
        "sp-a:tip1",
        "--actor",
        "test",
    ]);
    for (expect, version, kind) in [
        ("OPEN", "1", r#"{"CiStarted":{"run":"r1"}}"#),
        ("CI_RUNNING", "2", r#""Green""#),
    ] {
        store.ok(&[
            "event",
            "batch",
            "b-1",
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
}

fn step(version: u64) -> qs::Step {
    qs::Step {
        repo: "spira".into(),
        batch: "b-1".into(),
        version,
        head: "M1".into(),
        ..qs::Step::default()
    }
}

fn lc(store: &LcStore) -> queue::real::RealLc {
    queue::real::RealLc {
        bin: None,
        client: Some(spira_store::lc_call::LcClient::socket(store.socket())),
    }
}

struct Recorded {
    asked: std::sync::Mutex<Vec<String>>,
}

impl spira_store::lc_call::Transport for Recorded {
    fn exchange(
        &self,
        argv: &[String],
        _: Option<&str>,
        _: std::time::Duration,
    ) -> Result<spira_store::lc_call::Reply, String> {
        self.asked.lock().unwrap().push(argv[0].clone());
        let (code, out) = match argv[0].as_str() {
            "show-batch" => (0, r#"{"state":"LANDED","version":"4"}"#),
            _ => (2, "batch b-1 is LANDED, not GREEN"),
        };
        Ok(spira_store::lc_call::Reply {
            code,
            out: out.into(),
            ..Default::default()
        })
    }
}

#[test_id(tww3781)]
#[test]
fn a_land_whose_record_already_shows_landed_is_settled_and_asks_the_store_to_land_only_once() {
    let transport = std::sync::Arc::new(Recorded {
        asked: Default::default(),
    });
    let lc = queue::real::RealLc {
        bin: None,
        client: Some(spira_store::lc_call::LcClient::over(
            transport.clone(),
            true,
        )),
    };
    worker_git::queue_step::land_on(&lc, &step(3))
        .expect("a land asked again after its answer was lost is settled");
    let asked = transport.asked.lock().unwrap().clone();
    assert_eq!(
        asked.iter().filter(|a| *a == "land").count(),
        1,
        "{asked:?}"
    );
}

#[test_id(tnw9wog)]
#[test]
fn a_land_the_store_refuses_and_its_record_does_not_show_landed_fails_naming_the_batch() {
    let store = LcStore::serving("queue-step-land-refused");
    green_batch(&store);
    let why = worker_git::queue_step::land_on(&lc(&store), &step(9)).unwrap_err();
    assert!(why.contains("b-1") && why.contains("refused"), "{why}");
    assert!(!store.ok(&["show-batch", "b-1"]).contains("LANDED"));
}

/// A store whose batch is still GREEN, refusing the land, and whose members' histories say `history`.
struct Refusing {
    history: &'static str,
}

impl spira_store::lc_call::Transport for Refusing {
    fn exchange(
        &self,
        argv: &[String],
        _: Option<&str>,
        _: std::time::Duration,
    ) -> Result<spira_store::lc_call::Reply, String> {
        let (code, out) = match argv[0].as_str() {
            "show-batch" => (0, r#"{"state":"GREEN","version":"4"}"#),
            "history" => (0, self.history),
            _ => (3, "refused: Some(StaleVersion { given: 0, current: 1 })"),
        };
        Ok(spira_store::lc_call::Reply {
            code,
            out: out.into(),
            ..Default::default()
        })
    }
}

fn land_beside(history: &'static str) -> Result<String, String> {
    let lc = queue::real::RealLc {
        bin: None,
        client: Some(spira_store::lc_call::LcClient::over(
            std::sync::Arc::new(Refusing { history }),
            true,
        )),
    };
    let s = qs::Step {
        members: vec!["sp-a".into()],
        ..step(3)
    };
    worker_git::queue_step::land_on(&lc, &s)
}

const DELIVERED: &str = r#"[{"applied":true,"event":"Delivered","evidence":{"Delivered":{"merge_sha":"M1","proof":"queue-fast-forward:tip1"}}}]"#;
const DELIVERED_ELSEWHERE: &str = r#"[{"applied":true,"event":"Delivered","evidence":{"Delivered":{"merge_sha":"M2","proof":"queue-fast-forward:tip1"}}}]"#;

#[test_id(tdl4q7m)]
#[test]
fn a_land_the_store_refuses_after_the_reconciler_recorded_the_same_delivery_is_settled() {
    land_beside(DELIVERED).expect("the delivery was already recorded");
}

#[test_id(tdl4q8n)]
#[test]
fn a_land_the_store_refuses_beside_a_different_delivery_or_none_is_still_refused() {
    for history in [DELIVERED_ELSEWHERE, "[]"] {
        let why = land_beside(history).unwrap_err();
        assert!(why.contains("b-1") && why.contains("StaleVersion"), "{why}");
        assert!(why.contains("holds it as GREEN"), "{why}");
    }
}

/// What `publish.retire` answers, as far as this test reads it.
#[derive(serde::Deserialize)]
struct Retired {
    busy: bool,
}

#[test_id(tmnr4rc)]
#[test]
fn a_retire_under_a_held_queue_lock_answers_that_it_was_held_and_leaves_the_record() {
    let root = testkit::TempDir::new("git-publish-retire");
    let (run, queue) = (root.path().join("run"), root.path().join("queue"));
    std::fs::create_dir_all(queue.join("spira")).unwrap();
    std::fs::create_dir_all(&run).unwrap();
    let toml = spira_config::process::fixture_toml(
        root.path(),
        &[
            ("SPIRA_RUN", &run.to_string_lossy()),
            ("SPIRA_QUEUE_DIR", &queue.to_string_lossy()),
            (runtime::units::UNITS_KEY, "scripted"),
            ("SPIRA_METRICS_ENDPOINT", ""),
        ],
    );
    let world = World { root, toml };
    let record = queue.join("spira/publish");
    std::fs::write(&record, "pr=7\n").unwrap();
    let input = r#"{"repo":"spira","pr":7,"key":"spira/7/retire"}"#;
    let held = queue::lock::try_lock_as(&queue, "spira", "test");
    assert!(matches!(held, queue::lock::Acquire::Held(_)));

    let answer = ask_in(&world, true, pb::RETIRE, input).expect("a held lock is not a failure");
    let retired: Retired = serde_json::from_str(&answer).expect("a typed answer");
    assert!(retired.busy, "{answer}");
    assert_eq!(std::fs::read_to_string(&record).unwrap(), "pr=7\n");

    drop(held);
    ask_in(&world, true, pb::RETIRE, input).unwrap();
    assert!(!record.exists());
}

#[test_id(t3qjxsu)]
#[test]
fn a_queue_push_moves_the_remote_land_ref_of_a_repo_whose_name_is_not_its_path() {
    let root = testkit::TempDir::new("git-queue-push");
    let run = root.mkdir("run");
    let remote = root.path().join("remote.git");
    let checkout = root.path().join("checkout");
    testkit::git(
        root.path(),
        &["init", "-q", "--bare", "-b", "main", "remote.git"],
    );
    testkit::git(
        root.path(),
        &["clone", "-q", &remote.to_string_lossy(), "checkout"],
    );
    testkit::git(&checkout, &["commit", "-q", "--allow-empty", "-m", "base"]);
    testkit::git(&checkout, &["push", "-q", "origin", "HEAD:main"]);
    testkit::git(
        &checkout,
        &["commit", "-q", "--allow-empty", "-m", "sealed"],
    );
    let head = testkit::git(&checkout, &["rev-parse", "HEAD"]);
    let map = root.path().join("repos");
    std::fs::write(
        &map,
        format!("planted|{}|queue.forge|origin/main||\n", checkout.display()),
    )
    .unwrap();
    let toml = spira_config::process::fixture_toml(
        root.path(),
        &[
            ("SPIRA_RUN", &run.to_string_lossy()),
            (
                "SPIRA_QUEUE_DIR",
                &root.path().join("queue").to_string_lossy(),
            ),
            (
                "SPIRA_LC_SOCKET",
                &root.path().join("no-store.sock").to_string_lossy(),
            ),
            ("SPIRA_REPO_MAP", &map.to_string_lossy()),
            ("SPIRA_HOME_REPO", "planted"),
            (runtime::units::UNITS_KEY, "scripted"),
            ("SPIRA_METRICS_ENDPOINT", ""),
        ],
    );
    let world = World { root, toml };
    let input = serde_json::to_string(&qs::Step {
        repo: "planted".into(),
        head: head.clone(),
        ..step(3)
    })
    .unwrap();
    let program = hosted(&world, true);
    let asked = |name: &str, input: &str| {
        runtime_host::programs::ask(Some(&program), &EffectSpec::keyed(name, "k", input, 60_000))
            .unwrap_or_else(|why| panic!("{name}: {why}"))
    };
    asked(qs::PUSH, &input);
    assert_eq!(
        testkit::git(&remote, &["rev-parse", "refs/heads/main"]),
        head
    );
    assert_eq!(
        testkit::git(&checkout, &["for-each-ref", "refs/heads/origin/main"]),
        ""
    );

    // With such a branch present, the base observed is still the remote's.
    testkit::git(
        &checkout,
        &["update-ref", "refs/heads/origin/main", "HEAD~1"],
    );
    let seen: qs::Snapshot = serde_json::from_str(&asked(qs::OBSERVE, "{}")).unwrap();
    assert_eq!(seen.repos["planted"].base_sha, head);
}
