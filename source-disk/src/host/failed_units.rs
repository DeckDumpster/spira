//! `failed-units.read`, for `failing-units-check`: the failed units, and the run of each of them and
//! of each unit the decider asked about.

use deciders::failing_units_check::{Run, Seen, UnitRun, UnitsAsk};
use runtime::units::{Exit, UnitHandle, Units};

use crate::sentinel::Env;

pub const FACT: &str = "failed-units.read";

const SIGTERM: i32 = 15;

fn unit_run(units: &dyn Units, unit: &str) -> Option<Run> {
    let d = units.detail(&UnitHandle::named(unit)).ok()?;
    Some(Run {
        active_state: d.active_state.unwrap_or_default(),
        invocation: d.invocation_id.unwrap_or_default(),
        result: d.result.unwrap_or_default(),
        sigterm: d.exit == Some(Exit::Signal(SIGTERM)),
    })
}

/// The units `failed` names then the `asked` ones it does not, less those `keep` drops, each with
/// its run; no units when `failed` could not be gathered.
pub fn seen(
    units: &dyn Units,
    failed: Option<Vec<String>>,
    asked: &[String],
    keep: &dyn Fn(Vec<String>) -> Vec<String>,
) -> Seen {
    let Some(mut names) = failed else {
        return Seen::default();
    };
    for u in asked {
        if !names.contains(u) {
            names.push(u.clone());
        }
    }
    Seen {
        units: Some(
            keep(names)
                .into_iter()
                .map(|unit| UnitRun {
                    run: unit_run(units, &unit),
                    unit,
                })
                .collect(),
        ),
    }
}

pub fn read(env: &Env, input: &str) -> Result<String, String> {
    let asked: UnitsAsk = if input.trim().is_empty() {
        UnitsAsk::default()
    } else {
        serde_json::from_str(input).map_err(|e| format!("{FACT} input: {e}"))?
    };
    let units = runtime::units::host((env.getenv)("SPIRA_SYSTEMCTL").as_deref());
    let failed = watchtower::failed_units::gather(&*units);
    super::said(
        FACT,
        &seen(
            &*units,
            failed,
            &asked.units,
            &watchtower::ctrl_gate::without_suspended,
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use runtime::units::{ScriptedUnits, UnitDetail};
    use std::sync::Arc;

    #[test_id(t6lsfdj)]
    #[test]
    fn each_failed_and_asked_unit_is_read_once_and_one_the_filter_drops_is_not() {
        let scripted = ScriptedUnits::new(Arc::new(runtime::ports::VirtualClock::new(0)));
        scripted.install_detail(UnitDetail {
            name: "a.service".into(),
            state: runtime::units::UnitState::Failed,
            active_state: Some("failed".into()),
            invocation_id: Some("i1".into()),
            result: Some("signal".into()),
            exit: Some(Exit::Signal(SIGTERM)),
            ..UnitDetail::default()
        });
        let keep = |names: Vec<String>| -> Vec<String> {
            names.into_iter().filter(|n| n != "held.service").collect()
        };
        let s = seen(
            &scripted,
            Some(vec!["a.service".into(), "held.service".into()]),
            &["a.service".into(), "b.service".into()],
            &keep,
        );
        let units = s.units.unwrap();
        let names: Vec<&str> = units.iter().map(|u| u.unit.as_str()).collect();
        assert_eq!(names, ["a.service", "b.service"]);
        assert_eq!(
            units[0].run,
            Some(Run {
                active_state: "failed".into(),
                invocation: "i1".into(),
                result: "signal".into(),
                sigterm: true,
            })
        );
    }

    #[test_id(tprw8lc)]
    #[test]
    fn a_manager_that_could_not_be_asked_reads_as_no_units() {
        let down = runtime::units::unreachable("no manager");
        assert_eq!(
            seen(&*down, None, &["a.service".into()], &|n| n),
            Seen::default()
        );
        assert_eq!(watchtower::failed_units::gather(&*down), None);
    }
}
