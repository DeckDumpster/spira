//! The queue reaps a landed bead's branch through the `hel` program, which clears its topics.

#[macro_use]
extern crate spira_test_id;

use std::sync::Arc;

use queue::ports::Lib;
use queue::real::{RealLc, RealLib};

const DISPATCHED: &str = "\
    abandon absolve activate-landed backfill-carriers batch check-config claim eject flush forced-suites \
    hand-land help land-local mode-switch open-batch protect publish publish-settle \
    rebase-waiting regate release resubmit revert rework rollback-local round settle-landed \
    stats step submit to-forge to-local verdict";

#[test_id(tbs1b83)]
#[test]
fn verbs_are_stated_with_no_config_or_socket_and_nothing_is_written() {
    let _env = testkit::env_read();
    testkit::assert_states_verbs("queue", DISPATCHED);
}

#[test_id(t86yv7i)]
#[test]
fn a_bead_branch_the_queue_reaps_after_landing_leaves_no_retained_ref() {
    let harness = queue::conf::harness_home().expect("run under `work test`");
    let dir = testkit::TempDir::new("queue-reap-ref");
    let repo = dir.mkdir("repo");
    testkit::git(&repo, &["init", "-q", "-b", "main"]);
    testkit::git(&repo, &["commit", "-q", "--allow-empty", "-m", "base"]);
    let broker = testkit::broker::Broker::up();
    let store = testkit::lc_store::LcStore::serving("queue-reap-ref-lc");
    let map = dir.join("repos.map");
    std::fs::write(&map, format!("planted|{}|push|main||\n", repo.display())).unwrap();
    let run = dir.mkdir("run");
    let toml = testkit::config_fixture::fixture(
        &harness,
        dir.path(),
        &[
            ("SPIRA_RUN", run.to_str().unwrap()),
            ("SPIRA_LC_SOCKET", store.socket().to_str().unwrap()),
            ("SPIRA_BROKER_SOCKET", broker.socket().to_str().unwrap()),
            ("SPIRA_REPO_MAP", map.to_str().unwrap()),
        ],
    );
    let bins = dir.mkdir("release/bin");
    for name in ["hel", "spira-lc"] {
        std::os::unix::fs::symlink(testkit::bin_exe(name), bins.join(name)).unwrap();
    }
    let path = format!("{}:{}", bins.display(), std::env::var("PATH").unwrap());
    let release = dir.join("release");
    let _env = testkit::env(&[
        ("SPIRA_TOML", toml.to_str()),
        ("SPIRA_REPO_MAP", map.to_str()),
        ("SPIRA_HOME", harness.to_str()),
        ("SPIRA_RELEASE", release.to_str()),
        ("SPIRA_LC_BIN", None),
        ("SPIRA_RUN", None),
        ("SPIRA_STATUS_FILE", None),
        ("PATH", Some(&path)),
    ]);

    let mover = spira_pub::refs::RefBus::on_socket(broker.socket(), "queue-refs");
    let refname = "refs/heads/spira/sp-gone";
    mover.around(
        "planted",
        refname,
        || spira_config::git_refs::sha_of(&repo, refname),
        || testkit::git(&repo, &["branch", "spira/sp-gone"]),
    );
    drop(mover);
    let topic = "ref/planted/refs/heads/spira/sp-gone";
    assert_eq!(broker.retained(topic).len(), 1, "positive control");

    let lib = RealLib {
        home: harness.clone(),
        store: RealLc {
            bin: None,
            client: None,
        },
        warn: Arc::new(|m: &str| eprintln!("{m}")),
        retry: Arc::new(spira_store::lifecycle_row::Retry::configured),
    };
    assert_eq!(
        lib.reap_landed_branch("sp-gone", "planted", "spira/sp-gone", "landed"),
        Ok(true)
    );

    assert_eq!(broker.retained(topic), []);
}

#[test_id(tjwqzxl)]
#[test]
fn a_land_mode_transition_records_the_rows_mode_and_base_as_the_operators_write() {
    let _env = testkit::env_read();
    use queue::ports::ConfigStore;
    use spira_config::writers::{writer_of, Writer};
    let dir = testkit::TempDir::new("queue-row-writer");
    let map = dir.join("rows.map").display().to_string();
    let toml = spira_config::process::fixture_toml(dir.path(), &[("SPIRA_REPO_MAP", &map)]);
    spira_config::set_paths_in_file(
        &toml,
        &[(
            "repo.r",
            r#"{"path":"/r","mode":"push","base":"origin/main"}"#,
        )],
        Writer::Program,
    )
    .unwrap();

    queue::real::RealConfig
        .set_repo_row(&toml, "r", "queue.local", "local/main")
        .unwrap();

    for path in ["repo.r.mode", "repo.r.base"] {
        let by = writer_of(std::slice::from_ref(&toml), path).unwrap();
        assert_eq!(by, Some(Writer::Operator), "{path}");
    }
}

