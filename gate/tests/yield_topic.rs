//! The gate's own call of the yield recorder, against a broker of its own. Its own target: it
//! edits the process environment.

#[macro_use]
extern crate spira_test_id;
use testkit::TempDir;

#[test_id(ti0o8d1)]
#[test]
fn the_gates_yield_call_publishes_each_change_to_its_record_retained() {
    let root = TempDir::new("yield-topic");
    let broker = testkit::broker::Broker::up();
    // yield.sh beside a `lib.sh` that only names the run directory: configuration resolution
    // is not what this test is about.
    let script = root.path().join("yield.sh");
    let spira = testkit::manifest_dir().join("../spira");
    std::fs::copy(spira.join("yield.sh"), &script).unwrap();
    std::fs::write(
        root.path().join("lib.sh"),
        "SPIRA_RUN=${SPIRA_RUN:-/nonexistent}\n",
    )
    .unwrap();
    let run = root.path().join("run");
    let toml = spira_config::process::fixture_toml(
        root.path(),
        &[
            ("SPIRA_RUN", run.to_str().unwrap()),
            ("SPIRA_BROKER_SOCKET", broker.socket().to_str().unwrap()),
        ],
    );
    let bins = testkit::bin_exe("spira-pub");
    let path = format!(
        "{}:{}:{}",
        bins.parent().unwrap().display(),
        system_paths::USR_BIN,
        system_paths::BIN
    );
    let target = root.path().join("target.toml");
    std::fs::write(&target, "[spira]\nid_prefix = \"sp\"\n").unwrap();
    let home = spira_config::resolve::locate_home_for_process().unwrap();
    let _env = testkit::env(&[
        ("PATH", Some(path.as_str())),
        ("SPIRA_TOML", toml.to_str()),
        ("SPIRA_TOML_FILE", target.to_str()),
        ("SPIRA_HOME", home.to_str()),
        ("SPIRA_GATE_BEAD", None),
        ("SPIRA_YIELD", None),
    ]);
    let gate = |args: &[&str]| {
        gate::ports::World::yield_sh(
            &gate::real::Real::new(root.path().into()),
            &script,
            run.to_str().unwrap(),
            args,
        )
    };
    let held = || -> Vec<(String, serde_json::Value)> {
        broker
            .retained("gate/+/yield/record")
            .into_iter()
            .map(|(t, v)| (t, serde_json::from_str(&v).unwrap()))
            .collect()
    };

    assert_eq!(
        gate(&["record", "repo", "spira/sp-a", "1", "branch-red", "tree1"]),
        ""
    );
    let said = held();
    assert_eq!(said.len(), 1, "{said:?}");
    assert_eq!(said[0].0, "gate/repo/yield/record");
    let v = &said[0].1;
    assert_eq!(
        (
            v["branch"].as_str(),
            v["bead"].as_str(),
            v["verdict"].as_str()
        ),
        (Some("spira/sp-a"), Some("sp-a"), Some("UNKNOWN")),
        "{v}"
    );

    gate(&["pass", "repo", "spira/sp-a", "tree2"]);
    assert_eq!(held()[0].1["verdict"].as_str(), Some("DEFECT"));

    gate(&["classify", "spira/sp-a", "GATE_FAULT", "a \"quoted\" why"]);
    assert_eq!(held()[0].1["verdict"].as_str(), Some("GATE_FAULT"));

    drop(broker);
    let complaint = gate(&["record", "repo", "spira/sp-b", "1", "branch-red", "tree3"]);
    assert!(
        complaint.contains("gate/repo/yield/record not published"),
        "a publish the broker did not take is said: {complaint:?}"
    );
}
