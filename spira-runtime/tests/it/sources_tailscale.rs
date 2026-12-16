//! The scheduler's sources registered the way the service registers them, over the complete
//! fixture with `spira.tailscale` set either way.

use std::sync::Arc;

use runtime::ports::VirtualClock;
use runtime::systemctl::SystemctlUnits;
use runtime::units::{ScriptedUnits, UnitCompletions, UnitRan, Wake};
use runtime_host::sources::forge_hook::Admit;

fn register(tailscale: &str, socket: &str) -> Result<(), String> {
    registered(tailscale, socket, "").map(|_| ())
}

/// The names of the sources registered, with the submission address set to `submission`
/// (empty leaves the fixture's).
fn registered(tailscale: &str, socket: &str, submission: &str) -> Result<Vec<String>, String> {
    let units = ScriptedUnits::new(Arc::new(VirtualClock::default()));
    registered_over(Arc::new(units), tailscale, socket, submission)
}

fn registered_over(
    completions: Arc<dyn UnitCompletions>,
    tailscale: &str,
    socket: &str,
    submission: &str,
) -> Result<Vec<String>, String> {
    let fixture: toml::Table = spira_config::process::complete_fixture_text()
        .parse()
        .expect("complete.toml parses");
    let cfg = move |k: &str| -> Result<String, String> {
        match k {
            "SPIRA_TAILSCALE" => Ok(tailscale.to_string()),
            "SPIRA_TAILSCALE_SOCKET" => Ok(socket.to_string()),
            "SPIRA_SUBMISSION_ADDR" if !submission.is_empty() => Ok(submission.into()),
            "SPIRA_FORGE_HOOK_PORT" => Ok("8123".into()),
            "SPIRA_FORGE_HOOK_SECRET_FILE" => Ok("hook-secret".into()),
            "SPIRA_RUN" | "SPIRA_MAIL" => Ok("run".into()),
            k => match &fixture["spira"][spira_config::registry::field_of(k)] {
                toml::Value::String(s) => Ok(s.clone()),
                v => Ok(v.to_string()),
            },
        }
    };
    let clock = Arc::new(VirtualClock::default());
    runtime_host::sources::real(
        &cfg,
        completions,
        clock,
        None,
        (vec![], vec![]),
        Admit::default(),
        ("unit.ran", Arc::new(|_| None)),
    )
    .map(|s| s.names())
}

#[test_id(ttttpkn)]
#[test]
fn with_tailscale_off_the_sources_register_with_the_listener_configured_and_no_socket() {
    assert_eq!(register("false", ""), Ok(()));
}

#[test_id(tvkwee9)]
#[test]
fn with_tailscale_on_the_listener_still_needs_the_socket() {
    let e = register("true", "").unwrap_err();
    assert!(e.contains("SPIRA_TAILSCALE_SOCKET"), "{e}");
}

#[test_id(tmosxx8)]
#[test]
fn a_wildcard_submission_address_does_not_stop_the_sources_registering() {
    let names = registered("false", "", "0.0.0.0").expect("the sources register");
    assert!(!names.is_empty());
}

struct Broken;

impl UnitCompletions for Broken {
    fn kind(&self) -> &'static str {
        "process"
    }

    fn wake(&self) -> runtime::Result<Option<Wake>> {
        Err(runtime::RuntimeError::new("no descriptor left"))
    }

    fn ran(&self) -> runtime::Result<Vec<UnitRan>> {
        Ok(Vec::new())
    }
}

#[test_id(tthqagj)]
#[test]
fn a_unit_backend_with_no_wake_stops_the_sources_registering() {
    let cases: [(Arc<dyn UnitCompletions>, &str, &str); 2] = [
        (Arc::new(Broken), "process", "no descriptor left"),
        (
            Arc::new(SystemctlUnits::new("systemctl")),
            "cli",
            "cannot report which runs ended",
        ),
    ];
    for (completions, backend, why) in cases {
        let line = registered_over(completions, "false", "", "").unwrap_err();
        assert!(
            line.contains("source unit.ran")
                && line.contains(&format!("{backend} unit backend"))
                && line.contains(why),
            "{line}"
        );
    }
}
