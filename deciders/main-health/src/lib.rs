//! MAIN HEALTH: the landing ref passes the fences every branch is judged by, since a red base
//! turns every bead's gate red. `source-reconciler` runs the fences on a checkout of the landing
//! ref; the row declares no step, and a red fence standing past the grace is handed to an incident.
//! An unread or unobservable fence is handed to none.

use decider::{Ask, Decider, Decision, Effect, Input, Row, Values};

use crate::host_wire::{self as host, Carry, HostRow, Judged, Unread};
use crate::reconciler_wire::{self as wire, HealthSeen, Verdict};
use crate::row_hysteresis::{self as hysteresis, Limits};

pub const NAME: &str = "main-health";
const ROW: HostRow = HostRow {
    row: hysteresis::Row {
        name: NAME,
        resource: "main-branch",
        verb: "none declared",
        frees: false,
    },
    read: wire::MAIN_HEALTH_READ,
    steps: false,
};

#[derive(Clone, Debug, Default)]
pub struct Decide;

fn judge(body: &str) -> Result<Judged, String> {
    let seen: HealthSeen = serde_json::from_str(body)
        .map_err(|e| format!("{}: unreadable: {e}", wire::MAIN_HEALTH_READ))?;
    if seen.held.is_some() {
        return Ok(Judged::held());
    }
    let (mut gap, mut unreadable, mut red) = (0.0, None, vec![]);
    for f in &seen.fences {
        match &f.verdict {
            Verdict::Red(_) => {
                gap += 1.0;
                red.push(f.key.as_str());
            }
            Verdict::Unobservable(why) => {
                unreadable.get_or_insert(why.clone());
            }
            Verdict::Passes | Verdict::Deliberate(_) => {}
        }
    }
    let what = if red.is_empty() {
        String::new()
    } else {
        format!("the landing ref fails {}", hysteresis::named(&red))
    };
    Ok(Judged::of(gap, unreadable, vec![]).saying(what))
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
        let mut d = host::turn_with(&ROW, input, input.config, Unread::Ignored, &(), judge);
        for e in &mut d.effects {
            if let Effect::Probe(r) = e {
                r.deadline_ms = wire::MAIN_HEALTH_DEADLINE_MS;
            }
        }
        d
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host_wire::fixture::*;
    use crate::reconciler_wire::Fence;
    use crate::row_hysteresis::fixture::{limits, values, BACKSTOP_MS, GRACE_MS};

    fn seen(verdicts: &[Verdict]) -> HealthSeen {
        HealthSeen {
            held: None,
            fences: verdicts
                .iter()
                .enumerate()
                .map(|(n, v)| Fence {
                    key: format!("main-health:{n}"),
                    verdict: v.clone(),
                })
                .collect(),
        }
    }

    fn red() -> Verdict {
        Verdict::Red("lint red at abc".into())
    }

    #[test_id(tl9q2pz)]
    #[test]
    fn a_wake_asks_for_the_fences_under_a_deadline_a_checkout_and_two_fences_fit() {
        let d = turn_of(
            &Decide,
            &limits(),
            0,
            &Carry::default(),
            &decider::Event::Woke,
        );
        let [Effect::Probe(p)] = &d.effects[..] else {
            panic!("{:?}", d.effects)
        };
        assert_eq!(
            (p.name.as_str(), p.deadline_ms),
            (wire::MAIN_HEALTH_READ, wire::MAIN_HEALTH_DEADLINE_MS)
        );
    }

    #[test_id(ttnsinn)]
    #[test]
    fn a_red_fence_takes_no_step_and_is_handed_on_once_it_stands_past_the_grace() {
        let answer = answered(wire::MAIN_HEALTH_READ, &seen(&[Verdict::Passes, red()]));
        let turns = standing(&Decide, &limits(), BACKSTOP_MS, GRACE_MS * 2, &answer);
        assert!(turns.iter().all(|d| steps(&d.effects).is_empty()));
        let raised: Vec<(usize, String)> = turns
            .iter()
            .enumerate()
            .flat_map(|(n, d)| incidents(&d.effects).into_iter().map(move |i| (n, i.1)))
            .collect();
        assert_eq!(
            raised,
            [(
                (GRACE_MS / BACKSTOP_MS) as usize,
                "reconciler row main-health: the landing ref fails main-health:1"
                    .to_string()
            )]
        );
    }

    #[test_id(turzblb)]
    #[test]
    fn a_reading_that_fails_between_two_red_ones_does_not_restart_the_red_fences_grace() {
        let red = answered(wire::MAIN_HEALTH_READ, &seen(&[red()]));
        let first = looked(&Decide, &limits(), 0, &Carry::default(), &red);
        let failing = failed(wire::MAIN_HEALTH_READ, "source-reconciler exited");
        let between = looked(&Decide, &limits(), BACKSTOP_MS, &first.carry, &failing);
        let again = looked(&Decide, &limits(), GRACE_MS, &between.carry, &red);
        assert_eq!(
            incidents(&again.effects),
            [(
                "reconciler:main-health".to_string(),
                "reconciler row main-health: the landing ref fails main-health:0"
                    .to_string()
            )]
        );
    }

    #[test_id(t7y629q)]
    #[test]
    fn a_red_fence_short_of_the_grace_is_not_handed_on() {
        let answer = answered(wire::MAIN_HEALTH_READ, &seen(&[red()]));
        let turns = standing(&Decide, &limits(), BACKSTOP_MS, GRACE_MS - 1, &answer);
        assert!(turns.iter().all(|d| incidents(&d.effects).is_empty()));
        assert_eq!(turns.last().unwrap().carry.keep.first_seen_ms, Some(0));
    }

    #[test_id(tcowpfg)]
    #[test]
    fn fences_that_pass_or_await_an_activation_are_no_gap() {
        let s = seen(&[
            Verdict::Passes,
            Verdict::Deliberate("pending activation".into()),
        ]);
        let d = looked(
            &Decide,
            &limits(),
            0,
            &Carry::default(),
            &answered(wire::MAIN_HEALTH_READ, &s),
        );
        assert!(d.effects.is_empty());
        assert_eq!(d.carry.keep, Default::default());
    }

    #[test_id(t1429ii)]
    #[test]
    fn nothing_is_measured_while_the_world_is_halted() {
        let mut s = seen(&[red()]);
        s.held = Some("reconciler: skipped — world is halted".into());
        let d = looked(
            &Decide,
            &limits(),
            0,
            &Carry::default(),
            &answered(wire::MAIN_HEALTH_READ, &s),
        );
        assert_eq!(d.carry.keep, Default::default());
    }

    #[test_id(td2hr0h)]
    #[test]
    fn the_config_is_the_limits_every_row_reads() {
        assert_eq!(Decide::configure(&values(&[])), Ok(limits()));
    }
}
