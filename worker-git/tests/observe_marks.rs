// `batcher.local`'s observe reads the branch of each member its carry says owes a solo trial.

#[macro_use]
extern crate spira_test_id;

use std::path::Path;
use std::process::Command;

use deciders::batcher_local as bl;
use worker_git::batcher_local as worker;

const REPO: &str = "spira";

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
fn an_observe_answers_the_branch_tip_of_each_owing_member_and_none_for_a_deleted_branch() {
    let metrics = spira_otel::metrics::fixture::Capture::start();
    let tmp = testkit::TempDir::new("observe-marks");
    let home = tmp.path().to_path_buf();
    let repo = home.join(REPO);
    std::fs::create_dir_all(&repo).unwrap();
    let map = home.join("repos");
    let row = format!("{REPO}|{}|queue.local|local/main\n", repo.display());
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
    let carry = bl::Carry {
        repos: [(
            REPO.to_string(),
            bl::RepoCarry {
                owing: owing.to_vec(),
                ..Default::default()
            },
        )]
        .into(),
    };
    let asked = bl::ObserveIn {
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
    let ports = worker::Ports {
        run: &home,
        env: &env,
        repo: &at,
        units: None,
        refs: &refs,
        land: &|_, _, _| Err("no queue here".into()),
        rounds: &|_| Ok(vec![]),
        send_ask: &none,
        raise_alarm: &none,
        clear_alarm: &none,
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
}
