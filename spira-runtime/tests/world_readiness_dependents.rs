//! `World::readiness_dependents` with the control store configured, against a spira-lc double on
//! a socket that speaks `lc_call`'s protocol: the first pass takes the head and judges nothing,
//! a later one reads the changes since the carried revision, and a failed judgement fails the pass.

#[macro_use]
extern crate spira_test_id;
use std::os::unix::net::UnixListener;
use std::sync::{Arc, Mutex};

use runtime::RuntimeError;
use spira_runtime::watchers::readiness_dependents::Pass;
use spira_runtime::world::World;

struct Double {
    _dir: testkit::TempDir,
    _env: testkit::EnvGuard,
    world: World,
    sent: Arc<Mutex<Vec<String>>>,
}

fn double(keys: &'static [&'static str]) -> Double {
    double_at(keys, 90)
}

fn double_at(keys: &'static [&'static str], head: u64) -> Double {
    let dir = testkit::TempDir::new("world-readiness-dependents");
    let toml =
        spira_config::process::fixture_toml(&dir, &[("SPIRA_LC_STORE_PATH", "fixture/control.db")]);
    let env = testkit::env(&[("SPIRA_TOML", toml.to_str())]);
    let path = dir.path().join("lc.sock");
    let listener = UnixListener::bind(&path).unwrap();
    let sent = Arc::new(Mutex::new(Vec::new()));
    let log = sent.clone();
    std::thread::spawn(move || {
        runtime::socket::answer(&listener, &|argv| {
            log.lock().unwrap().push(argv.join(" "));
            match argv[0].as_str() {
                "event-seq" => {
                    let through = argv
                        .iter()
                        .position(|a| a == "--through")
                        .map(|i| argv[i + 1].parse::<u64>().unwrap());
                    let seq = through.map_or(head, |t| t.min(head));
                    Ok(serde_json::json!({ "seq": seq, "keys": keys }).to_string())
                }
                other => Err(RuntimeError::new(format!("the double has no {other}"))),
            }
        })
    });
    Double {
        _dir: dir,
        _env: env,
        world: World {
            lc_socket: path,
            ..World::default()
        },
        sent,
    }
}

fn input(through: Option<u64>) -> String {
    serde_json::to_string(&Pass {
        through,
        changed: 0,
        keys: vec![],
    })
    .unwrap()
}

#[test_id(txm0a0n)]
#[test]
fn the_first_pass_takes_the_head_as_its_baseline_and_judges_nothing() {
    let d = double(&[]);
    let out: Pass = serde_json::from_str(&d.world.readiness_look(&input(None)).unwrap()).unwrap();
    assert_eq!(
        out,
        Pass {
            through: Some(90),
            changed: 0,
            keys: vec![]
        }
    );
    assert_eq!(*d.sent.lock().unwrap(), ["event-seq --head"]);
}

#[test_id(t6ufha8)]
#[test]
fn skuld_drafts_first_pass_takes_the_head_as_its_baseline_and_names_no_request() {
    use spira_runtime::watchers::skuld_drafts::Snapshot;
    let d = double(&["sp-done"]);
    let out: Snapshot =
        serde_json::from_str(&d.world.skuld_drafts_snapshot("{}").unwrap()).unwrap();
    assert_eq!(
        out,
        Snapshot {
            through: Some(90),
            requests: vec![],
            unreadable: vec![]
        }
    );
    assert_eq!(*d.sent.lock().unwrap(), ["event-seq --head"]);
}

