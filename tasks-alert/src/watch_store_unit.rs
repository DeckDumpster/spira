//! `watch.store_unit`'s row: its decision is the `watch-store-unit` decider's, called on the
//! decider contract; here are the runners that read the unit's state for it and send its mail.

use runtime::event::*;
use runtime::units::{UnitFacts, UnitHandle, UnitState, Units};
use runtime::RuntimeError;
use spira_config::process::cfg;
use task_kernel::decide::{Decides, Wiring};

pub use deciders::watch_store_unit::*;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub unit: String,
    pub installed: bool,
}

impl Config {
    pub fn pinned() -> Result<Config, String> {
        Ok(Config {
            unit: cfg(UNIT_KEY)?,
            installed: !cfg("SPIRA_DOLT_DATA")?.is_empty(),
        })
    }
}

/// `active`, `activating` and `reloading` (which the backend reports as active) are up.
fn snapshot_of(unit: &str, facts: Result<UnitFacts, RuntimeError>) -> Snapshot {
    let (up, state) = match facts {
        Ok(f) => (
            matches!(f.state, UnitState::Active | UnitState::Activating),
            format!("{:?}", f.state).to_lowercase(),
        ),
        Err(e) => (false, e.0),
    };
    Snapshot::Unit {
        unit: unit.into(),
        up,
        state,
    }
}

pub fn observe_with(config: &Config, units: Option<&dyn Units>) -> Snapshot {
    if !config.installed {
        return Snapshot::NotInstalled;
    }
    match units {
        Some(units) => snapshot_of(&config.unit, units.facts(&UnitHandle::named(&config.unit))),
        None => Snapshot::Unit {
            unit: config.unit.clone(),
            up: false,
            state: "no unit backend".into(),
        },
    }
}

/// The runner of [`OBSERVE`].
pub fn observe(units: Option<&dyn Units>) -> Result<String, String> {
    serde_json::to_string(&observe_with(&Config::pinned()?, units)).map_err(|e| e.to_string())
}

/// The decider on its own stream.
pub fn registration() -> Registration {
    let wiring = Wiring {
        stream: STREAM,
        wake: TICK,
        state: STATE,
        heard: HEARD,
        source: None,
    };
    Registration::new(NAME, Decides::new(Decide, (), wiring)).with_rows(RowCodec {
        stream: STREAM,
        also: &[],
        tag: STATE,
        split: runtime::rows::split_whole,
        join: runtime::rows::join_whole,
    })
}

pub fn boot() -> (&'static str, &'static str, EventKind) {
    ("watch.store_unit/boot", STREAM, EventKind::new(TICK, ""))
}

// ---- the task's row ----

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: crate::Host> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::None,
        plane: runtime::Plane::Work,
        signal: &[MAIL],
        boot,
        cadence_ms: |_| 0,
        files: |_| vec![],
        units: task_kernel::decide::units::<Decide, S>,
        forge: &[],
        topics: &[],
        period: None,
        effects: EFFECTS,
        runners: &[],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: |_| registration(),
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    ("watch.store_unit.mail", runtime::pools::EffectClass::Store),
    (
        "watch.store_unit.observe",
        runtime::pools::EffectClass::Host,
    ),
];

#[cfg(test)]
mod tests {
    use super::*;
    use runtime::taskrig::TaskRig;
    use task_kernel::answers::WATCH_PUBLISH;

    fn unit_named(name: &str, up: bool, state: &str) -> Snapshot {
        Snapshot::Unit {
            unit: name.into(),
            up,
            state: state.into(),
        }
    }

    #[test_id(ttrefwh)]
    #[test]
    fn active_and_activating_are_up_and_every_other_state_or_a_failed_read_is_down() {
        let facts = |state| {
            Ok(UnitFacts {
                state,
                main_pid: None,
                exit: None,
                since_ms: None,
            })
        };
        for (state, up, word) in [
            (UnitState::Active, true, "active"),
            (UnitState::Activating, true, "activating"),
            (UnitState::Inactive, false, "inactive"),
            (UnitState::Failed, false, "failed"),
            (UnitState::Absent, false, "absent"),
        ] {
            assert_eq!(snapshot_of("u", facts(state)), unit_named("u", up, word));
        }
        assert_eq!(
            snapshot_of("u", Err(RuntimeError::new("no bus"))),
            unit_named("u", false, "no bus")
        );
    }

    #[test_id(t2iuoud)]
    #[test]
    fn observing_without_an_installed_store_or_a_backend_says_so() {
        let installed = Config {
            unit: "u".into(),
            installed: true,
        };
        let absent = Config {
            installed: false,
            ..installed.clone()
        };
        assert_eq!(observe_with(&absent, None), Snapshot::NotInstalled);
        assert_eq!(
            observe_with(&installed, None),
            unit_named("u", false, "no unit backend")
        );
    }

    #[test_id(tpiivme)]
    #[test]
    fn the_row_asks_a_memory_only_observe_and_a_down_answer_mails_what_the_alert_runner_reads() {
        let body = serde_json::to_string(&unit_named("store.service", false, "failed")).unwrap();
        let mut r = TaskRig::new(1, registration())
            .unwrap()
            .double(OBSERVE, move |_| Ok(body.clone()))
            .double(MAIL, |_| Ok("sent".into()))
            .double(WATCH_PUBLISH, |_| Ok("published".into()));
        let (_, stream, kind) = boot();
        r.tick(stream, kind).unwrap();
        let asked: Vec<_> = r
            .requested()
            .iter()
            .map(|q| (q.name.as_str(), q.journaled))
            .collect();
        assert_eq!(
            asked,
            [(OBSERVE, false), (MAIL, true), (WATCH_PUBLISH, true)]
        );
        let mail: crate::alert::Alert = serde_json::from_str(&r.requested()[1].input).unwrap();
        assert!(mail.urgent && mail.subject.starts_with("bead store not running: "));
        r.advance(86_400_000).unwrap();
        assert_eq!(r.requested().len(), 3);
    }
}
