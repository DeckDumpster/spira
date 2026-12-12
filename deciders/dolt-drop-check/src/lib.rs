//! DOLT DROP CHECK: the per-minute rate of Dolt "client connection went away" and "connection was
//! closed" warnings. A burst stands while a minute among the last `window` minutes of the clock holds
//! `per_min` warnings. A warning stamped while the release component records an activation restarting
//! units is the restart's, and is not counted. The log's drops arrive as the source's reading.

use std::collections::BTreeMap;

use crate::sentinel_wire::{heard, read, Alarm, DoltSeen, Drop, Heard, DOLT_LOG_READ, EVERY_MS};
use decider::{Ask, Decider, Decision, Effect, Input, Values};

pub const NAME: &str = "dolt-drop-check";
const REFERENCE: &str = "incident:dolt-client-drop-burst";

#[derive(Clone, Copy, Debug, Default)]
pub struct Decide;

/// The warnings among `drops` that `keep` says are counted, by minute.
fn counted(drops: &[Drop], keep: impl Fn(i64) -> bool) -> BTreeMap<String, usize> {
    let mut by = BTreeMap::new();
    for d in drops.iter().filter(|d| keep(d.at)) {
        *by.entry(d.minute.clone()).or_insert(0) += 1;
    }
    by
}

/// The peak (minute, count) among the newest `window` minute buckets.
fn peak(by: &BTreeMap<String, usize>, window: usize) -> Option<(String, usize)> {
    by.iter()
        .rev()
        .take(window)
        .max_by_key(|(_, c)| **c)
        .map(|(m, c)| (m.clone(), *c))
}

/// The burst that stands at `now_s`, as its peak minute and count.
fn burst(seen: &DoltSeen, now_s: i64) -> Option<(String, usize)> {
    let (window, threshold) = (seen.window_mins.max(1), seen.per_min.max(1));
    let since = now_s - window as i64 * 60;
    let recent = |t: i64| t > since && t <= now_s;
    let loud =
        |by: &BTreeMap<String, usize>| peak(by, window + 1).is_some_and(|(_, n)| n >= threshold);
    let mut by = counted(&seen.drops, recent);
    if loud(&by) {
        if let Ok(spans) = &seen.spans {
            by = counted(&seen.drops, |t| {
                recent(t)
                    && !spans
                        .iter()
                        .any(|&(from, to)| t >= from as i64 && to.is_none_or(|to| t <= to as i64))
            });
        }
    }
    peak(&by, window + 1).filter(|&(_, n)| n >= threshold)
}

fn pass(seen: &DoltSeen, now_s: i64, now_ms: u64) -> Vec<Effect> {
    if !seen.present {
        return vec![];
    }
    match burst(seen, now_s) {
        None if seen.noted.iter().any(|r| r == REFERENCE) => vec![Alarm::Clear {
            references: vec![REFERENCE.into()],
        }
        .effect(now_ms)],
        None => vec![],
        Some((minute, n)) => {
            let (window, threshold) = (seen.window_mins.max(1), seen.per_min.max(1));
            let body = format!("Dolt is dropping client connections.\n\npeak: {n} warnings/min at {minute}\nthreshold: {threshold}/min over the last {window} minute(s)\n\nSee sop-dolt-client-drop-bursts; correlate with load.\n");
            vec![Alarm::raise(
                "DOLT CLIENT-DROP BURST",
                &body,
                2,
                REFERENCE,
                "dolt-client-drop",
            )
            .if_due()
            .effect(now_ms)]
        }
    }
}

impl Decider for Decide {
    type State = ();
    type Config = ();

    fn min_gap_ms(_: &()) -> u64 {
        EVERY_MS
    }

    fn period_ms(_: &()) -> u64 {
        EVERY_MS
    }

    fn configure(_: &Values) -> Result<(), String> {
        Ok(())
    }

    fn declares(&self) -> &[Ask] {
        &[]
    }