#[test_id(t6l0mc3)]
#[test]
fn skuld_drafts_later_pass_counts_a_done_skuld_requests_unfiled_drafts_and_names_what_it_could_not_read(
) {
    use spira_runtime::watchers::skuld_drafts::{Asked, Snapshot};
    let dir = testkit::TempDir::new("skuld-drafts-later");
    let toml = spira_config::process::fixture_toml(
        &dir,
        &[
            ("SPIRA_LC_STORE_PATH", "fixture/control.db"),
            ("SPIRA_SKULD_LABEL", "skuld-lane"),
        ],
    );
    let _env = testkit::env(&[("SPIRA_TOML", toml.to_str())]);
    let label: &'static str = Box::leak(
        spira_config::process::cfg("SPIRA_SKULD_LABEL")
            .unwrap()
            .into_boxed_str(),
    );
    LABEL.set(label).ok();
    let (_serve_dir, path, sent) = serve(|argv| {
        let label = LABEL.get().copied().unwrap();
        let row = |id: &str, state: &str| serde_json::json!({ "bead_id": id, "state": state });
        match argv[0].as_str() {
            "event-seq" => Some(serde_json::json!({ "seq": 12, "keys": ["sp-req", "sp-other", "sp-open", "sp-bad"] }).to_string()),
            "list" => Some(serde_json::json!([row("sp-req", "DONE"), row("sp-other", "DONE"), row("sp-open", "WORKING"), row("sp-bad", "DONE")]).to_string()),
            "content" => match argv[2].as_str() {
                "sp-req" => Some(serde_json::json!([{ "title": "A request", "priority": 1, "labels": [label], "notes": "### Draft: A\n\none\n\n### Draft: B\n\ntwo\n", "metadata": {} }]).to_string()),
                "sp-other" => Some(serde_json::json!([{ "title": "Plain", "priority": 2, "labels": ["other"], "notes": "### Draft: A\n\none\n", "metadata": {} }]).to_string()),
                _ => None,
            },
            _ => None,
        }
    });
    let world = World {
        lc_socket: path,
        ..World::default()
    };
    let asked = serde_json::to_string(&Asked {
        through: Some(5),
        ..Asked::default()
    })
    .unwrap();
    let out: Snapshot =
        serde_json::from_str(&world.skuld_drafts_snapshot(&asked).unwrap()).unwrap();
    let [req] = out.requests.as_slice() else {
        panic!("{out:?}")
    };
    assert_eq!(
        (
            req.id.as_str(),
            req.title.as_str(),
            req.priority,
            req.drafts,
            req.unfiled
        ),
        ("sp-req", "A request", 1, 2, 2)
    );
    assert_eq!(out.unreadable, ["sp-bad"]);
    assert_eq!(out.through, Some(12));
    let sent = sent.lock().unwrap();
    let lists: Vec<&String> = sent.iter().filter(|r| r.starts_with("list")).collect();
    assert!(!lists.is_empty(), "{sent:?}");
    assert!(
        lists
            .iter()
            .all(|r| r.contains("--bare") && r.contains("--ids")),
        "{lists:?}"
    );
}

#[test_id(tkdqubk)]
#[test]
fn skuld_drafts_later_pass_names_every_candidate_unreadable_when_the_lifecycle_list_fails() {
    use spira_runtime::watchers::skuld_drafts::{Asked, Snapshot};
    let dir = testkit::TempDir::new("skuld-drafts-list-fails");
    let toml = spira_config::process::fixture_toml(
        &dir,
        &[
            ("SPIRA_LC_STORE_PATH", "fixture/control.db"),
            ("SPIRA_SKULD_LABEL", "skuld-lane"),
        ],
    );
    let _env = testkit::env(&[("SPIRA_TOML", toml.to_str())]);
    let (_serve_dir, path, _sent) = serve(|argv| match argv[0].as_str() {
        "event-seq" => Some(serde_json::json!({ "seq": 12, "keys": ["sp-b", "sp-a"] }).to_string()),
        _ => None,
    });
    let world = World {
        lc_socket: path,
        ..World::default()
    };
    let asked = serde_json::to_string(&Asked {
        through: Some(5),
        ..Asked::default()
    })
    .unwrap();
    let out: Snapshot =
        serde_json::from_str(&world.skuld_drafts_snapshot(&asked).unwrap()).unwrap();
    assert!(out.requests.is_empty(), "{out:?}");
    assert_eq!(out.unreadable, ["sp-a", "sp-b"]);
}

#[test_id(tjj56xr)]
#[test]
fn a_later_pass_reads_since_the_carried_revision() {
    let d = double(&[]);
    d.world.readiness_look(&input(Some(41))).unwrap();
    assert_eq!(
        *d.sent.lock().unwrap(),
        ["event-seq --since 41 --through 10041"]
    );
}

#[test_id(tszk3o8)]
#[test]
fn a_look_names_the_changed_keys_and_judges_nothing() {
    let d = double(&["sp-a", "sp-b"]);
    let out: Pass =
        serde_json::from_str(&d.world.readiness_look(&input(Some(41))).unwrap()).unwrap();
    assert_eq!(
        out,
        Pass {
            through: Some(90),
            changed: 0,
            keys: vec!["sp-a".into(), "sp-b".into()]
        }
    );
    assert_eq!(
        *d.sent.lock().unwrap(),
        ["event-seq --since 41 --through 10041"]
    );
}

#[test_id(tgfgd8y)]
#[test]
fn a_look_behind_the_head_answers_one_slice_ending_at_the_head() {
    let d = double(&[]);
    let out: Pass =
        serde_json::from_str(&d.world.readiness_look(&input(Some(41))).unwrap()).unwrap();
    assert_eq!(out.through, Some(90));
    assert_eq!(
        *d.sent.lock().unwrap(),
        ["event-seq --since 41 --through 10041"]
    );
}

#[test_id(tzy4q09)]
#[test]
fn a_cursor_far_behind_the_head_catches_up_one_slice_per_pass() {
    let d = double_at(&[], 50_000);
    let first: Pass =
        serde_json::from_str(&d.world.readiness_look(&input(Some(0))).unwrap()).unwrap();
    assert_eq!(first.through, Some(10_000));
    let second: Pass =
        serde_json::from_str(&d.world.readiness_look(&input(first.through)).unwrap()).unwrap();
    assert_eq!(second.through, Some(20_000));
    assert_eq!(
        *d.sent.lock().unwrap(),
        [
            "event-seq --since 0 --through 10000",
            "event-seq --since 10000 --through 20000"
        ]
    );
}

