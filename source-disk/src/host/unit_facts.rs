//! What each unit's alarms are judged from, pushed on every sentinel pass: when a failed run was
//! first seen, how many runs in a row have failed, when it was last OOM-killed, when it was first
//! seen off the current release, and the configured bounds the rules judge those by.

use std::collections::BTreeMap;
use std::path::Path;

use runtime::units::{Exit, UnitDetail, UnitHandle, UnitState, Units};
use serde::{Deserialize, Serialize};
use spira_otel::metrics::{MetricsSink, Point};

use super::wall_now;
use crate::sentinel::Env;

pub const FAILED_SINCE: &str = "spira_unit_failed_since";
pub const FAILED_RUNS: &str = "spira_unit_failed_runs";
pub const OOM_KILLED_AT: &str = "spira_unit_oom_killed_at";
pub const OFF_SINCE: &str = "spira_unit_off_release_since";
pub const FAILED_BOUND: &str = "spira_unit_failed_bound_seconds";
pub const RUNS_BOUND: &str = "spira_unit_failed_runs_bound";
pub const OOM_HOLD: &str = "spira_unit_oom_hold_seconds";
pub const OFF_BOUND: &str = "spira_unit_off_release_bound_seconds";

const SIGTERM: i32 = 15;
const CARRY: &str = "unit-facts.json";

/// One unit's failed runs: the run last counted, when it was first seen failing (0 once the unit
/// has left `failed`) and how many runs in a row have failed. `up` is the run the last look found
/// `active`, kept only for a unit that restarts for ever.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failed {
    pub invocation: String,
    pub since: u64,
    pub runs: u64,
    pub up: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub failed: BTreeMap<String, Failed>,
    pub off: BTreeMap<String, u64>,
    pub oom: BTreeMap<String, u64>,
}

/// The unit's tally after this look; `None` drops it. A stop by SIGTERM is no failure, and a
/// timeout is another rule's. A unit that restarts for ever reads `active` just before a run
/// fails, so only a second look in a row finding the same run `active` drops its tally.
fn tally(
    prev: Option<&Failed>,
    run: &UnitDetail,
    restarts_for_ever: bool,
    now: u64,
) -> Option<Failed> {
    let result = run.result.as_deref().unwrap_or_default();
    let invocation = run.invocation_id.clone().unwrap_or_default();
    let excused =
        result == "timeout" || (result == "signal" && run.exit == Some(Exit::Signal(SIGTERM)));
    let restarting = restarts_for_ever
        && run.sub_state.as_deref() == Some("auto-restart")
        && !excused
        && !matches!(result, "" | "success");
    let up = prev.and_then(|p| p.up.as_ref());
    let prev = prev.map(|p| Failed {
        up: None,
        ..p.clone()
    });
    let prev = prev.as_ref();
    match run.active_state.as_deref().unwrap_or_default() {
        // A unit that never comes up is never `failed`: it waits to restart. It counts as one
        // stretch of failing, each run seen as one more.
        "activating" if restarting => Some(match prev {
            Some(p) => Failed {
                since: if p.since > 0 { p.since } else { now },
                runs: p.runs + u64::from(p.invocation != invocation),
                invocation,
                up: None,
            },
            None => Failed {
                invocation,
                since: now,
                runs: 1,
                up: None,
            },
        }),
        "failed" if excused => None,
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
                up: None,
            },
        }),
        "activating" | "deactivating" | "reloading" => prev.map(|p| Failed {
            since: if restarts_for_ever { p.since } else { 0 },
            ..p.clone()
        }),
        "active" if restarts_for_ever && up != Some(&invocation) => prev.map(|p| Failed {
            up: Some(invocation),
            ..p.clone()
        }),
        _ => None,
    }
}

