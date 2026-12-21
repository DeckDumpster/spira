//! What each unit's alarms are judged from, pushed on every sentinel pass: when a failed run was
//! first seen, how many runs in a row have failed, an OOM kill, and when a unit was first seen off
//! the current release. The bounds are the rules'.

use std::collections::BTreeMap;
use std::path::Path;

use runtime::units::{Exit, UnitDetail, UnitHandle, UnitState, Units};
use serde::{Deserialize, Serialize};
use spira_otel::metrics::{MetricsSink, Point};

use super::pressure::wall_now;
use crate::sentinel::Env;

pub const FAILED_SINCE: &str = "spira_unit_failed_since";
pub const FAILED_RUNS: &str = "spira_unit_failed_runs";
pub const OOM_KILLED: &str = "spira_unit_oom_killed";
pub const OFF_SINCE: &str = "spira_unit_off_release_since";

const SIGTERM: i32 = 15;
const CARRY: &str = "unit-facts.json";

/// One unit's failed runs: the run last counted, when it was first seen failing (0 once the unit
/// has left `failed`) and how many runs in a row have failed.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failed {
    pub invocation: String,
    pub since: u64,
    pub runs: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub failed: BTreeMap<String, Failed>,
    pub off: BTreeMap<String, u64>,
}

/// The unit's tally after this look; `None` drops it. A stop by SIGTERM is no failure, and a
/// timeout is another rule's.
fn tally(prev: Option<&Failed>, run: &UnitDetail, now: u64) -> Option<Failed> {
    let result = run.result.as_deref().unwrap_or_default();
    let invocation = run.invocation_id.clone().unwrap_or_default();
    match run.active_state.as_deref().unwrap_or_default() {
        "failed" if result == "timeout" => None,
        "failed" if result == "signal" && run.exit == Some(Exit::Signal(SIGTERM)) => None,
        "failed" => Some(match prev {
            Some(p) if p.invocation == invocation && p.since > 0 => p.clone(),
            Some(p) if p.invocation == invocation => Failed {
                since: now,
                ..p.clone()
            },
            prev => Failed {
                invocation,
                since: now,
                runs: prev.map_or(0, |p| p.runs) + 1,
            },
        }),
        "activating" | "deactivating" | "reloading" => prev.map(|p| Failed {
            since: 0,
            ..p.clone()
        }),
        _ => None,
    }
}

/// The failed runs after this look at the units `failed` names and those already tallied. A unit
/// that could not be read keeps its tally.
fn failures(
    units: &dyn Units,
    failed: &[String],
    prev: &BTreeMap<String, Failed>,
    now: u64,
) -> BTreeMap<String, Failed> {
    let mut names: Vec<&String> = failed.iter().chain(prev.keys()).collect();
    names.sort();
    names.dedup();
    names
        .into_iter()
        .filter_map(|unit| {
            let next = match units.detail(&UnitHandle::named(unit)) {
                Ok(run) => tally(prev.get(unit), &run, now),
                Err(_) => prev.get(unit).cloned(),
            };
            next.map(|n| (unit.clone(), n))
        })
        .collect()
}

/// The listed units whose latest stop was the OOM killer's.
fn oom_killed(units: &[UnitDetail]) -> Vec<String> {
    units
        .iter()
        .filter(|u| u.state != UnitState::Absent && u.result.as_deref() == Some("oom-kill"))
        .map(|u| u.name.clone())
        .collect()
}

/// What one pass could read; a part that is `None` is neither pushed nor forgotten.
struct Looked<'a> {
    failed: Option<&'a [String]>,
    oom: Option<Vec<String>>,
    off: Option<Vec<String>>,
}

/// The carry after this pass, and each sample as series, unit and value. A unit no longer failed
/// or off the release is told 0 once.
fn step(
    units: &dyn Units,
    carry: &Carry,
    looked: Looked,
    now: u64,
) -> (Carry, Vec<(&'static str, String, u64)>) {
    let mut next = carry.clone();
    let mut samples = Vec::new();
    if let Some(failed) = looked.failed {
        next.failed = failures(units, failed, &carry.failed, now);
        for (unit, f) in &next.failed {
            samples.push((FAILED_SINCE, unit.clone(), f.since));
            samples.push((FAILED_RUNS, unit.clone(), f.runs));
        }
        for unit in carry
            .failed
            .keys()
            .filter(|u| !next.failed.contains_key(*u))
        {
            samples.push((FAILED_SINCE, unit.clone(), 0));
            samples.push((FAILED_RUNS, unit.clone(), 0));
        }
    }
    for unit in looked.oom.into_iter().flatten() {
        samples.push((OOM_KILLED, unit, 1));
    }
    if let Some(off) = looked.off {
        next.off = off
            .into_iter()
            .map(|u| {
                let since = carry.off.get(&u).copied().unwrap_or(now);
                (u, since)
            })
            .collect();
        for (unit, since) in &next.off {
            samples.push((OFF_SINCE, unit.clone(), *since));
        }
        for unit in carry.off.keys().filter(|u| !next.off.contains_key(*u)) {
            samples.push((OFF_SINCE, unit.clone(), 0));
        }
    }
    (next, samples)
}

fn push(sink: &MetricsSink, samples: &[(&'static str, String, u64)]) {
    for (name, unit, value) in samples {
        sink.push(
            &[Point::Gauge {
                name,
                value: *value as f64,
            }],
            &[("unit", unit)],
        );
    }
}

fn read_carry(path: &Path) -> Carry {
    match std::fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text).unwrap_or_else(|e| {
            eprintln!("source-disk: {}: {e}", path.display());
            Carry::default()
        }),
        Err(_) => Carry::default(),
    }
}

fn write_carry(path: &Path, carry: &Carry) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, serde_json::to_string(carry)?)?;
    std::fs::rename(tmp, path)
}

