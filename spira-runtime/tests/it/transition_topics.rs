//! The transition-topics row as the service builds it: among the duty rows, reading the retained
//! bead states of the broker its configuration names.

use spira_runtime::duty_rows;
use spira_runtime::settings::fixture;
use testkit::broker::{retain, Broker};

#[test_id(tuqao4n)]
#[test]
fn the_service_builds_the_transition_topics_row() {
    // The rows resolve their programs under SPIRA_RELEASE, which only a child can be given.
    const CHILD: &str = "TRANSITION_TOPICS_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let release = testkit::TempDir::new("transition-topics-release");
        std::fs::create_dir(release.path().join("bin")).unwrap();
        for tool in [
            "forge",
            "units-install",
            "spira-config",
            "spira-claim",
            "strand",
            "queue-helpers",
            "queue",
            "spira-lc",
            "bead",
            "target-reap",
            "rebuild",
            "layout",
            "spira-lint",
            "lifecycle-guard",
            "test-registry",
            "release",
        ] {
            testkit::write_exe(release.path().join("bin").join(tool), "#!/bin/sh\nexit 1\n");
        }
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "the_service_builds_the_transition_topics_row::",
                "--nocapture",
            ])
            .env("SPIRA_RELEASE", release.path())
            .env(CHILD, "1")
            .output()
            .unwrap();
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.status.success() && said.contains("1 passed"), "{said}");
        return;
    }
    let rows = duty_rows::source(&fixture()).unwrap().rows();
    assert!(rows
        .iter()
        .any(|r| r.name() == reconciler::rows::transitions::NAME));
}

#[test_id(ttevcfm)]
#[test]
fn the_first_read_of_the_bead_states_answers_what_the_configured_broker_retains() {
    let broker = Broker::up();
    retain(
        broker.socket(),
        &[
            ("bead/sp-a/state".into(), "said".into()),
            ("bead/sp-a/sessions".into(), "other".into()),
        ],
    );
    let socket = broker.socket().to_string_lossy().into_owned();
    let states = duty_rows::bead_states(move |k| {
        Ok(match k {
            spira_config::broker::SOCKET_KEY => socket.clone(),
            "SPIRA_RUN" => "r".into(),
            "SPIRA_SEED" => "7".into(),
            other => return Err(format!("unexpected key {other}")),
        })
    });
    assert_eq!(
        states().unwrap().into_iter().collect::<Vec<_>>(),
        [("bead/sp-a/state".to_string(), b"said".to_vec())]
    );
}