/// The failed runs after this look at the units `failed` names, those already tallied and the
/// compile cache's, which restarts for ever instead of failing. A unit that could not be read
/// keeps its tally.
fn failures(
    units: &dyn Units,
    failed: &[String],
    prev: &BTreeMap<String, Failed>,
    now: u64,
) -> BTreeMap<String, Failed> {
    let cache = format!("{}.service", spira_config::build::SERVER_UNIT);
    let mut names: Vec<&String> = failed.iter().chain(prev.keys()).chain([&cache]).collect();
    names.sort();
    names.dedup();
    names
        .into_iter()
        .filter_map(|unit| {
            let next = match units.detail(&UnitHandle::named(unit)) {
                Ok(run) => tally(prev.get(unit), &run, *unit == cache, now),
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
    oom_hold: u64,
}

/// The carry after this pass, and each sample as series, unit and value. A unit no longer failed,
/// off the release or inside its OOM hold is told 0 once.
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
    if let Some(killed) = looked.oom {
        next.oom
            .retain(|_, at| now.saturating_sub(*at) < looked.oom_hold);
        next.oom.extend(killed.into_iter().map(|u| (u, now)));
        for (unit, at) in &next.oom {
            samples.push((OOM_KILLED_AT, unit.clone(), *at));
        }
        for unit in carry.oom.keys().filter(|u| !next.oom.contains_key(*u)) {
            samples.push((OOM_KILLED_AT, unit.clone(), 0));
        }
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

/// Each bound that reads, as its series and value.
fn bounds(env: &Env) -> Vec<(&'static str, u64)> {
    let env_or = |key: &str, default: u64| {
        (env.getenv)(key)
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(default)
    };
    let cfg = |key: &str| (env.cfg)(key).ok()?.trim().parse::<u64>().ok();
    [
        (
            FAILED_BOUND,
            cfg("SPIRA_FAILED_UNITS_WARN_MINS").map(|m| m * 60),
        ),
        (RUNS_BOUND, cfg("SPIRA_FAILED_UNIT_RUNS")),
        (OOM_HOLD, Some(env_or("SPIRA_OOM_HOLD_SECS", 21600))),
        (OFF_BOUND, cfg("SPIRA_RELEASE_STALE_SECS")),
    ]
    .into_iter()
    .filter_map(|(name, value)| Some((name, value?)))
    .collect()
}

pub fn push_for(env: &Env) {
    let Ok(run) = (env.cfg)("SPIRA_RUN") else {
        return;
    };
    let units = super::units(env);
    let failed =
        watchtower::failed_units::gather(&*units).map(watchtower::ctrl_gate::without_suspended);
    let glob = (env.getenv)("SPIRA_OOM_UNITS").unwrap_or_else(|| "spira-*".into());
    let bounds = bounds(env);
    let path = Path::new(&run).join(CARRY);
    let (next, samples) = step(
        &*units,
        &read_carry(&path),
        Looked {
            failed: failed.as_deref(),
            oom: units.list(&glob).ok().map(|l| oom_killed(&l)),
            off: super::release_currency::read(env)
                .map(|off| off.into_iter().map(|o| o.unit).collect()),
            oom_hold: bounds
                .iter()
                .find(|(n, _)| *n == OOM_HOLD)
                .map_or(0, |(_, v)| *v),
        },
        wall_now().max(0) as u64,
    );
    if let Err(e) = write_carry(&path, &next) {
        eprintln!("source-disk: {}: {e}", path.display());
    }
    let endpoint = (env.cfg)("SPIRA_METRICS_ENDPOINT").ok();
    let sink = spira_otel::metrics::sink_for(endpoint.as_deref(), crate::NAME);
    push(&sink, &samples);
    for (name, value) in bounds {
        sink.push(
            &[Point::Gauge {
                name,
                value: value as f64,
            }],
            &[],
        );
    }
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
        let first = tally(None, &run("failed", "i1", "exit-code"), false, 100).unwrap();
        assert_eq!((first.since, first.runs), (100, 1));
        let same = tally(Some(&first), &run("failed", "i1", "exit-code"), false, 200).unwrap();
        assert_eq!((same.since, same.runs), (100, 1));
        let starting = tally(Some(&same), &run("activating", "i2", "success"), false, 250).unwrap();
        assert_eq!((starting.since, starting.runs), (0, 1));
        let second = tally(
            Some(&starting),
            &run("failed", "i2", "exit-code"),
            false,
            300,
        )
        .unwrap();
        assert_eq!((second.since, second.runs), (300, 2));
        assert_eq!(
            tally(Some(&second), &run("failed", "i3", "timeout"), false, 400),
            None
        );
        let mut term = run("failed", "i3", "signal");
        term.exit = Some(Exit::Signal(SIGTERM));
        assert_eq!(tally(Some(&second), &term, false, 400), None);
        assert_eq!(
            tally(Some(&second), &run("active", "i3", "success"), false, 400),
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
            oom_hold: 60,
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

    #[test_id(tw5h9ce)]
    #[test]
    fn a_cache_unit_that_restarts_for_ever_passes_the_bound_and_one_that_comes_up_does_not() {
        let units = scripted();
        let cache = format!("{}.service", spira_config::build::SERVER_UNIT);
        let look = |carry: &Carry, state: &str, sub: &str, invocation: &str, now| {
            let mut seen = run(state, invocation, "exit-code");
            seen.name = cache.clone();
            seen.sub_state = Some(sub.into());
            units.install_detail(seen);
            let looked = Looked {
                failed: Some(&[]),
                oom: None,
                off: None,
                oom_hold: 60,
            };
            step(&units, carry, looked, now)
        };
        let told = |samples: &[(&str, String, u64)], since, runs| {
            for want in [
                (FAILED_SINCE, cache.clone(), since),
                (FAILED_RUNS, cache.clone(), runs),
            ] {
                assert!(samples.contains(&want), "{want:?} not in {samples:?}");
            }
        };
        let mut carry = Carry::default();
        for (n, invocation) in ["i1", "i2", "i3"].into_iter().enumerate() {
            let now = 100 + 300 * n as u64;
            let runs = n as u64 + 1;
            let (next, samples) = look(&carry, "activating", "auto-restart", invocation, now);
            told(&samples, 100, runs);
            carry = next;
            for (state, sub) in [
                ("deactivating", "stop-sigterm"),
                ("reloading", "reload"),
                ("activating", "start-pre"),
                ("active", "running"),
            ] {
                let (next, samples) = look(&carry, state, sub, &format!("{invocation}-next"), now);
                told(&samples, 100, runs);
                carry = next;
            }
        }
        // `active` twice in a row, but on two runs, is no recovery.
        let (carry, samples) = look(&carry, "active", "running", "i4", 1000);
        told(&samples, 100, 3);
        let (up, samples) = look(&carry, "active", "running", "i4", 1300);
        told(&samples, 0, 0);
        assert_eq!(up, Carry::default());
        // A timeout is another rule's, and no other unit is judged while it waits to restart.
        let mut waiting = run("activating", "i1", "timeout");
        waiting.sub_state = Some("auto-restart".into());
        assert_eq!(tally(None, &waiting, true, 100), None);
        waiting.result = Some("exit-code".into());
        assert_eq!(tally(None, &waiting, false, 100), None);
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

    #[test_id(tx4m8sq)]
    #[test]
    fn a_kill_is_told_until_its_hold_passes_and_a_later_kill_restarts_it() {
        let units = scripted();
        let look = |oom: &[&str]| Looked {
            failed: None,
            oom: Some(oom.iter().map(|u| u.to_string()).collect()),
            off: None,
            oom_hold: 60,
        };
        let told = |at| [(OOM_KILLED_AT, "a.service".to_string(), at)];
        let (carry, samples) = step(&units, &Carry::default(), look(&["a.service"]), 100);
        assert_eq!(samples, told(100));
        let (carry, samples) = step(&units, &carry, look(&[]), 159);
        assert_eq!(samples, told(100));
        let (again, samples) = step(&units, &carry, look(&["a.service"]), 159);
        assert_eq!(samples, told(159));
        let (carry, samples) = step(&units, &again, look(&[]), 219);
        assert_eq!(samples, told(0));
        assert_eq!(carry, Carry::default());
    }

    #[test_id(t5hw2cz)]
    #[test]
    fn each_sample_is_pushed_under_its_unit() {
        let ((), got) = fixture::capture(|s| push(s, &[(OOM_KILLED_AT, "a.service".into(), 1)]));
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].name, OOM_KILLED_AT);
        assert_eq!(
            got[0].labels.get("unit").map(String::as_str),
            Some("a.service")
        );
    }
}
