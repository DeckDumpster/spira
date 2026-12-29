//! `world` and `dwarves` publishing what stops work, through the binaries, against a broker of
//! their own: `world/state` and `stop/<scope>`, retained, and cleared on a lift.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Command;

use spira_config::holds::{self, Hold};
use testkit::broker::Broker;
use testkit::TempDir;

struct Rig {
    d: TempDir,
    broker: Broker,
}

impl Rig {
    fn new(name: &str) -> Rig {
        let d = TempDir::new(name);
        std::fs::create_dir_all(d.path().join("run")).unwrap();
        testkit::write_exe(d.path().join("systemctl"), "#!/bin/sh\nexit 0\n");
        std::fs::create_dir_all(d.path().join("release/bin")).unwrap();
        testkit::write_exe(d.path().join("release/bin/doctor"), "#!/bin/sh\nexit 0\n");
        Rig {
            d,
            broker: Broker::up(),
        }
    }

    fn run(&self) -> PathBuf {
        self.d.path().join("run")
    }

    fn call(&self, bin: &str, args: &[&str]) -> String {
        let d = self.d.path();
        let map = spira_config::process::fixture_repo_map(d, &["fixrepo"]);
        let toml = spira_config::process::fixture_toml(
            d,
            &[
                ("SPIRA_RUN", self.run().to_str().unwrap()),
                (
                    "SPIRA_BROKER_SOCKET",
                    self.broker.socket().to_str().unwrap(),
                ),
                (
                    "SPIRA_RUNTIME_SOCKET",
                    d.join("no-scheduler").to_str().unwrap(),
                ),
                ("SPIRA_MAIL", d.join("mail").to_str().unwrap()),
                ("SPIRA_REPO_MAP", map.to_str().unwrap()),
                ("SPIRA_HOME_REPO", "fixrepo"),
                ("SPIRA_AGENT", "tester"),
            ],
        );
        let target = d.join("target.toml");
        std::fs::write(&target, "[spira]\nid_prefix = \"sp\"\n").unwrap();
        let out = Command::new(testkit::bin_exe(bin))
            .env_clear()
            .env("SPIRA_TOML", toml)
            .env("SPIRA_TOML_FILE", target)
            .env("SPIRA_REPO_MAP", map)
            .env("SPIRA_HOME_REPO", "fixrepo")
            .env(
                "SPIRA_HOME",
                spira_config::resolve::locate_home_for_process().unwrap(),
            )
            .env("SPIRA_SYSTEMCTL", d.join("systemctl"))
            .env("PATH", format!("{}:/usr/bin:/bin", d.display()))
            .env("SPIRA_RELEASE", d.join("release"))
            .args(args)
            .output()
            .unwrap();
        format!(
            "{} {}{}",
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    }

    fn held(&self, filter: &str) -> BTreeMap<String, serde_json::Value> {
        self.broker
            .retained(filter)
            .into_iter()
            .map(|(t, v)| (t, serde_json::from_str(&v).unwrap()))
            .collect()
    }

    fn world(&self, args: &[&str]) -> (serde_json::Value, String) {
        let said = self.call("world", args);
        let v = self.held("world/state").remove("world/state");
        (
            v.unwrap_or_else(|| panic!("{args:?} published no world/state: {said}")),
            said,
        )
    }

    fn stops(&self) -> Vec<String> {
        self.held("stop/#").into_keys().collect()
    }
}

#[test_id(t3hd7qw)]
#[test]
fn world_start_looks_up_restored_items_before_it_resumes_the_scheduler() {
    let r = Rig::new("standing-restore");
    testkit::write_exe(
        r.d.path().join("spira-lc"),
        "#!/bin/sh\necho \"looked up: $*\" >&2\nexit 3\n",
    );
    let said = r.call("world", &["start"]);
    let at = |needle: &str| {
        said.find(needle)
            .unwrap_or_else(|| panic!("no {needle:?}: {said}"))
    };
    assert!(at("looked up: admin-restore check --apply") < at("scheduler resume not journaled"));
    assert!(said.contains("were not all looked up"), "{said}");
    // A move to another machine never replaces the stores of an installation that has this.
    assert!(r.run().join("world.started").is_file(), "{said}");
}

#[test_id(t98aonc)]
#[test]
fn start_is_refused_and_the_world_stays_halted_while_the_machine_lacks_something() {
    let r = Rig::new("start-lacking");
    r.world(&["stop", "--why", "moved"]);
    testkit::write_exe(
        r.d.path().join("release/bin/doctor"),
        "#!/bin/sh\necho \"  FAIL  lacking $1\"\nexit 1\n",
    );
    let (v, said) = r.world(&["start"]);
    assert_eq!(v["state"].as_str(), Some("halted"), "{said}");
    assert!(
        said.contains("lacking --needs") && said.contains("REFUSING to start"),
        "{said}"
    );
}

#[test_id(tevfda1)]
#[test]
fn each_world_verb_publishes_the_state_it_leaves_with_who_and_why() {
    let r = Rig::new("standing-world");
    let check = |args: &[&str], state: &str, by: &str, why: &str| {
        let (v, said) = r.world(args);
        assert_eq!(
            (v["state"].as_str(), v["by"].as_str()),
            (Some(state), Some(by)),
            "{args:?}: {v} {said}"
        );
        assert!(v["why"].as_str().unwrap().contains(why), "{args:?}: {v}");
        v
    };
    let v = check(
        &["stop", "--why", "disk full"],
        "halted",
        "world",
        "disk full",
    );
    assert_eq!(v["halted_planes"], serde_json::json!(["work"]));
    check(&["start"], "running", "world", "world start");
    check(
        &["drain", "--owner", "ci", "--until", "the image builds"],
        "draining",
        "ci",
        "the image builds",
    );
    check(&["resume"], "running", "world", "world resume");
    let v = check(
        &["stop", "--observability", "--why", "noisy"],
        "running",
        "world",
        "noisy",
    );
    assert_eq!(v["halted_planes"], serde_json::json!(["observability"]));
    check(&["start"], "running", "world", "world start");
    check(&["stop", "--why", "cutover"], "halted", "world", "cutover");
    check(
        &[
            "cutover-mode",
            "--rev",
            "7",
            "--reason",
            "new store",
            "--owner",
            "op",
        ],
        "running",
        "op",
        "new store",
    );
    assert_eq!(r.stops(), ["stop/fixrepo"], "cutover mode's stops stand");
    check(&["stop", "--why", "back"], "halted", "world", "back");
    assert!(r.stops().is_empty(), "leaving cutover mode lifts them");
}

#[test_id(t2snks6)]
#[test]
fn a_pause_and_a_reservation_are_published_and_each_lift_publishes_empty() {
    let r = Rig::new("standing-pause");
    let said = r.call(
        "world",
        &[
            "pause", "--repo", "fixrepo", "--reason", "red", "--until", "fixed",
        ],
    );
    let held = r.held("stop/#");
    assert_eq!(held["stop/fixrepo"]["reason"], "red", "{said}");
    r.call("world", &["pause", "--reserve", "sp-a", "--reason", "hand"]);
    assert_eq!(r.stops(), ["stop/fixrepo", "stop/reserve-sp-a"]);

    r.call(
        "world",
        &["unpause", "--repo", "fixrepo", "--lanes", "claims"],
    );
    let held = r.held("stop/#");
    assert!(
        !held["stop/fixrepo"]["lanes"].to_string().contains("claims"),
        "{held:?}"
    );
    r.call("world", &["unpause", "--repo", "fixrepo"]);
    r.call("world", &["unpause", "--reserve", "sp-a"]);
    assert!(r.stops().is_empty());
}

#[test_id(tz9e8mf)]
#[test]
fn lifting_a_hold_publishes_empty_on_its_topic() {
    let r = Rig::new("standing-lift");
    let hold = Hold::overload("tester", "sp-a", 5);
    holds::place(&r.run(), &hold).unwrap();
    let topic = format!("stop/{}", hold.id);
    testkit::broker::retain(r.broker.socket(), &[(topic.clone(), "{}".into())]);
    assert_eq!(
        r.stops(),
        [topic],
        "positive control: the hold is on the bus"
    );
    let said = r.call("dwarves", &["lift", &hold.id]);
    assert!(r.stops().is_empty(), "{said}");
}

#[test_id(tqe4t1s)]
#[test]
fn world_start_enables_and_starts_every_timer_the_installer_enables() {
    let rig = Rig::new("start-timers");
    let asked = rig.d.path().join("asked");
    testkit::write_exe(
        rig.d.path().join("systemctl"),
        &format!(
            "#!/bin/sh\necho \"$*\" >> {}\ncase \"$*\" in\n\
             *' show '*metrics-vm*) echo ActiveState=failed; echo Result=exit-code ;;\n\
             *' show '*) echo ActiveState=active ;;\nesac\n",
            asked.display()
        ),
    );
    let service = |asked: &str, part: &str| {
        asked
            .lines()
            .any(|l| l.starts_with("--user enable --now --no-block ") && l.contains(part))
    };

    rig.call("world", &["start", "--work"]);
    let work_only = std::fs::read_to_string(&asked).unwrap_or_default();
    assert!(!service(&work_only, "spira-metrics-"), "{work_only}");
    std::fs::remove_file(&asked).unwrap();

    let out = rig.call("world", &["start"]);
    let asked = std::fs::read_to_string(asked).unwrap_or_default();
    for timer in ["lc-backup.timer", "lc-backup-drill.timer"] {
        assert!(
            asked
                .lines()
                .any(|l| l == format!("--user enable --now {timer}")),
            "{timer}: {asked}\n{out}"
        );
    }
    for part in ["vm", "logs", "collector", "grafana", "alarms"] {
        assert!(
            service(&asked, &format!("spira-metrics-{part}-")),
            "{part}: {asked}\n{out}"
        );
    }
    assert!(!service(&asked, "spira-runtime"), "kept: {asked}");
    assert!(out.contains("DEGRADED"), "{out}");
    assert!(
        out.lines()
            .any(|l| l.contains("spira-metrics-vm-") && l.contains("is not active (failed/")),
        "{out}"
    );
    assert!(!out.contains("spira-metrics-logs-prod.service is"), "{out}");
}

#[test_id(t8pu579)]
#[test]
fn a_restore_that_could_not_read_the_stops_holds_start_until_a_person_says_why() {
    let r = Rig::new("world-restore-refused");
    r.call(
        "world",
        &["pause", "--reserve", "sp-held", "--reason", "mine"],
    );
    spira_config::carried_stops::refuse(&r.run(), "restore: no record", "t").unwrap();
    let held = spira_config::carried_stops::refusal_path(&r.run());

    let said = r.call("world", &["start"]);
    assert!(said.contains("REFUSING to start"), "{said}");
    assert!(
        held.is_file() && r.run().join("world.halted").is_file(),
        "{said}"
    );
    let said = r.call(
        "world",
        &["cutover-mode", "--rev", "1", "--reason", "cutover"],
    );
    assert!(said.contains("cutover-mode refused: restore"), "{said}");

    let said = r.call(
        "world",
        &["start", "--without-restored-stops", "set them by hand"],
    );
    assert!(!said.contains("REFUSING"), "{said}");
    assert!(
        !held.exists() && !r.run().join("world.halted").exists(),
        "{said}"
    );
    let log = std::fs::read_to_string(r.run().join("landing.log")).unwrap();
    assert!(log.contains("set them by hand"), "{log}");
    assert!(spira_config::scoped_stop::reserved_ids(&r.run()).contains("sp-held"));
}
