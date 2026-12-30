//! RELEASE: the checkout the harness runs from is the activated release, or a checkout on `main`.
//! No step is declared: the production checkout is never written here, and a gap that stands past
//! the grace is handed to an incident.

use std::path::Path;

use decider::{Ask, Decider, Decision, Input, Row, Values};

use crate::host_wire::{self as wire, Carry, HostRow, Judged, ReleaseSeen};
use crate::row_hysteresis::{self as hysteresis, Limits, Reading};

pub const NAME: &str = "release";
const ROW: HostRow = HostRow {
    row: hysteresis::Row {
        name: NAME,
        resource: "release-checkout",
        verb: "none declared",
        frees: false,
    },
    read: wire::RELEASE_READ,
    steps: false,
};

#[derive(Clone, Debug, Default)]
pub struct Decide;

fn judge(body: &str) -> Result<Judged, String> {
    let seen: ReleaseSeen = serde_json::from_str(body)
        .map_err(|e| format!("{}: unreadable: {e}", wire::RELEASE_READ))?;
    if seen.held.is_some() {
        return Ok(Judged::held());
    }
    let at_target = match (&seen.home, &seen.current) {
        (Some(home), Some(current)) => Path::new(home).starts_with(current),
        _ => false,
    };
    let reading = if at_target || seen.on_main == Some(true) {
        Reading::Gap(0.0)
    } else if seen.home.is_none() || seen.on_main.is_none() {
        Reading::Unreadable("checkout or branch unreadable".into())
    } else {
        Reading::Gap(1.0)
    };
    let what = if reading == Reading::Gap(1.0) {
        format!(
            "harness home {} is neither the activated release nor a checkout on main",
            seen.home.as_deref().unwrap_or("unknown")
        )
    } else {
        String::new()
    };
    Ok(Judged {
        reading,
        steps: vec![],
        what,
    })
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
        wire::turn(&ROW, input, input.config, &(), judge)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host_wire::fixture::*;
    use crate::row_hysteresis::fixture::{limits, values, BACKSTOP_MS, GRACE_MS};

    fn seen(home: Option<&str>, current: Option<&str>, on_main: Option<bool>) -> ReleaseSeen {
        ReleaseSeen {
            held: None,
            home: home.map(String::from),
            current: current.map(String::from),
            on_main,
        }
    }

    const OFF: fn() -> ReleaseSeen = || {
        seen(
            Some("checkouts/old/spira"),
            Some("releases/r9"),
            Some(false),
        )
    };

    fn turns_until(until: u64, seen: &ReleaseSeen) -> Vec<Decision<Carry>> {
        standing(
            &Decide,
            &limits(),
            BACKSTOP_MS,
            until,
            &answered(wire::RELEASE_READ, seen),
        )
    }

    fn raised(turns: &[Decision<Carry>]) -> Vec<(String, String)> {
        turns.iter().flat_map(|d| incidents(&d.effects)).collect()
    }

    #[test_id(twhtj7r)]
    #[test]
    fn a_wake_asks_the_source_for_the_checkout() {
        let d = turn_of(
            &Decide,
            &limits(),
            0,
            &Carry::default(),
            &decider::Event::Woke,
        );
        let [decider::Effect::Probe(p)] = &d.effects[..] else {
            panic!("{:?}", d.effects)
        };
        assert_eq!(p.name, "source-host.release.read");
    }

    #[test_id(tw2orpe)]
    #[test]
    fn a_checkout_off_the_release_is_handed_to_an_incident_once_it_stands_past_the_grace() {
        let early = turns_until(GRACE_MS - BACKSTOP_MS, &OFF());
        assert!(raised(&early).is_empty());
        let late = turns_until(GRACE_MS + 3 * BACKSTOP_MS, &OFF());
        assert_eq!(
            raised(&late),
            [(
                "reconciler:release".to_string(),
                "reconciler row release: harness home checkouts/old/spira is neither the activated release nor a checkout on main"
                    .to_string()
            )]
        );
        assert!(late.iter().all(|d| steps(&d.effects).is_empty()));
    }

    #[test_id(t2saxvf)]
    #[test]
    fn the_handoff_body_says_the_row_declares_no_step_and_the_grace_it_stood_past() {
        let late = turns_until(GRACE_MS, &OFF());
        let call = crate::row_hysteresis::fixture::calls(&late.last().unwrap().effects).remove(0);
        let body: serde_json::Value = serde_json::from_str(&call[2]).unwrap();
        let body = body["body"].as_str().unwrap();
        assert!(
            body.contains("the row declares no step; the gap stood past grace of 600000ms"),
            "{body}"
        );
        assert!(body.contains("unit: release-checkout"), "{body}");
    }

    #[test_id(t69faa6)]
    #[test]
    fn the_activated_release_or_a_checkout_on_main_is_no_gap() {
        let at = seen(Some("releases/r9/spira"), Some("releases/r9"), Some(false));
        assert!(raised(&turns_until(GRACE_MS * 2, &at)).is_empty());
        let main = seen(Some("checkouts/dev/spira"), None, Some(true));
        let d = turns_until(GRACE_MS * 2, &main);
        assert!(raised(&d).is_empty());
        assert_eq!(d.last().unwrap().carry.keep, Default::default());
    }

    #[test_id(t88cgvr)]
    #[test]
    fn a_name_that_only_begins_with_the_release_is_not_inside_it() {
        let beside = seen(Some("releases/r90/spira"), Some("releases/r9"), Some(false));
        assert_eq!(raised(&turns_until(GRACE_MS, &beside)).len(), 1);
    }

    #[test_id(tkvul28)]
    #[test]
    fn a_branch_that_cannot_be_read_is_unreadable_not_a_gap() {
        let d = turns_until(0, &seen(Some("checkouts/x"), None, None));
        assert!(d[0].carry.keep.unreadable.is_some());
        assert_eq!(d[0].carry.keep.first_seen_ms, None);
    }

    #[test_id(tp2lr9q)]
    #[test]
    fn nothing_is_measured_or_handed_on_while_the_world_is_halted_or_the_remedies_lane_is_stopped()
    {
        let mut held = OFF();
        held.held = Some("reconciler: skipped — world is halted".into());
        let d = turns_until(GRACE_MS * 2, &held);
        assert!(raised(&d).is_empty());
        assert_eq!(d.last().unwrap().carry.keep, Default::default());
    }

    #[test_id(tl6i5qs)]
    #[test]
    fn a_source_reported_down_reaches_the_row_as_an_unread_reading_and_nothing_is_stepped() {
        let d = standing(
            &Decide,
            &limits(),
            BACKSTOP_MS,
            GRACE_MS,
            &failed(wire::RELEASE_READ, "source-host exited"),
        );
        assert_eq!(
            raised(&d),
            [(
                "reconciler:release".to_string(),
                "reconciler row release: its reading has gone unanswered past grace".to_string()
            )]
        );
        assert!(d.iter().all(|t| steps(&t.effects).is_empty()));
    }

    #[test_id(td1vxox)]
    #[test]
    fn the_config_is_the_limits_every_row_reads() {
        assert_eq!(Decide::configure(&values(&[])), Ok(limits()));
    }
}
