//! `dwarf capacity` publishing the pause it sets and the lift, through the binary, against a
//! broker of its own.

#[macro_use]
extern crate spira_test_id;
use std::process::Command;

use testkit::broker::Broker;
use testkit::TempDir;

struct Rig {
    _d: TempDir,
    broker: Broker,
    run: std::path::PathBuf,
    toml: std::path::PathBuf,
    target: std::path::PathBuf,
}

impl Rig {
    fn new() -> Rig {
        let d = TempDir::new("dwarf-capacity-topic");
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
        Rig {
            _d: d,
            broker,
            run,
            toml,
            target,
        }
    }

    fn capacity(&self, args: &[&str]) -> std::process::Output {
        Command::new(testkit::bin_exe("dwarf"))
            .env_clear()
            .env("SPIRA_TOML", &self.toml)
            .env("SPIRA_TOML_FILE", &self.target)
            .env(
                "SPIRA_HOME",
                spira_config::resolve::locate_home_for_process().unwrap(),
            )
            .arg("capacity")
            .args(args)
            .output()
            .unwrap()
    }
}

#[test_id(t0jdobf)]
#[test]
fn a_capacity_pause_is_published_on_its_file_name_and_its_lift_publishes_empty() {
    let rig = Rig::new();
    let broker = &rig.broker;
    let capacity = |args: &[&str]| {
        let out = rig.capacity(args);
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };

    capacity(&["pause-set", "4102444800", "the window is spent"]);
    let held = broker.retained("stop/#");
    assert_eq!(held.len(), 1, "{held:?}");
    assert_eq!(held[0].0, "stop/capacity-pause");
    assert!(held[0].1.contains("the window is spent"), "{held:?}");

    capacity(&["pause-clear"]);
    assert_eq!(broker.retained("stop/#"), []);

    capacity(&["pause-set", "4102444800", "spent again"]);
    capacity(&["pause-clear", "--all"]);
    assert_eq!(broker.retained("stop/#"), []);
}

#[test_id(t3e0xkz)]
#[test]
fn a_pause_the_paused_check_lifts_or_finds_stale_publishes_empty() {
    let rig = Rig::new();
    let own = rig.run.join("capacity-pause.d");
    std::fs::create_dir_all(&own).unwrap();
    std::fs::write(rig.run.join("capacity-pause"), "1\nnone\nspent\n").unwrap();
    std::fs::write(own.join("builder@gone"), "4102444800\nnone\nspent\n").unwrap();
    testkit::broker::retain(
        rig.broker.socket(),
        &[
            ("stop/capacity-pause".into(), "{}".into()),
            ("stop/builder@gone".into(), "{}".into()),
        ],
    );
    assert_eq!(rig.broker.retained("stop/#").len(), 2, "positive control");

    let out = rig.capacity(&["paused", "--rune", "builder"]);

    assert!(
        !rig.run.join("capacity-pause").exists() && !own.join("builder@gone").exists(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(rig.broker.retained("stop/#"), []);
}