    fn decide(&self, input: &Input<'_, (), ()>) -> Decision<()> {
        let mut decision = Decision {
            effects: vec![],
            carry: (),
            next_wake_ms: None,
        };
        match heard(input.event, DOLT_LOG_READ) {
            Heard::Wake => {
                decision.next_wake_ms = Some(input.now_ms + EVERY_MS);
                decision.effects = vec![read(DOLT_LOG_READ, &())];
            }
            Heard::Read { body: Ok(body), .. } => {
                if let Ok(seen) = serde_json::from_str::<DoltSeen>(body) {
                    decision.effects = pass(&seen, (input.now_ms / 1000) as i64, input.now_ms);
                }
            }
            Heard::Read { body: Err(_), .. } | Heard::Other => {}
        }
        decision
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sentinel_wire::ALARM;
    use decider::{Asked, Event, Outcome};

    /// Ten minutes past a minute's start, so the window's edges sit inside a bucket.
    const NOW_S: i64 = 600_000;

    fn drops(per_minute: &[(i64, usize)]) -> Vec<Drop> {
        per_minute
            .iter()
            .flat_map(|&(minutes_ago, n)| {
                (0..n).map(move |i| Drop {
                    at: NOW_S - minutes_ago * 60 - i as i64,
                    minute: format!("m-{:04}", 1000 - minutes_ago),
                })
            })
            .collect()
    }

    fn seen(drops: Vec<Drop>, noted: &[&str]) -> DoltSeen {
        DoltSeen {
            present: true,
            drops,
            spans: Ok(vec![]),
            window_mins: 5,
            per_min: 30,
            noted: noted.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn turn(event: &Event) -> Decision<()> {
        Decide.decide(&Input {
            event,
            now_ms: NOW_S as u64 * 1000,
            facts: Ok(&decider::Facts::default()),
            delivered: &[],
            carried: &(),
            config: &(),
        })
    }

    fn answered(seen: &DoltSeen) -> Event {
        Event::Answered {
            asked: Asked {
                name: DOLT_LOG_READ.into(),
                input: "null".into(),
            },
            outcome: Outcome::Succeeded(serde_json::to_string(seen).unwrap()),
        }
    }

    fn alarms(d: &Decision<()>) -> Vec<serde_json::Value> {
        d.effects
            .iter()
            .filter_map(|e| match e {
                Effect::Request(r) if r.name == ALARM => serde_json::from_str(&r.input).ok(),
                _ => None,
            })
            .collect()
    }

    #[test_id(tz7q4ym)]
    #[test]
    fn a_wake_asks_the_source_and_wakes_again() {
        let d = turn(&Event::Woke);
        let [Effect::Probe(p)] = &d.effects[..] else {
            panic!("{:?}", d.effects)
        };
        assert_eq!(p.name, DOLT_LOG_READ);
        assert_eq!(d.next_wake_ms, Some(NOW_S as u64 * 1000 + EVERY_MS));
    }

    #[test_id(t1i4fyu)]
    #[test]
    fn a_minute_at_the_threshold_files_one_incident_if_due_and_one_warning_under_it_none() {
        let at = turn(&answered(&seen(drops(&[(1, 30)]), &[])));
        let [raised] = &alarms(&at)[..] else {
            panic!("{:?}", at.effects)
        };
        let raise = &raised["raise"];
        assert_eq!(raise["reference"], REFERENCE);
        assert_eq!(raise["priority"], 2);
        assert_eq!(raise["if_due"], true);
        let body = raise["body"].as_str().unwrap();
        assert!(body.contains("peak: 30 warnings/min at m-0999"), "{body}");
        assert!(
            body.contains("threshold: 30/min over the last 5 minute(s)"),
            "{body}"
        );
        let under = turn(&answered(&seen(drops(&[(1, 29)]), &[])));
        assert!(under.effects.is_empty(), "{:?}", under.effects);
    }

    #[test_id(t9da7g9)]
    #[test]
    fn warnings_spread_over_the_window_are_not_a_burst_and_ones_older_than_it_are_not_counted() {
        let spread = turn(&answered(&seen(drops(&[(0, 20), (1, 20), (2, 20)]), &[])));
        assert!(spread.effects.is_empty());
        let old = turn(&answered(&seen(drops(&[(6, 90)]), &[])));
        assert!(old.effects.is_empty(), "{:?}", old.effects);
    }

    #[test_id(t2are5r)]
    #[test]
    fn warnings_stamped_inside_a_release_activation_are_not_counted() {
        let mut inside = seen(drops(&[(1, 40)]), &[]);
        inside.spans = Ok(vec![((NOW_S - 120) as u64, None)]);
        let d = turn(&answered(&inside));
        assert!(d.effects.is_empty(), "{:?}", d.effects);
        let mut ended = seen(drops(&[(1, 40)]), &[]);
        ended.spans = Ok(vec![((NOW_S - 300) as u64, Some((NOW_S - 200) as u64))]);
        assert_eq!(alarms(&turn(&answered(&ended))).len(), 1);
        let mut unknown = seen(drops(&[(1, 40)]), &[]);
        unknown.spans = Err("the release record is unreadable".into());
        assert_eq!(alarms(&turn(&answered(&unknown))).len(), 1);
    }

    #[test_id(tai0oub)]
    #[test]
    fn a_burst_that_ended_clears_the_incident_it_held_and_one_never_held_clears_nothing() {
        let held = turn(&answered(&seen(vec![], &[REFERENCE])));
        assert_eq!(
            alarms(&held),
            [serde_json::json!({"clear": {"references": [REFERENCE]}})]
        );
        assert!(turn(&answered(&seen(vec![], &[]))).effects.is_empty());
    }

    #[test_id(tkv6grf)]
    #[test]
    fn no_dolt_log_decides_nothing_and_clears_nothing() {
        let mut absent = seen(vec![], &[REFERENCE]);
        absent.present = false;
        assert!(turn(&answered(&absent)).effects.is_empty());
    }

    #[test_id(tfkg8nx)]
    #[test]
    fn a_source_reported_down_raises_and_clears_nothing() {
        for outcome in [
            Outcome::Failed("source-disk exited: exit status: 3".into()),
            Outcome::TimedOut {
                lost_at_restart: true,
            },
        ] {
            let event = Event::Answered {
                asked: Asked {
                    name: DOLT_LOG_READ.into(),
                    input: "null".into(),
                },
                outcome,
            };
            assert!(turn(&event).effects.is_empty());
        }
    }
}
