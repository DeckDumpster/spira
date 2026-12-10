//! `watch.store_unit.observe`: the state of the bead store's unit.

use deciders::watch_store_unit::{Snapshot, UNIT_KEY};
use runtime::units::{UnitFacts, UnitHandle, UnitState, Units};
use runtime::RuntimeError;
use spira_config::process::cfg;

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
pub fn snapshot_of(unit: &str, facts: Result<UnitFacts, RuntimeError>) -> Snapshot {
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

pub fn observe(units: Option<&dyn Units>) -> Result<String, String> {
    serde_json::to_string(&observe_with(&Config::pinned()?, units)).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit_named(name: &str, up: bool, state: &str) -> Snapshot {
        Snapshot::Unit {
            unit: name.into(),
            up,
            state: state.into(),
        }
    }

    #[test_id(t8lgd8m)]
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

    #[test_id(t1o7r0n)]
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
}
