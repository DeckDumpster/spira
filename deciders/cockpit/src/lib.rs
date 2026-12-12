//! COCKPIT: the operator's tmux server has its sessions and every dashboard, unless `layout down`
//! dismissed them on purpose. No server, or a session gone, is rebuilt: only `rebuild` makes a
//! cockpit from nothing. A dashboard or a change hook missing is healed in place by
//! `layout ensure`, which respawns nothing that is fine.

use decider::{Ask, Decider, Decision, Input, Row, Values};

use crate::host_wire::{self as wire, Carry, CockpitAsk, CockpitSeen, HostRow, Judged};
use crate::row_hysteresis::{self as hysteresis, Limits};

pub const NAME: &str = "cockpit";
const SESSIONS_KEY: &str = "COCKPIT_SESSIONS";
const DASHBOARDS_KEY: &str = "COCKPIT_DASHBOARDS";
const ROW: HostRow = HostRow {
    row: hysteresis::Row {
        name: NAME,
        resource: "cockpit",
        verb: "rebuild-cockpit",
    },
    read: wire::COCKPIT_READ,
    steps: true,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub limits: Limits,
    pub ask: CockpitAsk,
}

#[derive(Clone, Debug, Default)]
pub struct Decide;

fn judge(body: &str, dashboards: &[String], now: u64) -> Result<Judged, String> {
    let seen: CockpitSeen = serde_json::from_str(body)
        .map_err(|e| format!("{}: unreadable: {e}", wire::COCKPIT_READ))?;
    if seen.held.is_some() {
        return Ok(Judged::held());
    }
    let step = if seen.stood_down {
        None
    } else if !seen.server_up || seen.missing_session.is_some() {
        Some(wire::COCKPIT_REBUILD)
    } else if dashboards.iter().any(|d| !seen.tags.contains(d)) || seen.missing_hook.is_some() {
        Some(wire::COCKPIT_ENSURE)
    } else {
        None
    };
    Ok(match step {
        None => Judged::of(0.0, None, vec![]),
        Some(name) => Judged::of(1.0, None, vec![wire::step(name, NAME, now, 0, &())]),
    })
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;

    fn period_ms(config: &Config) -> u64 {
        config.limits.backstop_ms
    }
    const ROWS: &'static [Row] = &[];

    fn configure(values: &Values) -> Result<Config, String> {
        let words = |key: &str| -> Result<Vec<String>, String> {
            Ok(values
                .get(key)?
                .split_whitespace()
                .map(String::from)
                .collect())
        };
        Ok(Config {
            limits: Limits::configure(values)?,
            ask: CockpitAsk {
                sessions: words(SESSIONS_KEY)?,
                dashboards: words(DASHBOARDS_KEY)?,
            },
        })
    }

    fn declares(&self) -> &[Ask] {
        &[]
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let cfg = input.config;
        wire::turn(&ROW, input, &cfg.limits, &cfg.ask, |body| {
            judge(body, &cfg.ask.dashboards, input.now_ms)
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::host_wire::fixture::*;
    use crate::row_hysteresis::fixture::{limits, values, BACKSTOP_MS, GRACE_MS, HANDOFF};

    fn config() -> Config {
        Decide::configure(&values(&[
            (SESSIONS_KEY, "desk ops"),
            (DASHBOARDS_KEY, "board queue"),
        ]))
        .unwrap()
    }

    fn up(tags: &[&str]) -> CockpitSeen {
        CockpitSeen {
            server_up: true,
            tags: tags.iter().map(|t| t.to_string()).collect(),
            ..CockpitSeen::default()
        }
    }

    fn named(seen: &CockpitSeen) -> Vec<String> {
        let d = looked(
            &Decide,
            &config(),
            1_000,
            &Carry::default(),
            &answered(wire::COCKPIT_READ, seen),
        );
        steps(&d.effects).into_iter().map(|(n, _)| n).collect()
    }

    #[test_id(tyl2v75)]
    #[test]
    fn a_wake_asks_for_the_configured_sessions_and_dashboards() {
        let d = turn_of(
            &Decide,
            &config(),
            0,
            &Carry::default(),
            &decider::Event::Woke,
        );
        let [decider::Effect::Probe(p)] = &d.effects[..] else {
            panic!("{:?}", d.effects)
        };
        assert_eq!(p.name, "source-host.cockpit.read");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&p.input).unwrap(),
            json!({"sessions": ["desk", "ops"], "dashboards": ["board", "queue"]})
        );
    }

    #[test_id(tsvcrnk)]
    #[test]
    fn no_server_or_a_session_gone_is_rebuilt() {
        assert_eq!(named(&CockpitSeen::default()), ["host.cockpit.rebuild"]);
        let mut gone = up(&["board", "queue"]);
        gone.missing_session = Some("ops".into());
        assert_eq!(named(&gone), ["host.cockpit.rebuild"]);
    }

    #[test_id(ts4kxdt)]
    #[test]
    fn a_dashboard_or_a_hook_missing_is_ensured_in_place() {
        assert_eq!(named(&up(&["board"])), ["host.cockpit.ensure"]);
        let mut hookless = up(&["board", "queue"]);
        hookless.missing_hook = Some("pane-exited".into());
        assert_eq!(named(&hookless), ["host.cockpit.ensure"]);
    }

    #[test_id(tlbbz56)]
    #[test]
    fn a_whole_cockpit_or_one_stood_down_on_purpose_takes_no_step() {
        assert!(named(&up(&["queue", "board", "extra"])).is_empty());
        let down = CockpitSeen {
            stood_down: true,
            ..CockpitSeen::default()
        };
        assert!(named(&down).is_empty());
    }

    #[test_id(te91hrs)]
    #[test]
    fn no_step_is_taken_while_the_world_is_halted_or_the_remedies_lane_is_stopped() {
        let held = CockpitSeen {
            held: Some("reconciler: skipped — world is halted".into()),
            ..CockpitSeen::default()
        };
        assert!(named(&held).is_empty());
    }

    #[test_id(tmaks78)]
    #[test]
    fn a_source_reported_down_reaches_the_row_as_an_unread_reading_and_no_step_is_taken() {
        let turns = standing(
            &Decide,
            &config(),
            BACKSTOP_MS,
            GRACE_MS,
            &failed(wire::COCKPIT_READ, "source-host exited"),
        );
        assert!(turns.iter().all(|d| steps(&d.effects).is_empty()));
        assert_eq!(turns.iter().flat_map(|d| incidents(&d.effects)).count(), 1);
    }

    #[test_id(tgdog52)]
    #[test]
    fn rebuilds_that_do_not_bring_the_cockpit_back_are_handed_to_an_incident_at_the_handoff_count()
    {
        let turns = standing(
            &Decide,
            &config(),
            BACKSTOP_MS,
            3_600_000,
            &answered(wire::COCKPIT_READ, &CockpitSeen::default()),
        );
        assert_eq!(
            turns.iter().flat_map(|d| steps(&d.effects)).count(),
            HANDOFF as usize
        );
        let raised: Vec<_> = turns.iter().flat_map(|d| incidents(&d.effects)).collect();
        assert_eq!(
            raised,
            [(
                "reconciler:cockpit".to_string(),
                "reconciler row cockpit: its steps do not close the gap".to_string()
            )]
        );
    }

    #[test_id(ttme79u)]
    #[test]
    fn the_config_reads_the_limits_and_the_cockpits_words() {
        assert_eq!(config().limits, limits());
        assert_eq!(config().ask.sessions, ["desk", "ops"]);
    }
}
