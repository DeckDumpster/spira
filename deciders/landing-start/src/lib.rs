//! LANDING START: landable work with the landing unit idle, the world running and the release not
//! skewed starts the landing leg. `source-disk` publishes what lies outside the store as
//! [`FACT`]; the lifecycle rows are read through the store.

use decider::{Arg, Ask, Decider, Decision, Effect, Event, Input, Request, Root, Values, Watch};
use serde::{Deserialize, Serialize};

use crate::sentinel_rows::parse_rows;
use crate::sentinel_wire::EVERY_MS;

pub const NAME: &str = "landing-start";
/// The program that publishes [`FACT`].
pub const PROGRAM: &str = "source-disk";
/// What the landing leg and the world around it look like, read by `source-disk`.
pub const FACT: &str = "landing.read";
pub const ROWS: &str = "rows";
pub const START: &str = "sentinel-pass.landing_start";
/// The key the start is requested under: the unit it starts.
pub const UNIT: &str = "spira-landing";
/// The topic that says how the landing unit's last run ended.
pub const LANDING_ENDED: &str = "unit/spira-run-sentinel_2dpass-landing.service/ran";
const DEADLINE_MS: u64 = 10_000;

/// What `source-disk` publishes as [`FACT`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seen {
    /// The landing unit is active or activating.
    pub running: bool,
    /// Seconds since the landing unit's last run ended; none when none is known to have.
    pub age_secs: Option<u64>,
    /// Neither `world.halted` nor `world.draining` stands.
    pub world_running: bool,
    /// How this release differs from the one in force, when it does.
    pub skew: Option<String>,
    /// The last lines of `landing.log`.
    pub log_tail: String,
    /// REWORK items whose red was judged under a deny list no longer in force.
    pub rejudge: Vec<String>,
    /// When the next deny-list row lapses, epoch milliseconds, while a REWORK red could be overturned by it.
    pub deny_expiry_ms: Option<u64>,
}

/// The asks both landing deciders make: the published fact and the live rows.
pub fn asks() -> Vec<Ask> {
    vec![
        Ask::Published { fact: FACT },
        Ask::read(ROWS, ["list", "--live"].map(Arg::text).to_vec()),
    ]
}

/// Whether the landing pass has anything to do. Rows that could not be read count: a leg that finds
/// nothing is cheap, a skipped one is not.
pub fn landable(seen: &Seen, rows: Result<&str, String>) -> bool {
    !seen.rejudge.is_empty()
        || rows.and_then(parse_rows).map_or(true, |rows| {
            rows.iter()
                .any(|r| matches!(r.state.as_str(), "SUBMITTED" | "CERTIFIED" | "IN_DELIVERY"))
        })
}

/// The limits of the leg's start, as pinned.
pub struct Config {
    pub max_secs: u64,
    pub log_cap_mb: u64,
    pub log_keep: u64,
}

/// `SPIRA_LAND_MAXSEC`: seconds, or 0 for a leg with no runtime cap.
fn max_secs(values: &Values) -> Result<u64, String> {
    let raw = values.get("SPIRA_LAND_MAXSEC")?;
    raw.trim()
        .parse()
        .map_err(|_| format!("SPIRA_LAND_MAXSEC must be a whole number of seconds, got {raw:?}"))
}

/// What the start's runner is handed.
#[derive(Serialize)]
struct Start {
    max_secs: u64,
    log_cap_mb: u64,
    log_keep: u64,
}

pub struct Decide {
    asks: Vec<Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        Decide { asks: asks() }
    }
}

impl Decider for Decide {
    type State = ();
    type Config = Config;

