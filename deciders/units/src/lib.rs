//! UNITS: every unit the installer enables is enabled and running. The source reads each unit's
//! state from systemd; a daemon that is not running is started, never restarted, a running one
//! that is not enabled is enabled without `--now`, and a timer is enabled and started in one call.
//! The store's own unit, a unit the operator suspended and one a release activation waits on are
//! never stepped on.

use decider::{Ask, Decider, Decision, Input, Row, Values};

use crate::host_wire::{self as wire, Activation, Carry, HostRow, Judged, UnitStep, UnitsSeen};
use crate::row_hysteresis::{self as hysteresis, Limits};

pub const NAME: &str = "units";
const ROW: HostRow = HostRow {
    row: hysteresis::Row {
        name: NAME,
        resource: "units",
        verb: "start-unit",
        frees: false,
    },
    read: wire::UNITS_READ,
    steps: true,
};

#[derive(Clone, Debug, Default)]
pub struct Decide;

/// What one unit's reading came to.
#[derive(Debug, PartialEq)]
enum Seen {
    Fine,
    /// Not judged now: suspended, or an activation waits on it.
    Deliberate,
    Unreadable(String),
    /// A gap, and the step that closes it when one is declared.
    Gap(Option<(&'static str, UnitStep)>),
}

fn one(unit: &wire::UnitSeen, activation: Option<&Result<Option<Activation>, String>>) -> Seen {
    if unit.suspended.is_some() {
        return Seen::Deliberate;
    }
    let (enabled, active) = match (&unit.enabled, &unit.active) {
        (Ok(e), Ok(a)) => (e.as_str(), a.as_str()),
        (e, a) => {
            let why: Vec<&str> = [e.as_ref().err(), a.as_ref().err()]
                .into_iter()
                .flatten()
                .map(String::as_str)
                .collect();
            return Seen::Unreadable(why.join(" | "));
        }
    };
    let (is_enabled, is_active) = (enabled == "enabled", active == "active");
    if unit.store {
        return if is_active {
            Seen::Fine
        } else {
            Seen::Gap(None)
        };
    }
    let timer = unit.name.ends_with(".timer");
    if active == "activating" && !timer {
        match activation {
            None => {
                return Seen::Unreadable(format!(
                    "{} is activating and whether a release activation waits on it was not read",
                    unit.name
                ))
            }
            Some(Err(e)) => {
                return Seen::Unreadable(format!(
                    "{} is activating and whether a release activation waits on it is unknown: {e}",
                    unit.name
                ))
            }
            Some(Ok(Some(a))) if a.units.contains(&unit.name) => return Seen::Deliberate,
            Some(Ok(_)) => {}
        }
    }
    if is_enabled && is_active {
        return Seen::Fine;
    }
    let step = |name, now| {
        Some((
            name,
            UnitStep {
                unit: unit.name.clone(),
                now,
            },
        ))
    };
    Seen::Gap(if timer {
        step(wire::UNIT_ENABLE, true)
    } else if !is_active {
        step(wire::UNIT_START, false)
    } else {
        step(wire::UNIT_ENABLE, false)
    })
}

fn judge(body: &str, now: u64) -> Result<Judged, String> {
    let seen: UnitsSeen =
        serde_json::from_str(body).map_err(|e| format!("{}: unreadable: {e}", wire::UNITS_READ))?;
    if seen.held.is_some() {
        return Ok(Judged::held());
    }
    if let Some(why) = seen.unlisted {
        let judged = seen.units.iter().filter(|u| u.suspended.is_none()).count();
        return Err(format!("{why}; {judged} units not observed"));
    }
    let (mut gaps, mut unreadable, mut first, mut down) = (0.0, None, None, vec![]);
    for unit in &seen.units {
        match one(unit, seen.activation.as_ref()) {
            Seen::Fine | Seen::Deliberate => {}
            Seen::Unreadable(why) => {
                unreadable.get_or_insert(why);
            }
            Seen::Gap(step) => {
                gaps += 1.0;
                down.push(unit.name.as_str());
                if first.is_none() {
                    first = step;
                }
            }
        }
    }
    let steps = first
        .map(|(name, input)| wire::step(name, NAME, now, 0, &input))
        .into_iter()
        .collect();
    let what = if down.is_empty() {
        String::new()
    } else {
        format!("not running or not enabled: {}", hysteresis::named(&down))
    };
    Ok(Judged::of(gaps, unreadable, steps).saying(what))
}

impl Decider for Decide {
    type State = Carry;
    type Config = Limits;

    fn period_ms(config: &Limits) -> u64 {
        config.backstop_ms
    }
    const ROWS: &'static [Row] = &[];

    fn configure(values: &Values) -> Result<Limits, String> {
        Limits::configure(values)
    }

    fn declares(&self) -> &[Ask] {
        &[]
    }

    fn decide(&self, input: &Input<'_, Carry, Limits>) -> Decision<Carry> {
        wire::turn(&ROW, input, input.config, &(), |body| {
            judge(body, input.now_ms)
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::host_wire::fixture::*;
    use crate::host_wire::UnitSeen;
    use crate::row_hysteresis::fixture::{limits, values, BACKSTOP_MS, GRACE_MS, HANDOFF};

    fn unit(name: &str, enabled: &str, active: &str) -> UnitSeen {
        UnitSeen {
            name: name.into(),
            suspended: None,
            store: false,
            enabled: Ok(enabled.into()),
            active: Ok(active.into()),
        }
    }

    fn seen(units: Vec<UnitSeen>) -> UnitsSeen {
        UnitsSeen {
            units,
            ..UnitsSeen::default()
        }
    }

    fn turn(seen: &UnitsSeen) -> Decision<Carry> {
        looked(
            &Decide,
            &limits(),
            1_000,
            &Carry::default(),
            &answered(wire::UNITS_READ, seen),
        )
    }

    #[test_id(tbzbskh)]
    #[test]
    fn a_wake_asks_the_source_for_the_units_and_leaves_the_backstop_to_the_engine() {
        let d = turn_of(
            &Decide,
            &limits(),
            7_000,
            &Carry::default(),
            &decider::Event::Woke,
        );
        let [decider::Effect::Probe(p)] = &d.effects[..] else {
            panic!("{:?}", d.effects)
        };
        assert_eq!(p.name, "source-host.units.read");
        assert_eq!(d.next_wake_ms, None);
    }

    #[test_id(tdixubh)]
    #[test]
    fn an_inactive_daemon_the_manifest_wants_is_started_and_never_restarted() {
        let d = turn(&seen(vec![
            unit("a.service", "enabled", "active"),
            unit("b.service", "enabled", "inactive"),
        ]));
        assert_eq!(
            steps(&d.effects),
            [(
                "host.unit.start".to_string(),
                json!({"unit": "b.service", "now": false})
            )]
        );
    }

    #[test_id(tz2uccd)]
    #[test]
    fn a_running_daemon_that_is_not_enabled_is_enabled_without_now() {
        let d = turn(&seen(vec![unit("b.service", "disabled", "active")]));
        assert_eq!(
            steps(&d.effects),
            [(
                "host.unit.enable".to_string(),
                json!({"unit": "b.service", "now": false})
            )]
        );
    }

    #[test_id(t5kkmmw)]
    #[test]
    fn a_timer_is_enabled_and_started_in_one_call() {
        let d = turn(&seen(vec![unit("c.timer", "disabled", "inactive")]));
        assert_eq!(
            steps(&d.effects),
            [(
                "host.unit.enable".to_string(),
                json!({"unit": "c.timer", "now": true})
            )]
        );
    }

    #[test_id(thill7m)]
    #[test]
    fn only_the_first_of_two_gaps_is_stepped_on_and_the_gap_counts_both() {
        let d = turn(&seen(vec![
            unit("a.service", "enabled", "failed"),
            unit("b.service", "enabled", "inactive"),
        ]));
        assert_eq!(steps(&d.effects).len(), 1);
        assert_eq!(steps(&d.effects)[0].1["unit"], "a.service");
        assert_eq!(d.carry.keep.steps[0].gap_before, 2.0);
    }

    #[test_id(toho66n)]
    #[test]
    fn nothing_is_stepped_on_while_every_unit_is_enabled_and_running() {
        let d = turn(&seen(vec![
            unit("a.service", "enabled", "active"),
            unit("t.timer", "enabled", "active"),
        ]));
        assert!(d.effects.is_empty(), "{:?}", d.effects);
        assert_eq!(d.carry.keep, Default::default());
    }

    #[test_id(txyo4m9)]
    #[test]
    fn the_store_unit_down_is_a_gap_no_step_starts() {
        let mut store = unit("dolt.service", "enabled", "inactive");
        store.store = true;
        let d = turn(&seen(vec![store]));
        assert!(steps(&d.effects).is_empty(), "{:?}", d.effects);
        assert_eq!(
            d.carry.keep.steps.len(),
            1,
            "the step is recorded and judged as the engine did"
        );
    }

    #[test_id(tlvo18j)]
    #[test]
    fn a_suspended_unit_and_one_an_activation_waits_on_are_not_stepped_on() {
        let mut suspended = unit("a.service", "enabled", "inactive");
        suspended.suspended = Some("a: operator".into());
        let waited = unit("b.service", "enabled", "activating");
        let mut s = seen(vec![suspended, waited]);
        s.activation = Some(Ok(Some(Activation {
            sha: "abc".into(),
            units: vec!["b.service".into()],
        })));
        let d = turn(&s);
        assert!(d.effects.is_empty(), "{:?}", d.effects);
    }

    #[test_id(tovrbrm)]
    #[test]
    fn an_activating_daemon_no_activation_waits_on_is_enabled_and_running_or_not() {
        let mut s = seen(vec![unit("b.service", "disabled", "activating")]);
        s.activation = Some(Ok(None));
        let d = turn(&s);
        assert_eq!(steps(&d.effects)[0].0, "host.unit.start");
    }

    #[test_id(t7denio)]
    #[test]
    fn no_step_is_taken_while_the_world_is_halted_or_the_remedies_lane_is_stopped() {
        let mut s = seen(vec![unit("b.service", "enabled", "inactive")]);
        s.held = Some("reconciler: skipped — world is halted".into());
        let d = turn(&s);
        assert!(d.effects.is_empty(), "{:?}", d.effects);
        assert_eq!(d.carry.keep, Default::default());
    }

    #[test_id(to05xrr)]
    #[test]
    fn a_source_reported_down_reaches_the_row_as_an_unread_reading_and_no_step_is_taken() {
        let d = looked(
            &Decide,
            &limits(),
            0,
            &Carry::default(),
            &failed(wire::UNITS_READ, "source-host exited: exit status: 3"),
        );
        assert!(d.effects.is_empty(), "{:?}", d.effects);
        assert_eq!(d.carry.keep.unreadable, Some((0, false)));
        let late = standing(
            &Decide,
            &limits(),
            BACKSTOP_MS,
            GRACE_MS,
            &failed(wire::UNITS_READ, "gone"),
        );
        let raised: Vec<_> = late.iter().flat_map(|d| incidents(&d.effects)).collect();
        assert_eq!(
            raised,
            [(
                "reconciler:units".to_string(),
                "reconciler row units: its reading has gone unanswered past grace".to_string()
            )]
        );
        assert!(late.iter().all(|d| steps(&d.effects).is_empty()));
    }

    #[test_id(tj2pmcz)]
    #[test]
    fn a_listing_systemd_did_not_answer_is_unreadable() {
        let mut s = seen(vec![unit("b.service", "enabled", "inactive")]);
        s.unlisted = Some("ListUnits: no bus".into());
        let d = turn(&s);
        assert!(d.effects.is_empty());
        assert!(d.carry.keep.unreadable.is_some());
    }

    #[test_id(t5g94u2)]
    #[test]
    fn starts_that_do_not_bring_the_unit_up_are_handed_to_an_incident_at_the_handoff_count() {
        let answer = answered(
            wire::UNITS_READ,
            &seen(vec![unit("b.service", "enabled", "inactive")]),
        );
        let turns = standing(&Decide, &limits(), BACKSTOP_MS, 3_600_000, &answer);
        let started = turns.iter().flat_map(|d| steps(&d.effects)).count();
        let raised: Vec<_> = turns.iter().flat_map(|d| incidents(&d.effects)).collect();
        assert_eq!(started, HANDOFF as usize);
        assert_eq!(
            raised,
            [(
                "reconciler:units".to_string(),
                "reconciler row units: not running or not enabled: b.service".to_string()
            )]
        );
    }

    #[test_id(tvjrhyz)]
    #[test]
    fn the_config_is_the_limits_every_row_reads() {
        assert_eq!(Decide::configure(&values(&[])), Ok(limits()));
    }
}
