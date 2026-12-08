//! `tiers::publish` against a throwaway broker.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use cockpit_collect::tiers::publish;
use spira_test_id::test_id;

#[test_id(tt2jos9)]
#[test]
fn each_merged_snapshot_is_retained_on_its_topic_and_no_snapshot_file_is_written() {
    let broker = testkit::broker::Broker::up();
    let run = testkit::TempDir::new("snapshot-topic");
    let publisher = spira_pub::Publisher::with(
        "cockpit-collect",
        spira_pub::Options::new(
            broker.socket(),
            Arc::new(ports::WallClock),
            Box::new(ports::SeededRng::new(1)),
        ),
    )
    .unwrap();
    let send = |topic: &str, payload: &serde_json::Value| {
        publisher
            .publish(spira_pub::Class::State, topic, payload)
            .map_err(|e| e.to_string())
    };
    for (tier, kv) in [
        ("cockpit-tier-60s", "SP_SLOTS_LIVE=2\n"),
        ("cockpit-tier-5s", "SP_AT=100\n"),
    ] {
        publish(run.path(), Path::new(""), tier, kv, &send).unwrap();
    }
    publisher.flush(Duration::from_secs(30)).unwrap();

    let held = broker.retained("cockpit/snapshot");
    assert_eq!(held.len(), 1, "{held:?}");
    let body: String = serde_json::from_str(&held[0].1).unwrap();
    for key in [
        "SP_AT='100'\n",
        "SP_SLOTS_LIVE='2'\n",
        "SP_WRITER=",
        "SP_COLLECTOR_REV=",
    ] {
        assert!(body.contains(key), "{key}: {body}");
    }
    assert!(!run.path().join("cockpit.env").exists());
}

#[test_id(tjtj3cg)]
#[test]
fn the_snapshot_verb_prints_the_retained_body_and_says_why_when_there_is_none() {
    let broker = testkit::broker::Broker::up();
    let dir = testkit::TempDir::new("snapshot-verb");
    let text = |p: &Path| p.display().to_string();
    let toml = spira_config::process::fixture_toml(
        dir.path(),
        &[
            ("SPIRA_RUN", &text(dir.path())),
            ("SPIRA_BROKER_SOCKET", &text(broker.socket())),
        ],
    );
    let verb = || {
        std::process::Command::new(testkit::bin_exe("cockpit-collect"))
            .arg("snapshot")
            .env("SPIRA_TOML", &toml)
            .env("SPIRA_HOME", spira_config::process::fixture_home())
            .output()
            .unwrap()
    };
    let none = verb();
    let why = String::from_utf8_lossy(&none.stderr);
    assert_eq!(none.status.code(), Some(1), "{why}");
    assert!(why.contains("cockpit/snapshot"), "{why}");

    testkit::broker::retain(
        broker.socket(),
        &[(
            "cockpit/snapshot".into(),
            spira_pub::cockpit::payload("SP_AT='1'\n").to_string(),
        )],
    );
    let held = verb();
    assert_eq!(
        (held.status.code(), String::from_utf8_lossy(&held.stdout)),
        (Some(0), "SP_AT='1'\n".into()),
        "{}",
        String::from_utf8_lossy(&held.stderr)
    );
}
