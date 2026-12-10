//! `oom.read`, for `oom-restarts-check`: each restarting unit's count and latest result, and the hold.

use deciders::oom_restarts_check::{OomShow, Seen};
use runtime::units::{UnitDetail, UnitState, Units};

use crate::sentinel::Env;

pub const FACT: &str = "oom.read";

/// Only units that count restarts (services) can be caught restarting repeatedly.
pub fn oom_reads(units: &[UnitDetail]) -> Vec<OomShow> {
    units
        .iter()
        .filter(|u| u.state != UnitState::Absent)
        .filter_map(|u| {
            Some(OomShow {
                unit: u.name.clone(),
                restarts: i64::from(u.n_restarts?),
                result: u.result.clone().unwrap_or_default(),
            })
        })
        .collect()
}

pub fn seen(units: &dyn Units, glob: &str, hold_secs: i64) -> Seen {
    Seen {
        units: units.list(glob).ok().map(|l| oom_reads(&l)),
        hold_secs,
    }
}

pub fn read(env: &Env) -> Result<String, String> {
    let glob = (env.getenv)("SPIRA_OOM_UNITS").unwrap_or_else(|| "spira-*".into());
    let hold_secs = (env.getenv)("SPIRA_OOM_HOLD_SECS")
        .and_then(|v| v.parse().ok())
        .unwrap_or(21600);
    let units = runtime::units::host((env.getenv)("SPIRA_SYSTEMCTL").as_deref());
    super::said(FACT, &seen(&*units, &glob, hold_secs))
}

#[cfg(test)]
mod tests {
    use super::*;
    use runtime::units::ScriptedUnits;
    use std::sync::Arc;

    #[test_id(tpmnq66)]
    #[test]
    fn only_listed_units_that_count_restarts_are_read_and_an_unlistable_manager_reads_as_none() {
        let scripted = ScriptedUnits::new(Arc::new(runtime::ports::VirtualClock::new(0)));
        for (name, restarts) in [("spira-a.service", Some(2)), ("spira-b.timer", None)] {
            scripted.install_detail(UnitDetail {
                name: name.into(),
                state: UnitState::Active,
                n_restarts: restarts,
                result: Some("oom-kill".into()),
                ..UnitDetail::default()
            });
        }
        let s = seen(&scripted, "spira-*", 60);
        assert_eq!(
            s.units,
            Some(vec![OomShow {
                unit: "spira-a.service".into(),
                restarts: 2,
                result: "oom-kill".into(),
            }])
        );
        assert_eq!(s.hold_secs, 60);
        let down = runtime::units::unreachable("no manager");
        assert_eq!(seen(&*down, "spira-*", 60).units, None);
    }
}