#[test_id(t6mlfzw)]
#[test]
fn a_pass_with_keys_reads_no_event_seq_and_its_failed_judgement_fails_the_pass() {
    let d = double(&[]);
    let keyed = serde_json::to_string(&Pass {
        through: Some(41),
        changed: 0,
        keys: vec!["sp-w".into()],
    })
    .unwrap();
    let err = d.world.readiness_dependents(&keyed).unwrap_err();
    assert!(err.contains("republish-dependents"), "{err}");
    assert!(d.sent.lock().unwrap().is_empty());
}

static LABEL: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();

fn serve(
    replies: fn(&[String]) -> Option<String>,
) -> (
    testkit::TempDir,
    std::path::PathBuf,
    Arc<Mutex<Vec<String>>>,
) {
    let dir = testkit::TempDir::new("event-seq-head");
    let path = dir.path().join("lc.sock");
    let listener = UnixListener::bind(&path).unwrap();
    let sent = Arc::new(Mutex::new(Vec::new()));
    let log = sent.clone();
    std::thread::spawn(move || {
        runtime::socket::answer(&listener, &|argv| {
            log.lock().unwrap().push(argv.join(" "));
            replies(argv).ok_or_else(|| RuntimeError::new("the double has no such verb"))
        })
    });
    (dir, path, sent)
}

#[test_id(t74pv5d)]
#[test]
fn reconcile_content_reads_only_the_head_of_the_event_log() {
    let _env = testkit::env_read();
    let (dir, path, sent) = serve(|argv| match argv[0].as_str() {
        "reconcile-content" => Some(String::new()),
        "event-seq" => Some(serde_json::json!({ "seq": 7, "keys": [] }).to_string()),
        _ => None,
    });
    let lc = spira_store::lc_call::LcClient::socket(path);
    let out = spira_runtime::tasks::b::reconcile_content::observe(&lc, dir.path(), "").unwrap();
    assert!(out.contains("\"through_seq\":7"), "{out}");
    assert_eq!(*sent.lock().unwrap(), ["event-seq --head"]);
}

#[test_id(ttbynm6)]
#[test]
fn reconcile_content_since_asks_the_store_from_the_cursor_and_reads_its_through_seq() {
    let _env = testkit::env_read();
    let (dir, path, sent) = serve(|argv| match argv[0].as_str() {
        "reconcile-content" => Some("would close sp-a (done)\nthrough-seq: 52\n".into()),
        _ => None,
    });
    let lc = spira_store::lc_call::LcClient::socket(path);
    let out =
        spira_runtime::tasks::b::reconcile_content::observe(&lc, dir.path(), "since:40").unwrap();
    assert!(
        out.contains("\"through_seq\":52") && out.contains("\"pass\":\"since\""),
        "{out}"
    );
    assert_eq!(
        *sent.lock().unwrap(),
        ["reconcile-content --dry-run --since-seq 40"]
    );
}

#[test_id(tm5t8t4)]
#[test]
fn reconcile_content_full_reads_the_head_then_the_whole_dry_run() {
    let _env = testkit::env_read();
    let (dir, path, sent) = serve(|argv| match argv[0].as_str() {
        "reconcile-content" => Some(String::new()),
        "event-seq" => Some(serde_json::json!({ "seq": 9, "keys": [] }).to_string()),
        _ => None,
    });
    let lc = spira_store::lc_call::LcClient::socket(path);
    let out = spira_runtime::tasks::b::reconcile_content::observe(&lc, dir.path(), "full").unwrap();
    assert!(out.contains("\"through_seq\":9"), "{out}");
    assert_eq!(
        *sent.lock().unwrap(),
        ["event-seq --head", "reconcile-content --dry-run"]
    );
}

#[test_id(tvlwydr)]
#[test]
fn reconcile_content_observe_names_an_unknown_input() {
    let _env = testkit::env_read();
    let (dir, path, _) = serve(|_| None);
    let lc = spira_store::lc_call::LcClient::socket(path);
    let err =
        spira_runtime::tasks::b::reconcile_content::observe(&lc, dir.path(), "weekly").unwrap_err();
    assert!(err.contains("weekly"), "{err}");
}

#[test_id(t53hij4)]
#[test]
fn reconcile_content_observe_reports_a_halted_world_without_asking_the_store() {
    let _env = testkit::env_read();
    let (dir, path, sent) = serve(|_| None);
    std::fs::write(dir.path().join("world.halted"), "").unwrap();
    let lc = spira_store::lc_call::LcClient::socket(path);
    let out = spira_runtime::tasks::b::reconcile_content::observe(&lc, dir.path(), "").unwrap();
    assert!(out.contains("\"world_halted\":true"), "{out}");
    assert!(sent.lock().unwrap().is_empty());
}
