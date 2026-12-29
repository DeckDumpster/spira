// `batcher.local`'s observe: the branch of each member owing a solo trial, and a reading that
// arrives within its deadline while the container store answers nothing.

#[macro_use]
extern crate spira_test_id;

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use deciders::batcher_local as bl;
use ports::{Clock, VirtualClock};
use worker_git::batcher_local as worker;

const REPO: &str = "spira";
/// A second repository, its image awaited on a round executor.
const OTHER: &str = "other";
const TAG: &str = "0de20220c3a8";
/// How long a store's lock was seen held.
const HANG: Duration = Duration::from_secs(175);

fn want(executor: Option<&str>) -> bl::ImageWant {
    bl::ImageWant {
        tip: "tip".into(),
        members: vec!["waiting".into()],
        unit: executor.is_none().then(|| bl::image_unit_key(REPO, TAG)),
        tips: [("waiting".to_string(), "tip".to_string())].into(),
        executor: executor.map(Into::into),
        ..Default::default()
    }
}

fn undriven_round() -> bl::Round {
    bl::Round {
        id: "B1".into(),
        members: vec!["moved".into()],
        tips: vec!["tip".into()],
        head: "head0".into(),
        base: "base0".into(),
        worktree: "wt0".into(),
        phase: "opened".into(),
        age_secs: 600,
        ..Default::default()
    }
}

fn git(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .output()
        .expect("git runs");
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test_id(tduyolf)]
#[test]
fn an_observe_answers_owing_tips_and_a_silent_container_store_as_unknown_in_time() {
    let metrics = spira_otel::metrics::fixture::Capture::start();
    let tmp = testkit::TempDir::new("observe-marks");
    let home = tmp.path().to_path_buf();
    let repo = home.join(REPO);
    std::fs::create_dir_all(&repo).unwrap();
    let map = home.join("repos");
    let row: String = [REPO, OTHER]
        .map(|name| format!("{name}|{}|queue.local|local/main\n", repo.display()))
        .concat();
    std::fs::write(&map, row).unwrap();
    let toml = spira_config::process::fixture_toml(
        &home,
        &[
            ("SPIRA_RUN", &home.to_string_lossy()),
            ("SPIRA_REPO_MAP", &map.to_string_lossy()),
            ("SPIRA_HOME_REPO", REPO),
            ("SPIRA_METRICS_ENDPOINT", &metrics.addr),
        ],
    );
    let _env = testkit::env(&[
        (
            spira_config::process::TOML_ENV,
            Some(&*toml.to_string_lossy()),
        ),
        ("SPIRA_REPO_MAP", Some(&*map.to_string_lossy())),
        ("SPIRA_HOME_REPO", Some(REPO)),
    ]);
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["commit", "-q", "--allow-empty", "-m", "base"]);
    let base = git(&repo, &["rev-parse", "HEAD"]);
    git(&repo, &["update-ref", "refs/remotes/local/main", &base]);
    git(&repo, &["branch", "spira/moved"]);
    git(&repo, &["commit", "-q", "--allow-empty", "-m", "moved"]);
    let moved = git(&repo, &["rev-parse", "HEAD"]);
    git(&repo, &["branch", "-f", "spira/moved", &moved]);

    let owing = [("moved", 9000), ("deleted", 7000)].map(|(id, since_ms)| bl::Owing {
        since_ms,
        id: id.into(),
        tip: base.clone(),
        round: "B1".into(),
    });
    let waiting = |executor| bl::RepoCarry {
        images: [(TAG.to_string(), want(executor))].into(),
        ..Default::default()
    };
    let carry = bl::Carry {
        repos: [
            (
                REPO.to_string(),
                bl::RepoCarry {
                    owing: owing.to_vec(),
                    ..waiting(None)
                },
            ),
            (OTHER.to_string(), waiting(Some("adapter-x"))),
        ]
        .into(),
    };
    let mut asked = bl::ObserveIn {
        enabled: true,
        now_ms: 1,
        pool: Some("[]".into()),
        batches: Some("[]".into()),
        rows: Some("[]".into()),
        carry,
        ..Default::default()
    };
    let env = || Ok(batcher_cut::io::lifecycle_tests_env(&home));
    let at = |_: &batcher_cut::io::Env, name: &str| {
        Ok(batcher_cut::io::Repo {
            name: name.into(),
            path: repo.clone(),
            base: "local/main".into(),
            forge: home.join("forge"),
            land: batcher_cut::io::Land::Local,
        })
    };
    let refs = spira_pub::refs::RefBus::off();
    let none = |_: &str| Ok(String::new());
    // 2026-12-29 00:02:40 PT, the build just started.
    let clock = VirtualClock::new(0);
    let both_asked = std::sync::Barrier::new(2);
    let hung = |_: &batcher_cut::io::Repo, _: &str, _: &bl::ImageWant, within: Duration| {
        let until = clock.now_ms() + HANG.min(within).as_millis() as u64;
        // Both repositories' checks are out at once, so their waits overlap.
        both_asked.wait();
        clock.advance_to(until);
        Err("container backend podman: the daemon does not answer (no output)".to_string())
    };
    let ports = worker::Ports {
        run: &home,
        env: &env,
        repo: &at,
        units: None,
        refs: &refs,
        land: &|_, _, _| Err("no queue here".into()),
        rounds: &|_| Ok(vec![]),
        send_ask: &none,
        holds_image: &hung,
    };

    let answered = worker::observe(&ports, &serde_json::to_string(&asked).unwrap())
        .expect("the observe answers");
    let snap: bl::Snapshot = serde_json::from_str(&answered).unwrap();
    assert_eq!(
        snap.repos[REPO].marked_tips,
        [
            ("deleted".to_string(), None),
            ("moved".to_string(), Some(moved))
        ]
        .into()
    );
    let pushed = metrics.samples(1);
    assert_eq!(pushed[0].name, "spira_batcher_solo_owed_oldest_at");
    assert_eq!(pushed[0].value, 7.0);
    assert_eq!(pushed[0].labels["repo"], REPO);

    // The round's start refused at 00:05:18 and 00:06:19, its re-drive 600 s on, then the
    // readings of 00:16:40 and 00:17:40.
    for at_s in [0, 158, 219, 819, 840, 900] {
        clock.advance_to(at_s * 1000);
        asked.now_ms = clock.now_ms();
        let began = clock.now_ms();
        let answered = worker::observe(&ports, &serde_json::to_string(&asked).unwrap())
            .expect("the observe answers");
        let took = clock.now_ms() - began;
        assert!(took < bl::OBSERVE_DEADLINE_MS, "at {at_s} s: {took} ms");
        let mut snap: bl::Snapshot = serde_json::from_str(&answered).unwrap();
        // The executor's check hangs beside the host's: both are asked and neither is held.
        for name in [REPO, OTHER] {
            assert_eq!(snap.repos[name].images_unknown, [TAG], "{name} at {at_s} s");
            assert!(snap.repos[name].images_present.is_empty());
        }
        snap.repos.get_mut(REPO).unwrap().open_round = Some(undriven_round());
        let (next, acts) = bl::decide(&asked.carry, &snap);
        let names: Vec<&str> = acts.iter().map(|a| a.effect.as_str()).collect();
        assert!(names.contains(&bl::CERTIFY), "at {at_s} s: {names:?}");
        assert!(
            !names.contains(&bl::IMAGE_BUILD) && !names.contains(&bl::IMAGE_REWORK),
            "at {at_s} s: {names:?}"
        );
        assert!(!next.repos[REPO].images[TAG].failed);
    }
}
