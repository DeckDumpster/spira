//! The wiring crate: it composes the deciders, binds what each needs of its host to the
//! host's machinery (`runtime_host`), and holds the service's `main`. No task logic lives here.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

pub mod compose;
pub mod effects;
mod engine_checks;
#[cfg(test)]
mod fixture;
#[cfg(test)]
mod fixture_deciders;
mod funnel;
mod resident_publishers;
pub mod settings;
pub mod ship_credentials;
pub mod status_verbs;
pub mod tasks;
pub mod waits;

pub use effects::{Effects, Runner};
pub use settings::Settings;

use tasks::COMPOSITION;

/// Every task, in boot order, in its effective mode.
pub fn registrations(s: &Settings) -> Vec<runtime::Registration> {
    COMPOSITION.registrations(s)
}

/// What a start gives an engine under its sweep, for a driver with no sources to give it.
pub fn start_causes(engine: &mut runtime::Engine, s: &Settings, rev: u64) {
    COMPOSITION.start_causes(engine, s, rev)
}

/// The `unit.ran` source over the simulator's units, routed to the streams of the composed tasks.
pub fn scripted_unit_ran(
    units: std::sync::Arc<runtime::units::ScriptedUnits>,
    clock: std::sync::Arc<dyn runtime::ports::Clock>,
) -> runtime::sources::UnitRanSource {
    runtime_host::sources::units::scripted(
        COMPOSITION.unit_ran,
        units,
        clock,
        std::sync::Arc::new(|task| COMPOSITION.stream_of(task)),
    )
}

/// What `check-config` prints on success: one `name=mode` line for each task, by name, then
/// `ok <hash>`.
pub fn check_report(s: &Settings) -> String {
    let mut out = mode_lines(s);
    out.push_str(&format!("ok {}\n", runtime_host::Pinned::hash(s)));
    out
}

fn mode_lines(s: &Settings) -> String {
    let mut out = String::new();
    for (name, mode) in &s.host.effective_modes {
        out.push_str(&format!("{name}={}\n", mode.as_str()));
    }
    out
}

/// What `check-config` prints, and whether it refuses. Missing signing credentials leave the
/// task list printed but the `ok` line withheld and the exit refused.
pub fn check_outcome(
    s: &Settings,
    credentials: Result<(), String>,
) -> (String, Result<(), String>) {
    match credentials {
        Ok(()) => (check_report(s), Ok(())),
        Err(why) => (mode_lines(s), Err(why)),
    }
}

#[cfg(test)]
mod tests {
    use crate::fixture::lookup;
    use crate::Settings;

    fn with_overrides(value: &'static str) -> Result<Settings, String> {
        let base = lookup();
        Settings::from_lookup(&|k| {
            if k == runtime_host::modes::KEY {
                Ok(value.to_string())
            } else {
                base(k)
            }
        })
    }

    fn modes(s: &Settings) -> std::collections::BTreeMap<String, runtime::Mode> {
        crate::registrations(s)
            .into_iter()
            .filter(|r| !r.check)
            .map(|r| (r.name.clone(), r.mode))
            .collect()
    }

    #[test_id(trw6rro)]
    #[test]
    fn with_no_overrides_every_declared_task_runs_in_its_declared_mode() {
        let settings = with_overrides("").expect("an empty override list starts");
        let got = modes(&settings);
        let declared: std::collections::BTreeMap<String, runtime::Mode> = crate::tasks::DECLARED
            .iter()
            .map(|d| (d.name.to_string(), d.mode))
            .collect();
        assert!(!declared.is_empty());
        assert_eq!(got, declared);
    }

    #[test_id(t1pdnui)]
    #[test]
    fn an_override_puts_the_task_it_names_in_observe_and_leaves_every_other_task_as_declared() {
        let settings = with_overrides("hel.sweep=observe").expect("a declared task is named");
        let got = modes(&settings);
        assert_eq!(got["hel.sweep"], runtime::Mode::Observe);
        for (name, mode) in got.iter().filter(|(n, _)| *n != "hel.sweep") {
            let declared = crate::tasks::DECLARED
                .iter()
                .find(|d| d.name == name)
                .expect("declared")
                .mode;
            assert_eq!(*mode, declared, "{name}");
        }
    }

    #[test_id(t46e0zx)]
    #[test]
    fn an_override_naming_no_declared_task_refuses_start_up_naming_it() {
        let err = with_overrides("hel.sweeep=observe").expect_err("a misspelt task is refused");
        assert!(err.contains("hel.sweeep"), "{err}");
    }

    #[test_id(tcr3d1k)]
    #[test]
    fn a_caller_without_signing_credentials_still_gets_every_task_line_and_the_refusal() {
        let settings = with_overrides("").expect("settings");
        let refusal = crate::ship_credentials::check(runtime::Mode::Act, "s3://b/p", |_| None);
        let (out, verdict) = crate::check_outcome(&settings, refusal);
        assert_eq!(out.lines().count(), crate::tasks::DECLARED.len(), "{out}");
        assert!(!out.contains("ok "), "{out}");
        assert_eq!(
            verdict.unwrap_err(),
            "lc.ship: AWS_ACCESS_KEY_ID / AWS_SECRET_ACCESS_KEY are not in the environment"
        );
    }

    #[test_id(tp140fz)]
    #[test]
    fn check_config_prints_one_line_per_task_with_its_mode_then_the_ok_line() {
        let settings = with_overrides("hel.sweep=observe").expect("settings");
        let report = crate::check_report(&settings);
        let lines: Vec<&str> = report.lines().collect();
        assert_eq!(lines.len(), crate::tasks::DECLARED.len() + 1);
        assert!(lines.contains(&"hel.sweep=observe"), "{report}");
        assert!(lines.contains(&"asks=act"), "{report}");
        assert!(lines.last().unwrap().starts_with("ok "), "{report}");
    }
}
