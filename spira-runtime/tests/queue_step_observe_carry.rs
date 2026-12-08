//! `queue.step.observe` answers a batch from the carry the probe was sent in `spec.input`, and
//! asks the forge only what the carry does not hold. A target of its own: it edits the environment.

#[macro_use]
extern crate spira_test_id;
use spira_runtime::tasks::a::queue_step::{self, Carry, Check, PrState, RepoCarry, Snapshot};

fn sh(dir: &std::path::Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn store_socket(path: &std::path::Path, batch: serde_json::Value) {
    use std::io::{BufRead, Write};
    let listener = std::os::unix::net::UnixListener::bind(path).unwrap();
    std::thread::spawn(move || {
        for conn in listener.incoming().flatten() {
            let mut line = String::new();
            if std::io::BufReader::new(&conn)
                .read_line(&mut line)
                .unwrap_or(0)
                == 0
            {
                continue;
            }
            let out = serde_json::json!({ "ok": { "items": [batch.clone()], "list_rev": 5 } })
                .to_string();
            let _ = (&conn).write_all(
                format!(
                    "{}\n{out}",
                    serde_json::json!({ "exit_code": 0, "len": out.len() })
                )
                .as_bytes(),
            );
        }
    });
}

/// An open forge batch `b1` (version 1, PR 7) owned by `owner`, a forge asked through a `gh` that logs
/// each call and says the PR is open; runs the probe with `input` and returns the snapshot and the calls.
fn observe(owner: &str, input: &str) -> (Snapshot, Vec<String>) {
    let dir = testkit::TempDir::new("queue-step-observe-carry");
    let run = dir.join("run");
    std::fs::create_dir_all(&run).unwrap();
    let text = |p: &std::path::Path| p.display().to_string();
    let repo = dir.join("r");
    std::fs::create_dir(&repo).unwrap();
    sh(&repo, &["init", "-q", "-b", "main"]);
    sh(&repo, &["commit", "-q", "--allow-empty", "-m", "base"]);
    sh(&repo, &["branch", "local/main"]);
    let map_path = dir.join("fixture.repos");
    std::fs::write(
        &map_path,
        format!("r|{}|queue|local/main|||\n", repo.display()),
    )
    .unwrap();

    let calls = dir.join("gh-calls");
    let bin = dir.join("bin");
    std::fs::create_dir(&bin).unwrap();
    testkit::write_exe(
        bin.join("gh"),
        &format!("#!/bin/sh\necho \"$@\" >> {}\necho OPEN\n", calls.display()),
    );
    let gh = text(&bin.join("gh"));

    let batch = serde_json::json!({
        "key": "batches/r/b1",
        "value": { "metadata": {}, "data": {
            "batch_id": "b1", "repo": "r", "state": "Open", "parent": null, "head": "h", "base": "b0", "run": null, "reason": null, "pass": 0, "phase": null, "version": 1,
            "members": [{ "bead_id": "sp-a", "tip": "ta" }], "opened_at": 900,
            "round": { "head": "h", "base": "b0", "members": "sp-a:ta", "opened": "900", "branch": "spira/queue/b1", "owner": owner, "forge.phase": "armed", "pr": "7", "version": "1" },
        } },
        "mod_rev": { "main": 3 }, "create_rev": { "main": 3 }, "lock_expires_at_ms": null,
    });
    let sock = dir.join("lc.sock");
    store_socket(&sock, batch);
    let (run_s, map_s, sock_s) = (text(&run), text(&map_path), text(&sock));
    let toml = spira_config::process::fixture_toml(
        dir.path(),
        &[
            ("SPIRA_RUN", &run_s),
            ("SPIRA_REPO_MAP", &map_s),
            ("SPIRA_HOME_REPO", "r"),
            ("SPIRA_LC_SOCKET", &sock_s),
            ("SPIRA_LC_LIFECYCLE_ON_STORE", "1"),
            ("SPIRA_FORGE", ""),
            ("SPIRA_GH", &gh),
        ],
    );
    let home = spira_config::process::fixture_home();
    let _env = testkit::env(&[
        ("SPIRA_TOML", Some(&text(&toml))),
        ("SPIRA_HOME", Some(&text(&home))),
        ("SPIRA_RUN", Some(&run_s)),
        ("SPIRA_REPO_MAP", None),
        ("SPIRA_HOME_REPO", None),
    ]);

    let e = spira_runtime::Effects {
        world: spira_runtime::world::World {
            run_dir: run.clone(),
            queue_dir: dir.join("queue"),
            repo_map: map_path.clone(),
            home_repo: "r".into(),
            lc_socket: sock.clone(),
            ..Default::default()
        },
        ..Default::default()
    };
    let spec = runtime::EffectSpec::probe(queue_step::OBSERVE, input, 1000);
    let runner = spira_runtime::tasks::all()
        .find(|t| t.name == queue_step::NAME)
        .unwrap()
        .runners
        .iter()
        .find(|r| r.0 == queue_step::OBSERVE)
        .unwrap()
        .1;
    let out = spira_config::process::with_fresh(|| runner(&e, queue_step::OBSERVE, &spec))
        .unwrap()
        .expect("the observe answers");
    let asked = std::fs::read_to_string(&calls)
        .unwrap_or_default()
        .lines()
        .map(String::from)
        .collect();
    (serde_json::from_str(&out).unwrap(), asked)
}

fn carry(rc: RepoCarry) -> String {
    serde_json::to_string(&Carry {
        repos: [("r".to_string(), rc)].into(),
        ..Carry::default()
    })
    .unwrap()
}

fn pr_views(asked: &[String]) -> usize {
    asked.iter().filter(|l| l.starts_with("pr view")).count()
}

#[test_id(tq0c9rz)]
#[test]
fn a_batch_the_carry_records_as_ended_is_answered_with_its_end_state_and_the_forge_is_not_asked() {
    let rc = RepoCarry {
        ended: Some("b1:1".into()),
        ended_state: PrState::Merged,
        ..RepoCarry::default()
    };
    let (snap, asked) = observe("batcher", &carry(rc));
    assert_eq!(snap.repos["r"].pr_state, PrState::Merged);
    assert!(asked.is_empty(), "the forge was asked: {asked:?}");
}

#[test_id(tw5k1nd)]
#[test]
fn a_held_batch_is_answered_with_the_check_the_carry_holds_and_no_check_is_read() {
    let rc = RepoCarry {
        held_check: Some(("b1:1".into(), Check::Red)),
        ..RepoCarry::default()
    };
    let (snap, asked) = observe("ops", &carry(rc));
    assert_eq!(
        (snap.repos["r"].pr_state, snap.repos["r"].check),
        (PrState::Open, Check::Red)
    );
    assert_eq!(pr_views(&asked), 1, "{asked:?}");
    assert_eq!(asked.len(), 1, "a check was read: {asked:?}");
}

#[test_id(t8m2hxe)]
#[test]
fn a_probe_with_no_carry_answers_and_reads_the_forge_for_the_batch() {
    let (snap, asked) = observe("ops", "");
    assert_eq!(snap.repos["r"].pr_state, PrState::Open);
    assert!(pr_views(&asked) >= 1, "{asked:?}");
}