    const WATCHES: &'static [Watch] = &[
        Watch::File(Root::Run, "world.halted"),
        Watch::File(Root::Run, "world.draining"),
    ];
    const TOPICS: &'static [&'static str] = &[LANDING_ENDED];

    fn min_gap_ms(_: &Config) -> u64 {
        EVERY_MS
    }

    fn configure(values: &Values) -> Result<Config, String> {
        Ok(Config {
            max_secs: max_secs(values)?,
            log_cap_mb: values.positive("SPIRA_LANDING_LOG_CAP_MB")?,
            log_keep: values.positive("SPIRA_LANDING_LOG_KEEP")?,
        })
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, (), Config>) -> Decision<()> {
        let quiet = |next_wake_ms| Decision {
            effects: vec![],
            carry: (),
            next_wake_ms,
        };
        if !matches!(input.event, Event::Woke) {
            return quiet(None);
        }
        let retry = Some(input.now_ms + EVERY_MS);
        let Ok(facts) = input.facts else {
            return quiet(retry);
        };
        let Ok(seen) = facts.published::<Seen>(FACT) else {
            return quiet(retry);
        };
        let wake = seen.deny_expiry_ms.filter(|t| *t > input.now_ms);
        if seen.running
            || !seen.world_running
            || seen.skew.is_some()
            || !landable(&seen, facts.read(ROWS))
        {
            return quiet(wake);
        }
        let start = Start {
            max_secs: input.config.max_secs,
            log_cap_mb: input.config.log_cap_mb,
            log_keep: input.config.log_keep,
        };
        Decision {
            effects: vec![Effect::Request(Request {
                name: START.into(),
                key: UNIT.into(),
                input: serde_json::to_string(&start).unwrap_or_default(),
                deadline_ms: DEADLINE_MS,
            })],
            carry: (),
            next_wake_ms: wake,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use decider::Facts;

    const NOW_MS: u64 = 1_000_000;

    fn config() -> Config {
        Config {
            max_secs: 4_321,
            log_cap_mb: 7,
            log_keep: 3,
        }
    }

    fn idle() -> Seen {
        Seen {
            world_running: true,
            age_secs: Some(10),
            ..Seen::default()
        }
    }

    const CERTIFIED: &str = r#"[{"bead_id":"sp-a","state":"CERTIFIED"}]"#;
    const NOTHING: &str = r#"[{"bead_id":"sp-a","state":"WORKING"},{"bead_id":"sp-b","state":"LANDED"}]"#;

    fn turn_with(seen: &Seen, rows: &str, config: &Config) -> Decision<()> {
        let facts = Facts {
            reads: [(ROWS.to_string(), rows.to_string())].into(),
            published: [(FACT.to_string(), serde_json::to_string(seen).unwrap())].into(),
            ..Facts::default()
        };
        Decide::default().decide(&Input {
            event: &Event::Woke,
            now_ms: NOW_MS,
            facts: Ok(&facts),
            delivered: &[],
            carried: &(),
            config,
        })
    }

    fn turn(seen: &Seen, rows: &str) -> Decision<()> {
        turn_with(seen, rows, &config())
    }

    fn starts(d: &Decision<()>) -> Vec<serde_json::Value> {
        d.effects
            .iter()
            .filter_map(|e| match e {
                Effect::Request(r) if r.name == START => {
                    assert_eq!(r.key, UNIT);
                    Some(serde_json::from_str(&r.input).unwrap())
                }
                _ => None,
            })
            .collect()
    }

    fn pinned() -> serde_json::Value {
        serde_json::json!({"max_secs": 4_321, "log_cap_mb": 7, "log_keep": 3})
    }

    #[test_id(tii4qkm)]
    #[test]
    fn a_certified_row_with_the_unit_idle_starts_the_leg_with_the_pinned_limits() {
        let d = turn(&idle(), CERTIFIED);
        assert_eq!(starts(&d), [pinned()], "{:?}", d.effects);
        for state in ["SUBMITTED", "IN_DELIVERY"] {
            let rows = format!(r#"[{{"bead_id":"sp-a","state":"{state}"}}]"#);
            assert_eq!(starts(&turn(&idle(), &rows)).len(), 1, "{state}");
        }
    }

    #[test_id(tsa682p)]
    #[test]
    fn rows_that_cannot_be_read_and_a_rejudge_alone_start_the_leg_too() {
        assert_eq!(starts(&turn(&idle(), "not json")), [pinned()]);
        let rejudge = Seen {
            rejudge: vec!["sp-b".into()],
            ..idle()
        };
        assert_eq!(starts(&turn(&rejudge, NOTHING)), [pinned()]);
    }

    #[test_id(tb9kqmu)]
    #[test]
    fn no_leg_starts_while_one_runs_or_the_world_is_halted_or_skewed_or_nothing_is_landable() {
        for seen in [
            Seen {
                running: true,
                ..idle()
            },
            Seen {
                world_running: false,
                ..idle()
            },
            Seen {
                skew: Some("an older release".into()),
                ..idle()
            },
        ] {
            assert!(starts(&turn(&seen, CERTIFIED)).is_empty(), "{seen:?}");
        }
        assert!(starts(&turn(&idle(), NOTHING)).is_empty());
    }

    #[test_id(tfwpbbu)]
    #[test]
    fn a_source_that_is_down_or_unreadable_starts_nothing_and_is_asked_again_a_cadence_on() {
        let down = Decide::default().decide(&Input {
            event: &Event::Woke,
            now_ms: NOW_MS,
            facts: Err("source-disk is down"),
            delivered: &[],
            carried: &(),
            config: &config(),
        });
        assert!(down.effects.is_empty());
        assert_eq!(down.next_wake_ms, Some(NOW_MS + EVERY_MS));
        let facts = Facts {
            reads: [(ROWS.to_string(), CERTIFIED.to_string())].into(),
            published: [(FACT.to_string(), "garbled".to_string())].into(),
            ..Facts::default()
        };
        let garbled = Decide::default().decide(&Input {
            event: &Event::Woke,
            now_ms: NOW_MS,
            facts: Ok(&facts),
            delivered: &[],
            carried: &(),
            config: &config(),
        });
        assert!(garbled.effects.is_empty());
        assert_eq!(garbled.next_wake_ms, Some(NOW_MS + EVERY_MS));
    }

    #[test_id(tmfq1mg)]
    #[test]
    fn the_next_wake_is_the_next_deny_list_expiry_and_none_when_it_has_passed() {
        let seen = |at| Seen {
            deny_expiry_ms: Some(at),
            ..idle()
        };
        assert_eq!(turn(&seen(NOW_MS + 5_000), NOTHING).next_wake_ms, Some(NOW_MS + 5_000));
        assert_eq!(turn(&seen(NOW_MS), NOTHING).next_wake_ms, None);
    }

    #[test_id(tv52dfo)]
    #[test]
    fn a_missing_pinned_limit_is_refused_by_name() {
        let all = [
            ("SPIRA_LAND_MAXSEC", "5400"),
            ("SPIRA_LANDING_LOG_CAP_MB", "32"),
            ("SPIRA_LANDING_LOG_KEEP", "8"),
        ];
        assert!(Decide::configure(&Values::of(all)).is_ok());
        for (i, (key, _)) in all.iter().enumerate() {
            let mut rest = all.to_vec();
            rest.remove(i);
            let why = Decide::configure(&Values::of(rest)).err().expect("refused");
            assert!(why.contains(key), "{why}");
        }
    }

    #[test_id(tar7a1w)]
    #[test]
    fn a_pinned_runtime_cap_of_zero_still_starts_the_leg_with_no_cap() {
        let uncapped = Config {
            max_secs: 0,
            ..config()
        };
        let d = turn_with(&idle(), CERTIFIED, &uncapped);
        assert_eq!(
            starts(&d),
            [serde_json::json!({"max_secs": 0, "log_cap_mb": 7, "log_keep": 3})]
        );
        let all = [
            ("SPIRA_LAND_MAXSEC", "0"),
            ("SPIRA_LANDING_LOG_CAP_MB", "32"),
            ("SPIRA_LANDING_LOG_KEEP", "8"),
        ];
        assert_eq!(Decide::configure(&Values::of(all)).map(|c| c.max_secs), Ok(0));
        let why = Decide::configure(&Values::of([all[1], all[2], ("SPIRA_LAND_MAXSEC", "soon")]))
            .err()
            .expect("refused");
        assert!(why.contains("SPIRA_LAND_MAXSEC"), "{why}");
    }

    #[test_id(t4926yp)]
    #[test]
    fn a_start_and_the_next_deny_list_expiry_are_both_asked_for_in_one_turn() {
        let seen = Seen {
            deny_expiry_ms: Some(NOW_MS + 5_000),
            ..idle()
        };
        let d = turn(&seen, CERTIFIED);
        assert_eq!(starts(&d).len(), 1);
        assert_eq!(d.next_wake_ms, Some(NOW_MS + 5_000));
    }
}