#[test_id(t4y0ql8)]
#[test]
fn the_round_executor_context_and_the_end_of_a_pass_follow_the_declared_config() {
    use queue::ports::Scripts;
    let harness = queue::conf::harness_home().expect("run under `work test`");
    let dir = testkit::TempDir::new("queue-executor-context");
    let bins = dir.mkdir("release/bin");
    let asked = dir.join("asked");
    testkit::write_exe(
        bins.join("round-vm"),
        &format!(
            "#!/bin/sh\ncase $1 in driver) echo release=1 ;; *) echo \"$@\" >> {asked:?} ;; esac\n"
        ),
    );
    let adapter = dir.join("adapter");
    testkit::write_exe(&adapter, "#!/bin/sh\n");
    let map = dir.join("repos.map");
    std::fs::write(&map, "r|r|push|main||\n").unwrap();
    let toml = testkit::config_fixture::fixture(
        &harness,
        dir.path(),
        &[
            ("SPIRA_TESTENV_NETWORK", "offline"),
            ("SPIRA_REPO_MAP", map.to_str().unwrap()),
        ],
    );
    spira_config::set_paths_in_file(
        &toml,
        &[(
            "repo.r",
            &format!(r#"{{"path":"r","mode":"push","round_executor":{adapter:?}}}"#),
        )],
        spira_config::writers::Writer::Program,
    )
    .unwrap();
    let release = dir.join("release");
    let _env = testkit::env(&[
        ("SPIRA_TOML", toml.to_str()),
        ("SPIRA_HOME", harness.to_str()),
        ("SPIRA_RELEASE", release.to_str()),
        ("SPIRA_TESTENV_NETWORK", None),
        ("SPIRA_REPO_MAP", map.to_str()),
    ]);
    let scripts = queue::real::RealScripts { home: harness };

    let context = spira_config::process::with_fresh(|| scripts.executor_context("r"))
        .unwrap()
        .unwrap()
        .expect("r names an executor");
    assert_eq!(context.network, "offline");
    assert_eq!(context.executor, adapter.display().to_string());

    scripts
        .end_executor_pass("r", "round-9.p1", Some("exec/one"), false)
        .unwrap();
    scripts
        .end_executor_pass("r", "round-9.p2", None, true)
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(&asked).unwrap(),
        "end-pass --repo r --pass round-9.p1 --executor exec/one\n\
         end-pass --repo r --pass round-9.p2 --ack\n"
    );
}

#[test_id(tjgt9l7)]
#[test]
fn a_verb_of_the_queue_program_pushes_its_take_time_to_the_configured_store_then_0() {
    let _env = testkit::env_read();
    let harness = queue::conf::harness_home().expect("run under `work test`");
    let dir = testkit::TempDir::new("queue-taken-at");
    let repo = dir.mkdir("repo");
    testkit::git(&repo, &["init", "-q", "-b", "main"]);
    testkit::git(&repo, &["commit", "-q", "--allow-empty", "-m", "base"]);
    let store = testkit::lc_store::LcStore::serving("queue-taken-at-lc");
    let map = dir.join("repos.map");
    std::fs::write(&map, format!("planted|{}|push|main||\n", repo.display())).unwrap();
    let cap = spira_otel::metrics::fixture::Capture::start();
    let toml = testkit::config_fixture::fixture(
        &harness,
        dir.path(),
        &[
            ("SPIRA_RUN", dir.mkdir("run").to_str().unwrap()),
            ("SPIRA_QUEUE_DIR", dir.mkdir("queue").to_str().unwrap()),
            ("SPIRA_LC_SOCKET", store.socket().to_str().unwrap()),
            ("SPIRA_REPO_MAP", map.to_str().unwrap()),
            ("SPIRA_METRICS_ENDPOINT", &cap.addr),
        ],
    );
    let bins = dir.mkdir("release/bin");
    std::os::unix::fs::symlink(testkit::bin_exe("spira-lc"), bins.join("spira-lc")).unwrap();
    // Named by the config and never run by this verb.
    testkit::write_exe(bins.join("batcher"), "#!/bin/sh\nexit 0\n");
    let path = format!("{}:{}", bins.display(), std::env::var("PATH").unwrap());
    let out = std::process::Command::new(testkit::bin_exe("queue"))
        .args(["abandon", "planted", "--reason", "drill"])
        .env_clear()
        .env("SPIRA_TOML", &toml)
        .env("SPIRA_REPO_MAP", &map)
        .env("SPIRA_HOME", &harness)
        .env("SPIRA_RELEASE", dir.join("release"))
        .env("PATH", path)
        .env("HOME", dir.path())
        .output()
        .unwrap();
    let taken: Vec<_> = cap
        .samples(0)
        .into_iter()
        .filter(|s| s.name == queue::telemetry::TAKEN_AT)
        .collect();
    let values: Vec<f64> = taken.iter().map(|s| s.value).collect();
    assert!(
        matches!(values[..], [at, 0.0] if at > 0.0),
        "{values:?}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        (taken[0].label("repo"), taken[0].label("verb")),
        (Some("planted"), Some("abandon"))
    );
}