pub fn push_for(env: &Env) {
    let Ok(run) = (env.cfg)("SPIRA_RUN") else {
        return;
    };
    let units = super::units(env);
    let failed =
        watchtower::failed_units::gather(&*units).map(watchtower::ctrl_gate::without_suspended);
    let glob = (env.getenv)("SPIRA_OOM_UNITS").unwrap_or_else(|| "spira-*".into());
    let path = Path::new(&run).join(CARRY);
    let (next, samples) = step(
        &*units,
        &read_carry(&path),
        Looked {
            failed: failed.as_deref(),
            oom: units.list(&glob).ok().map(|l| oom_killed(&l)),
            off: super::release_currency::read(env)
                .map(|off| off.into_iter().map(|o| o.unit).collect()),
        },
        wall_now().max(0) as u64,
    );
    if let Err(e) = write_carry(&path, &next) {
        eprintln!("source-disk: {}: {e}", path.display());
    }
    let endpoint = (env.cfg)("SPIRA_METRICS_ENDPOINT").ok();
    push(
        &spira_otel::metrics::sink_for(endpoint.as_deref(), crate::NAME),
        &samples,
    );
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use runtime::units::ScriptedUnits;
    use spira_otel::metrics::fixture;

    use super::*;

    fn scripted() -> ScriptedUnits {
        ScriptedUnits::new(Arc::new(runtime::ports::VirtualClock::new(0)))
    }

    fn run(state: &str, invocation: &str, result: &str) -> UnitDetail {
        UnitDetail {
            name: "a.service".into(),
            state: UnitState::Failed,
            active_state: Some(state.into()),
            invocation_id: Some(invocation.into()),
            result: Some(result.into()),
            ..UnitDetail::default()
        }
    }

    #[test_id(t9qe1ua)]
    #[test]
    fn each_failed_run_counts_once_and_a_timeout_a_sigterm_stop_or_a_success_drops_the_count() {
        let first = tally(None, &run("failed", "i1", "exit-code"), 100).unwrap();
        assert_eq!((first.since, first.runs), (100, 1));
        let same = tally(Some(&first), &run("failed", "i1", "exit-code"), 200).unwrap();
        assert_eq!((same.since, same.runs), (100, 1));
        let starting = tally(Some(&same), &run("activating", "i2", "success"), 250).unwrap();
        assert_eq!((starting.since, starting.runs), (0, 1));
        let second = tally(Some(&starting), &run("failed", "i2", "exit-code"), 300).unwrap();
        assert_eq!((second.since, second.runs), (300, 2));
        assert_eq!(
            tally(Some(&second), &run("failed", "i3", "timeout"), 400),
            None
        );
        let mut term = run("failed", "i3", "signal");
        term.exit = Some(Exit::Signal(SIGTERM));
        assert_eq!(tally(Some(&second), &term, 400), None);
        assert_eq!(
            tally(Some(&second), &run("active", "i3", "success"), 400),
            None
        );
    }

    #[test_id(tn3k0vd)]
    #[test]
    fn a_unit_that_recovers_is_told_zero_once_and_a_part_that_cannot_be_read_is_left_alone() {
        let units = scripted();
        units.install_detail(run("failed", "i1", "exit-code"));
        let failed = vec!["a.service".to_string()];
        let looked = |failed, off: Option<Vec<String>>| Looked {
            failed,
            oom: None,
            off,
        };
        let (carry, _) = step(
            &units,
            &Carry::default(),
            looked(Some(&failed), Some(vec!["b.service".into()])),
            100,
        );
        let (kept, samples) = step(&units, &carry, looked(None, None), 150);
        assert_eq!((kept, samples), (carry.clone(), vec![]));

        units.install_detail(run("active", "i2", "success"));
        let (next, samples) = step(&units, &carry, looked(Some(&[]), Some(vec![])), 200);
        assert_eq!(
            samples,
            [
                (FAILED_SINCE, "a.service".to_string(), 0),
                (FAILED_RUNS, "a.service".to_string(), 0),
                (OFF_SINCE, "b.service".to_string(), 0),
            ]
        );
        assert_eq!(next, Carry::default());
    }

    #[test_id(tpmnq66)]
    #[test]
    fn only_a_listed_unit_the_oom_killer_stopped_is_told() {
        let listed = [
            run("active", "i1", "oom-kill"),
            run("active", "i1", "success"),
            UnitDetail::absent("c.service"),
        ];
        assert_eq!(oom_killed(&listed), ["a.service"]);
    }

    #[test_id(t5hw2cz)]
    #[test]
    fn each_sample_is_pushed_under_its_unit() {
        let ((), got) = fixture::capture(|s| push(s, &[(OOM_KILLED, "a.service".into(), 1)]));
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].name, OOM_KILLED);
        assert_eq!(
            got[0].labels.get("unit").map(String::as_str),
            Some("a.service")
        );
    }
}
