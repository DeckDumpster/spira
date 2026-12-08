//! `spira-claim lapse-record`, the writer a dwarf's teardown runs, against a broker of its own.

#[macro_use]
extern crate spira_test_id;
use std::process::Command;

use testkit::broker::Broker;
use testkit::TempDir;

#[test_id(t5fmjho)]
#[test]
fn a_lapse_record_is_published_retained_on_its_beads_topic() {
    let d = TempDir::new("claim-lapse-topic");
    let broker = Broker::up();
    let run = d.path().join("run");
    let toml = spira_config::process::fixture_toml(
        d.path(),
        &[
            ("SPIRA_RUN", run.to_str().unwrap()),
            ("SPIRA_BROKER_SOCKET", broker.socket().to_str().unwrap()),
        ],
    );
    let target = d.path().join("target.toml");
    std::fs::write(&target, "[spira]\nid_prefix = \"sp\"\n").unwrap();
    let out = Command::new(testkit::bin_exe("spira-claim"))
        .env_clear()
        .env("SPIRA_TOML", &toml)
        .env("SPIRA_TOML_FILE", &target)
        .env(
            "SPIRA_HOME",
            spira_config::resolve::locate_home_for_process().unwrap(),
        )
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .args(["lapse-record", "sp-a", "900", "Bash: sleep", "abc123"])
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(out.status.success(), "{said}");
    assert_eq!(
        std::fs::read_dir(run.join("lapsed")).unwrap().count(),
        1,
        "positive control: the record was written: {said}"
    );

    let held = broker.retained("claim/+/lapsed");
    assert_eq!(held.len(), 1, "{held:?} {said}");
    assert_eq!(held[0].0, "claim/sp-a/lapsed");
    let value: serde_json::Value = serde_json::from_str(&held[0].1).unwrap();
    assert_eq!(
        (&value["quiet"], &value["last"], &value["tip"]),
        (
            &serde_json::json!("900"),
            &serde_json::json!("Bash: sleep"),
            &serde_json::json!("abc123")
        ),
        "{value}"
    );
}
