//! THROTTLE CHECK: the queue's admission gate. Depth at the threshold with landings draining sets the
//! stamp; depth at the threshold with none is a queue fault and is not throttled; depth below the
//! release line takes the stamp off. The rows and the last landing are the store's facts; the branches
//! and the stamp arrive as the source's reading of the rows it is asked about. It raises no alarm.

use crate::sentinel_wire::{
    depth, heard, last_landed, read, Certified, Heard, QueueAsk, QueueSeen, Throttle, EVERY_MS,
    QUEUE_READ,
};
use decider::{Ask, Decider, Decision, Effect, Facts, Input, Values};

pub use crate::sentinel_wire::certified;

pub const NAME: &str = "throttle-check";
const DEPTH_AT: &str = "SPIRA_QUEUE_THROTTLE_DEPTH_AT";
const RELEASE_AT: &str = "SPIRA_QUEUE_THROTTLE_RELEASE_AT";
const STALL_MINS: &str = "SPIRA_QUEUE_THROTTLE_STALL_MINS";
const OVERRIDE: &str = "SPIRA_QUEUE_THROTTLE_OVERRIDE";
const CERTIFIED: &str = "certified";
const LANDED: &str = "landed";
/// How far back the newest landing is looked for: ten years.
const LANDED_WINDOW_SECS: &str = "315360000";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub depth_at: i64,
    pub release_at: i64,
    pub stall_mins: i64,
    pub override_off: bool,
}

