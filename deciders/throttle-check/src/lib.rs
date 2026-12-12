//! THROTTLE CHECK: the queue's admission gate. Depth at the threshold with landings draining sets the
//! stamp; depth at the threshold with none is a queue fault, filed and not throttled; depth below the
//! release line takes the stamp off. The rows and the last landing are the store's facts; the branches
//! and the stamp arrive as the source's reading of the rows it is asked about.

use crate::sentinel_wire::{
    depth, heard, last_landed, read, Alarm, Certified, Heard, QueueAsk, QueueSeen, Throttle,
    EVERY_MS, QUEUE_READ,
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
const REFERENCE: &str = "incident:queue-throttle-";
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

/// When the drain since the last landing turns into a stall.
fn stall_ends_ms(landed: Option<i64>, stall_mins: i64, now_ms: u64) -> Option<u64> {
    let at = u64::try_from((landed? + stall_mins * 60).saturating_mul(1000)).ok()?;
    (at > now_ms).then_some(at)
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

fn disp(v: Option<i64>) -> String {
    v.map_or_else(|| "?".into(), |n| n.to_string())
}

/// The alarms this check holds among `noted` whose name is one of `names`.
fn ended(noted: &[String], names: &[&str]) -> Option<Alarm> {
    let references: Vec<String> = noted
        .iter()
        .filter(|r| {
            r.strip_prefix(REFERENCE)
                .is_some_and(|n| names.contains(&n))
        })
        .cloned()
        .collect();
    (!references.is_empty()).then_some(Alarm::Clear { references })
}

enum Act {
    Alarm(Alarm),
    Throttle(Throttle),
}

fn engaged(depth: i64, since_land_m: i64, cfg: &Config) -> Alarm {
    let body = format!(
        "Queue admission throttled: CERTIFIED depth {depth} (threshold: {} branches), last landing {since_land_m}m ago.\n\nBuilders are held; Ops, groomer, and other lanes continue.\n\nEngages when depth >= {} AND drain active (< {}m since landing).\nLifts when depth < {}.\nOverride: SPIRA_QUEUE_THROTTLE_OVERRIDE=off in the config file\n",
        cfg.depth_at, cfg.depth_at, cfg.stall_mins, cfg.release_at
    );
    Alarm::raise(
        &format!("QUEUE THROTTLED: depth {depth}, drain {since_land_m}m since landing"),
        &body,
        2,
        "incident:queue-throttle-engaged",
        "throttle-engaged",
    )
}

fn stalled(depth: i64, since_land: Option<i64>, cfg: &Config) -> Alarm {
    let body = format!(
        "Queue depth {depth} above throttle threshold ({}) but drain has been zero for {}m (stall threshold: {}m).\n\nThis is a QUEUE FAULT, not a capacity condition. Throttling builders delays repairs.\nInvestigate: landing loop, batch CI, gate status.\n",
        cfg.depth_at,
        disp(since_land),
        cfg.stall_mins
    );
    Alarm::raise(
        &format!(
            "QUEUE: deep+stalled (depth {depth}, no landings for {}m)",
            disp(since_land)
        ),
        &body,
        1,
        "incident:queue-throttle-stall",
        "throttle-stall",
    )
}

fn lifted(depth: i64, cfg: &Config) -> Alarm {
    let body = format!(
        "Queue throttle lifted: CERTIFIED depth now {depth} (below release threshold {}).\n\nBuilder admission is no longer throttled.\n",
        cfg.release_at
    );
    Alarm::raise(
        &format!("QUEUE THROTTLE LIFTED: depth {depth}"),
        &body,
        2,
        "incident:queue-throttle-lifted",
        "throttle-lifted",
    )
}

/// What the check does for the rows and the last landing it was given, over what the source saw.
fn acts(
    cfg: &Config,
    rows: &[Certified],
    landed: Option<i64>,
    seen: &QueueSeen,
    now_s: i64,
) -> Vec<Act> {
    if cfg.override_off {
        let mut out = vec![];
        if seen.stamped {
            out.push(Act::Throttle(Throttle::Lift));
        }
        out.extend(ended(&seen.noted, &["engaged", "stall", "lifted"]).map(Act::Alarm));
        return out;
    }
    let depth = depth(rows, &seen.rows);
    let since_land = landed.map(|at| (now_s - at) / 60);
    let verdict = judge(depth, since_land, seen.stamped, cfg);
    let names: &[&str] = match verdict {
        Primary::HighDepthDrainOk { .. } => &["stall", "lifted"],
        Primary::HighDepthDrainZero => &[],
        Primary::Lift => &["engaged", "stall"],
        Primary::NoAction { throttled: true } => &["stall"],
        Primary::NoAction { throttled: false } => &["engaged", "stall", "lifted"],
    };
    let mut out: Vec<Act> = ended(&seen.noted, names)
        .map(Act::Alarm)
        .into_iter()
        .collect();
    match verdict {
        Primary::HighDepthDrainOk {
            already_throttled: false,
        } => {
            let since_land_m = since_land.unwrap_or(0);
            out.push(Act::Throttle(Throttle::Engage {
                since: crate::sentinel_wire::iso_utc(now_s),
                depth,
                since_land_m,
            }));
            out.push(Act::Alarm(engaged(depth, since_land_m, cfg)));
        }
        Primary::HighDepthDrainZero if !seen.stamped => {
            out.push(Act::Alarm(stalled(depth, since_land, cfg)));
        }
        Primary::Lift => {
            out.push(Act::Throttle(Throttle::Lift));
            out.push(Act::Alarm(lifted(depth, cfg)));
        }
        _ => {}
    }
    out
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
                decision.effects = vec![read(QUEUE_READ, &QueueAsk { rows, locks: false })];
            }
            Heard::Read { body: Ok(body), .. } => {
                let (Ok(facts), Ok(seen)) = (input.facts, serde_json::from_str::<QueueSeen>(body))
                else {
                    return decision;
                };
                let rows = rows_of(facts).unwrap_or_default();
                let landed = facts.read(LANDED).ok().and_then(last_landed);
                decision.next_wake_ms =
                    stall_ends_ms(landed, input.config.stall_mins, input.now_ms);
                if rows_of(facts).is_err() && !input.config.override_off {
                    return decision;
                }
                decision.effects = acts(
                    input.config,
                    &rows,
                    landed,
                    &seen,
                    (input.now_ms / 1000) as i64,
                )
                .into_iter()
                .map(|a| match a {
                    Act::Alarm(a) => a.effect(input.now_ms),
                    Act::Throttle(t) => t.effect(input.now_ms),
                })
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
    use crate::sentinel_wire::{Branch, ACT_DEADLINE_MS, ALARM, THROTTLE};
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

    fn seen(n: usize, stamped: bool, noted: &[&str]) -> QueueSeen {
        QueueSeen {
            rows: (0..n)
                .map(|i| Branch {
                    id: format!("sp-{i}"),
                    branch: true,
                    landed: Some(false),
                })
                .collect(),
            stamped,
            noted: noted.iter().map(|s| s.to_string()).collect(),
            ..QueueSeen::default()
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

    fn references(d: &Decision<()>) -> Vec<String> {
        requests(d)
            .iter()
            .filter(|(n, _)| n == ALARM)
            .filter_map(|(_, v)| v["raise"]["reference"].as_str().map(String::from))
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
            (p.name.as_str(), asked.rows.len(), asked.locks),
            (QUEUE_READ, 3, false)
        );
        assert_eq!(d.next_wake_ms, None);
    }

    #[test_id(tglf9hh)]
    #[test]
    fn depth_at_the_threshold_with_landings_draining_sets_the_stamp_and_files_one_incident() {
        let d = turn(
            &cfg(),
            &facts(16, Some(10)),
            &answered(&seen(16, false, &[])),
        );
        assert_eq!(references(&d), ["incident:queue-throttle-engaged"]);
        let stamps = throttles(&d);
        assert_eq!(
            stamps,
            [
                serde_json::json!({"engage": {"since": crate::sentinel_wire::iso_utc(NOW_S), "depth": 16, "since_land_m": 10}})
            ]
        );
        let [_, Effect::Request(alarm)] = &d.effects[..] else {
            panic!("{:?}", d.effects)
        };
        assert_eq!(alarm.deadline_ms, ACT_DEADLINE_MS);
    }

    #[test_id(t11ko8d)]
    #[test]
    fn depth_one_below_the_threshold_sets_nothing_and_files_nothing() {
        let d = turn(
            &cfg(),
            &facts(15, Some(10)),
            &answered(&seen(15, false, &[])),
        );
        assert!(d.effects.is_empty(), "{:?}", d.effects);
    }

    #[test_id(tc2oaim)]
    #[test]
    fn a_throttle_already_set_is_not_set_again_and_an_old_stall_incident_is_cleared() {
        let noted = seen(
            16,
            true,
            &["incident:queue-throttle-stall", "incident:other"],
        );
        let d = turn(&cfg(), &facts(16, Some(10)), &answered(&noted));
        assert!(throttles(&d).is_empty());
        let clears: Vec<_> = requests(&d)
            .into_iter()
            .map(|(_, v)| v["clear"]["references"].clone())
            .collect();
        assert_eq!(
            clears,
            [serde_json::json!(["incident:queue-throttle-stall"])]
        );
    }

    #[test_id(tvb8sjj)]
    #[test]
    fn depth_at_the_threshold_with_no_landing_for_the_stall_window_is_a_fault_filed_and_not_throttled(
    ) {
        for landed in [Some(50), None] {
            let d = turn(&cfg(), &facts(16, landed), &answered(&seen(16, false, &[])));
            assert_eq!(
                references(&d),
                ["incident:queue-throttle-stall"],
                "{landed:?}"
            );
            assert!(throttles(&d).is_empty());
        }
        let d = turn(
            &cfg(),
            &facts(16, Some(49)),
            &answered(&seen(16, false, &[])),
        );
        assert_eq!(references(&d), ["incident:queue-throttle-engaged"]);
    }

    #[test_id(t33zd04)]
    #[test]
    fn a_fault_while_the_stamp_is_set_files_nothing() {
        let d = turn(&cfg(), &facts(16, None), &answered(&seen(16, true, &[])));
        assert!(d.effects.is_empty(), "{:?}", d.effects);
    }

    #[test_id(tr9mofg)]
    #[test]
    fn the_stamp_comes_off_below_the_release_line_with_a_lifted_incident_and_stays_at_the_line() {
        let d = turn(
            &cfg(),
            &facts(7, Some(1)),
            &answered(&seen(7, true, &["incident:queue-throttle-engaged"])),
        );
        assert_eq!(throttles(&d), [serde_json::json!("lift")]);
        assert_eq!(references(&d), ["incident:queue-throttle-lifted"]);
        let held = turn(&cfg(), &facts(8, Some(1)), &answered(&seen(8, true, &[])));
        assert!(held.effects.is_empty(), "{:?}", held.effects);
    }

    #[test_id(t94rjsh)]
    #[test]
    fn a_quiet_queue_ends_the_incidents_it_raised() {
        let noted = seen(
            0,
            false,
            &[
                "incident:queue-throttle-engaged",
                "incident:queue-throttle-lifted",
            ],
        );
        let d = turn(&cfg(), &facts(0, Some(1)), &answered(&noted));
        let [(name, v)] = &requests(&d)[..] else {
            panic!("{:?}", d.effects)
        };
        assert_eq!(name, ALARM);
        assert_eq!(v["clear"]["references"].as_array().unwrap().len(), 2);
    }

    #[test_id(te2e3oz)]
    #[test]
    fn a_row_whose_branch_is_gone_or_whose_tip_landed_does_not_count_toward_the_depth() {
        let mut gone = seen(16, false, &[]);
        gone.rows[0].branch = false;
        gone.rows[1].landed = Some(true);
        let d = turn(&cfg(), &facts(16, Some(10)), &answered(&gone));
        assert!(d.effects.is_empty(), "{:?}", d.effects);
    }

    #[test_id(t6xzn0v)]
    #[test]
    fn the_override_takes_the_stamp_off_and_ends_every_incident_it_held() {
        let off = Config {
            override_off: true,
            ..cfg()
        };
        let noted = seen(20, true, &["incident:queue-throttle-engaged"]);
        let d = turn(&off, &facts(20, Some(1)), &answered(&noted));
        assert_eq!(throttles(&d), [serde_json::json!("lift")]);
        assert!(references(&d).is_empty());
        assert_eq!(requests(&d).len(), 2);
        let none = turn(&off, &facts(20, Some(1)), &answered(&seen(20, false, &[])));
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
            event: &answered(&seen(16, false, &[])),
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
