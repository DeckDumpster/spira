//! The `snapshot` verb against a throwaway broker.

use std::path::Path;

use spira_test_id::test_id;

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