#[derive(Clone, Debug)]
pub struct Decide {
    asks: Vec<Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        Decide {
            asks: vec![
                Ask::read(
                    CERTIFIED,
                    ["list", "--state", "CERTIFIED"]
                        .map(decider::Arg::text)
                        .to_vec(),
                ),
                Ask::read(
                    LANDED,
                    [
                        "audits",
                        "--newest",
                        "--to-state",
                        "LANDED",
                        "--window",
                        LANDED_WINDOW_SECS,
                    ]
                    .map(decider::Arg::text)
                    .to_vec(),
                ),
            ],
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Primary {
    /// At the threshold with landings draining.
    HighDepthDrainOk {
        already_throttled: bool,
    },
    /// At the threshold with none: a queue fault.
    HighDepthDrainZero,
    /// Throttled, and the depth has fallen below the release line.
    Lift,
    NoAction {
        throttled: bool,
    },
}

/// The verdict over the gathered numbers.
pub fn judge(depth: i64, since_land: Option<i64>, throttled: bool, cfg: &Config) -> Primary {
    let drain_ok = since_land.is_some_and(|m| m < cfg.stall_mins);
    if depth >= cfg.depth_at {
        if drain_ok {
            Primary::HighDepthDrainOk {
                already_throttled: throttled,
            }
        } else {
            Primary::HighDepthDrainZero
        }
    } else if throttled && depth < cfg.release_at {
        Primary::Lift
    } else {
        Primary::NoAction { throttled }
    }
}

/// The stamp change the check makes for the rows and the last landing it was given, over what the
/// source saw.
fn act(
    cfg: &Config,
    rows: &[Certified],
    landed: Option<i64>,
    seen: &QueueSeen,
    now_s: i64,
) -> Option<Throttle> {
    if cfg.override_off {
        return seen.stamped.then_some(Throttle::Lift);
    }
    let depth = depth(rows, &seen.rows);
    let since_land = landed.map(|at| (now_s - at) / 60);
    match judge(depth, since_land, seen.stamped, cfg) {
        Primary::HighDepthDrainOk {
            already_throttled: false,
        } => Some(Throttle::Engage {
            since: crate::sentinel_wire::iso_utc(now_s),
            depth,
            since_land_m: since_land.unwrap_or(0),
        }),
        Primary::Lift => Some(Throttle::Lift),
        _ => None,
    }
}

fn rows_of(facts: &Facts) -> Result<Vec<Certified>, String> {
    certified(facts.read(CERTIFIED)?)
}

impl Decider for Decide {
    type State = ();
    type Config = Config;
    const TOPICS: &'static [&'static str] = &["ref/#"];

    fn min_gap_ms(_: &Config) -> u64 {
        EVERY_MS
    }

    fn configure(values: &Values) -> Result<Config, String> {
        let number = |key: &str| {
            let raw = values.get(key)?;
            raw.trim()
                .parse::<i64>()
                .map_err(|e| format!("{key} must be a number, got {raw:?}: {e}"))
        };
        Ok(Config {
            depth_at: number(DEPTH_AT)?,
            release_at: number(RELEASE_AT)?,
            stall_mins: number(STALL_MINS)?,
            override_off: values.get(OVERRIDE)? == "off",
        })
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, (), Config>) -> Decision<()> {
        let mut decision = Decision {
            effects: vec![],
            carry: (),
            next_wake_ms: None,
        };
        match heard(input.event, QUEUE_READ) {
            Heard::Wake => {
                let rows = match input.facts {
                    Ok(facts) => rows_of(facts).ok(),
                    Err(_) => None,
                };
                let rows = match (rows, input.config.override_off) {
                    (Some(rows), _) => rows,
                    (None, true) => vec![],
                    (None, false) => return decision,
                };
                decision.effects = vec![read(QUEUE_READ, &QueueAsk { rows })];
            }
            Heard::Read { body: Ok(body), .. } => {
                let (Ok(facts), Ok(seen)) = (input.facts, serde_json::from_str::<QueueSeen>(body))
                else {
                    return decision;
                };
                let rows = rows_of(facts).unwrap_or_default();
                let landed = facts.read(LANDED).ok().and_then(last_landed);
                if rows_of(facts).is_err() && !input.config.override_off {
                    return decision;
                }
                decision.effects = act(
                    input.config,
                    &rows,
                    landed,
                    &seen,
                    (input.now_ms / 1000) as i64,
                )
                .map(|t| t.effect(input.now_ms))
                .into_iter()
                .collect::<Vec<Effect>>();
            }
            Heard::Read { body: Err(_), .. } | Heard::Other => {}
        }
        decision
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sentinel_wire::{Branch, ACT_DEADLINE_MS, THROTTLE};
    use decider::{Asked, Event, Outcome};

    const NOW_S: i64 = 1_000_000;

    fn cfg() -> Config {
        Config {
            depth_at: 16,
            release_at: 8,
            stall_mins: 50,
            override_off: false,
        }
    }

    fn certified_list(n: usize) -> String {
        let rows: Vec<String> = (0..n)
            .map(|i| format!(r#"{{"bead_id":"sp-{i}","tip":"t{i}","since":1}}"#))
            .collect();
        format!("[{}]", rows.join(","))
    }

    fn facts(n: usize, landed_mins_ago: Option<i64>) -> Facts {
        let mut f = Facts::default();
        f.reads.insert(CERTIFIED.into(), certified_list(n));
        f.reads.insert(
            LANDED.into(),
            landed_mins_ago.map_or_else(
                || "{}".to_string(),
                |m| format!(r#"{{"lc_key":"sp-x","newest_at":{}}}"#, NOW_S - m * 60),
            ),
        );
        f
    }

    fn seen(n: usize, stamped: bool) -> QueueSeen {
        QueueSeen {
            rows: (0..n)
                .map(|i| Branch {
                    id: format!("sp-{i}"),
                    branch: true,
                    landed: Some(false),
                })
                .collect(),
            stamped,
        }
    }

    fn answered(body: &QueueSeen) -> Event {
        Event::Answered {
            asked: Asked {
                name: QUEUE_READ.into(),
                input: String::new(),
            },
            outcome: Outcome::Succeeded(serde_json::to_string(body).unwrap()),
        }
    }

    fn turn(config: &Config, facts: &Facts, event: &Event) -> Decision<()> {
        Decide::default().decide(&Input {
            event,
            now_ms: NOW_S as u64 * 1000,
            facts: Ok(facts),
            delivered: &[],
            carried: &(),
            config,
        })
    }

    fn requests(d: &Decision<()>) -> Vec<(String, serde_json::Value)> {
        d.effects
            .iter()
            .filter_map(|e| match e {
                Effect::Request(r) => {
                    Some((r.name.clone(), serde_json::from_str(&r.input).unwrap()))
                }
                _ => None,
            })
            .collect()
    }

    fn throttles(d: &Decision<()>) -> Vec<serde_json::Value> {
        requests(d)
            .into_iter()
            .filter(|(n, _)| n == THROTTLE)
            .map(|(_, v)| v)
            .collect()
    }

    #[test_id(twrmfan)]
    #[test]
    fn a_wake_asks_the_source_about_the_certified_rows_it_was_given_and_wakes_again() {
        let d = turn(&cfg(), &facts(3, Some(1)), &Event::Woke);
        let [Effect::Probe(p)] = &d.effects[..] else {
            panic!("{:?}", d.effects)
        };
        let asked: QueueAsk = serde_json::from_str(&p.input).unwrap();
        assert_eq!(
            (p.name.as_str(), asked.rows.len()),
            (QUEUE_READ, 3)
        );
        assert_eq!(d.next_wake_ms, None);
    }

    #[test_id(tglf9hh)]
    #[test]
    fn depth_at_the_threshold_with_landings_draining_sets_the_stamp_and_raises_nothing() {
        let d = turn(
            &cfg(),
            &facts(16, Some(10)),
            &answered(&seen(16, false)),
        );
        assert_eq!(
            throttles(&d),
            [
                serde_json::json!({"engage": {"since": crate::sentinel_wire::iso_utc(NOW_S), "depth": 16, "since_land_m": 10}})
            ]
        );
        let [Effect::Request(stamp)] = &d.effects[..] else {
            panic!("{:?}", d.effects)
        };
        assert_eq!(stamp.deadline_ms, ACT_DEADLINE_MS);
    }

    #[test_id(t11ko8d)]
    #[test]
    fn depth_one_below_the_threshold_sets_nothing() {
        let d = turn(
            &cfg(),
            &facts(15, Some(10)),
            &answered(&seen(15, false)),
        );
        assert!(d.effects.is_empty(), "{:?}", d.effects);
    }

    #[test_id(tc2oaim)]
    #[test]
    fn a_throttle_already_set_is_not_set_again() {
        let d = turn(&cfg(), &facts(16, Some(10)), &answered(&seen(16, true)));
        assert!(d.effects.is_empty(), "{:?}", d.effects);
    }

    #[test_id(tvb8sjj)]
    #[test]
    fn depth_at_the_threshold_with_no_landing_for_the_stall_window_is_not_throttled() {
        for landed in [Some(50), None] {
            let d = turn(&cfg(), &facts(16, landed), &answered(&seen(16, false)));
            assert!(throttles(&d).is_empty(), "{landed:?}");
        }
        let d = turn(
            &cfg(),
            &facts(16, Some(49)),
            &answered(&seen(16, false)),
        );
        assert_eq!(throttles(&d).len(), 1);
    }

    #[test_id(t33zd04)]
    #[test]
    fn a_fault_while_the_stamp_is_set_changes_nothing() {
        let d = turn(&cfg(), &facts(16, None), &answered(&seen(16, true)));
        assert!(d.effects.is_empty(), "{:?}", d.effects);
    }

    #[test_id(tr9mofg)]
    #[test]
    fn the_stamp_comes_off_below_the_release_line_and_stays_at_the_line() {
        let d = turn(
            &cfg(),
            &facts(7, Some(1)),
            &answered(&seen(7, true)),
        );
        assert_eq!(throttles(&d), [serde_json::json!("lift")]);
        assert_eq!(d.effects.len(), 1);
        let held = turn(&cfg(), &facts(8, Some(1)), &answered(&seen(8, true)));
        assert!(held.effects.is_empty(), "{:?}", held.effects);
    }

    #[test_id(te2e3oz)]
    #[test]
    fn a_row_whose_branch_is_gone_or_whose_tip_landed_does_not_count_toward_the_depth() {
        let mut gone = seen(16, false);
        gone.rows[0].branch = false;
        gone.rows[1].landed = Some(true);
        let d = turn(&cfg(), &facts(16, Some(10)), &answered(&gone));
        assert!(d.effects.is_empty(), "{:?}", d.effects);
    }

    #[test_id(t6xzn0v)]
    #[test]
    fn the_override_takes_the_stamp_off() {
        let off = Config {
            override_off: true,
            ..cfg()
        };
        let d = turn(&off, &facts(20, Some(1)), &answered(&seen(20, true)));
        assert_eq!(throttles(&d), [serde_json::json!("lift")]);
        assert_eq!(d.effects.len(), 1);
        let none = turn(&off, &facts(20, Some(1)), &answered(&seen(20, false)));
        assert!(none.effects.is_empty());
    }

    #[test_id(tepautk)]
    #[test]
    fn a_source_reported_down_raises_nothing_and_changes_nothing() {
        for outcome in [
            Outcome::Failed("source-disk exited: exit status: 3".into()),
            Outcome::TimedOut {
                lost_at_restart: false,
            },
        ] {
            let event = Event::Answered {
                asked: Asked {
                    name: QUEUE_READ.into(),
                    input: String::new(),
                },
                outcome,
            };
            let d = turn(&cfg(), &facts(16, Some(10)), &event);
            assert!(d.effects.is_empty(), "{:?}", d.effects);
        }
    }

    #[test_id(t614jfn)]
    #[test]
    fn facts_the_store_could_not_give_raise_nothing_and_a_wake_asks_nothing() {
        let down = Decide::default().decide(&Input {
            event: &answered(&seen(16, false)),
            now_ms: 0,
            facts: Err("the store is down"),
            delivered: &[],
            carried: &(),
            config: &cfg(),
        });
        assert!(down.effects.is_empty());
        let woke = Decide::default().decide(&Input {
            event: &Event::Woke,
            now_ms: 0,
            facts: Err("the store is down"),
            delivered: &[],
            carried: &(),
            config: &cfg(),
        });
        assert!(woke.effects.is_empty());
        assert_eq!(woke.next_wake_ms, None);
    }

    #[test_id(tcrewlg)]
    #[test]
    fn the_declared_keys_are_read_as_numbers_and_the_override_as_off() {
        let values = |over: &str, depth: &str| {
            Values::of([
                (DEPTH_AT, depth),
                (RELEASE_AT, "8"),
                (STALL_MINS, "50"),
                (OVERRIDE, over),
            ])
        };
        assert_eq!(
            Decide::configure(&values("off", "16")).unwrap(),
            Config {
                override_off: true,
                ..cfg()
            }
        );
        assert!(!Decide::configure(&values("", "16")).unwrap().override_off);
        assert!(Decide::configure(&values("", "x"))
            .unwrap_err()
            .contains(DEPTH_AT));
        assert!(Decide::configure(&Values::of([])).is_err());
    }
}
