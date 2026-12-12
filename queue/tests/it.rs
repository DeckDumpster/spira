//! The queue reaps a landed bead's branch through the `hel` program, which clears its topics.

#[macro_use]
extern crate spira_test_id;

use std::path::PathBuf;
use std::sync::Arc;

use queue::ports::Lib;
use queue::real::{RealLc, RealLib};

fn home() -> PathBuf {
    let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty());
    match (var("SPIRA_HOME"), var("SPIRA_RELEASE")) {
        (Some(h), _) => PathBuf::from(h),
        (None, Some(r)) => PathBuf::from(r).join("spira"),
        _ => panic!("neither SPIRA_HOME nor SPIRA_RELEASE is set: run under `work test`"),
    }
}

#[test_id(t86yv7i)]
#[test]
fn a_bead_branch_the_queue_reaps_after_landing_leaves_no_retained_ref() {
    let harness = home();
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

    let socket = broker.socket().to_path_buf();
    let mover = spira_pub::refs::RefBus::with(move || {
        let mut options = spira_pub::Options::new(
            &socket,
            Arc::new(ports::VirtualClock::new(0)),
            Box::new(ports::SeededRng::new(1)),
        );
        options.connect_deadline = std::time::Duration::from_secs(3600); // clock-safe: caps the wait for the broker's connack
        spira_pub::Publisher::with("queue-refs", options)
    });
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
