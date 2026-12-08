//! `work pass-done` as the `work` client sends it, against a throwaway broker.

use std::process::Command;

#[macro_use]
extern crate spira_test_id;

use testkit::broker::Broker;

fn pass_done(broker: &Broker, persona: &str, session: &str) -> (Option<i32>, String) {
    let dir = testkit::TempDir::new("pass-done");
    let socket = broker.socket().display().to_string();
    let toml = spira_config::process::fixture_toml(
        dir.path(),
        &[("SPIRA_BROKER_SOCKET", socket.as_str())],
    );
    let home = spira_config::resolve::locate_home_for_process().expect("the harness tree");
    let out = Command::new(testkit::bin_exe("spira-lc"))
        .env_clear()
        .env("SPIRA_TOML", &toml)
        .env("SPIRA_HOME", &home)
        .env("SPIRA_RELEASE", dir.path().join("release"))
        .env("HOME", dir.path())
        .args(["work", "-", "pass-done", "--session", session])
        .args(["--actor", persona])
        .output()
        .expect("spira-lc runs");
    let said = [out.stdout, out.stderr].concat();
    (
        out.status.code(),
        String::from_utf8_lossy(&said).into_owned(),
    )
}

#[test_id(t0gu0f2)]
#[test]
fn the_closing_verb_leaves_each_personas_finished_pass_retained_on_its_topic() {
    let broker = Broker::up();
    for (persona, rune) in [("groomer", "groom"), ("mimir", "mimir"), ("ops", "ops")] {
        let before = spira_config::vtime::now_epoch();
        let (code, said) = pass_done(&broker, persona, "brokkr");
        assert_eq!(code, Some(0), "{said}");
        let topic = format!("persona/{rune}/pass");
        let [(named, payload)] = &broker.retained(&topic)[..] else {
            panic!("nothing is retained on {topic}")
        };
        let v: serde_json::Value = serde_json::from_str(payload).unwrap();
        assert_eq!(
            (named, v["state"].as_str(), v["session"].as_str()),
            (&topic, Some("finished"), Some("brokkr"))
        );
        assert!(v["at"].as_u64().is_some_and(|at| at >= before), "{v}");
    }
}

#[test_id(te7byu8)]
#[test]
fn a_persona_with_no_pass_says_nothing() {
    let broker = Broker::up();
    let (code, said) = pass_done(&broker, "builder", "brokkr");
    assert_ne!(code, Some(0), "{said}");
    assert_eq!(broker.retained("persona/+/pass"), vec![]);
}
