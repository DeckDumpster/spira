//! LANDING STALE: landable work, no leg running and none completed within `SPIRA_LAND_STALE` is
//! asked about once per stall. A stall ends when the landing unit next ends; a later stall is asked
//! about again. The ask is refused by its runner while an open ask carries the subject.

use decider::{Ask, Decider, Decision, Effect, Event, Input, Request, Values};
use serde::{Deserialize, Serialize};

use crate::landing_start::{asks, landable, Seen, FACT, ROWS};
use crate::sentinel_wire::EVERY_MS;

pub const NAME: &str = "landing-stale";
pub const ASK: &str = "sentinel-pass.ask";
/// The subject every land escalation carries; the runner's open-ask dedup matches on it.
pub const SUBJECT: &str = "Spira is landing nothing";
pub const DEFAULT: &str =
    "run `landing-pass land` by hand to see the failure, then file the fix as a bead";
const DEADLINE_MS: u64 = 5_000;

/// What the ask's runner is handed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Escalation {
    pub subject: String,
    pub text: String,
    pub cause: String,
}

pub fn escalation(age_secs: u64, log_tail: &str) -> Escalation {
    let subject = format!("{SUBJECT} — nothing has completed a landing pass in {age_secs}s");
    let text = format!(
        "## Question\n{subject}\n\n## Default\n{DEFAULT}\n\nevery finished branch in every repository is standing unlanded until this is fixed; dwarves go on working and closing beads, so the board will read as healthy while nothing reaches a base branch\n\n--- landing.log (tail) ---\n{}\n",
        log_tail.trim_end_matches('\n')
    );
    Escalation {
        subject,
        text,
        cause: DEFAULT.into(),
    }
}

/// The end of the landing, in epoch seconds, that the stall last asked about was counted from.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Carry {
    pub escalated_stall_secs: Option<u64>,
}

/// The age is floored to a second each time it is read, so one end reads as a second either side.
const SAME_END_SECS: u64 = 2;

/// The limits of the escalation, as pinned.
pub struct Config {
    pub stale_secs: u64,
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
    type State = Carry;
    type Config = Config;

    const TOPICS: &'static [&'static str] = &[crate::landing_start::LANDING_ENDED];

    fn min_gap_ms(_: &Config) -> u64 {
        EVERY_MS
    }

    fn configure(values: &Values) -> Result<Config, String> {
        Ok(Config {
            stale_secs: values.positive("SPIRA_LAND_STALE")?,
        })
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let quiet = |next_wake_ms| Decision {
            effects: vec![],
            carry: input.carried.clone(),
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
        let Some(age) = seen.age_secs.filter(|_| !seen.running) else {
            return quiet(None);
        };
        if !landable(&seen, facts.read(ROWS)) {
            return quiet(None);
        }
        let (now, cfg) = (input.now_ms, input.config);
        if age <= cfg.stale_secs {
            return quiet(Some(now + (cfg.stale_secs + 1 - age) * 1000));
        }
        let ended = (now / 1000).saturating_sub(age);
        if input
            .carried
            .escalated_stall_secs
            .is_some_and(|at| at.abs_diff(ended) <= SAME_END_SECS)
        {
            return quiet(None);
        }
        let e = escalation(age, &seen.log_tail);
        Decision {
            effects: vec![Effect::Request(Request {
                name: ASK.into(),
                key: format!("stale-landing:{ended}"),
                input: serde_json::to_string(&e).unwrap_or_default(),
                deadline_ms: DEADLINE_MS,
            })],
            carry: Carry {
                escalated_stall_secs: Some(ended),
            },
            next_wake_ms: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use decider::Facts;

    const NOW_MS: u64 = 10_000_000;
    const STALE: u64 = 600;
    const HOUR_MS: u64 = 3_600_000;
    const CERTIFIED: &str = r#"[{"bead_id":"sp-a","state":"CERTIFIED"}]"#;
    const NOTHING: &str = r#"[{"bead_id":"sp-a","state":"WORKING"}]"#;

    fn config() -> Config {
        Config {
            stale_secs: STALE,
        }
    }

    fn idle_for(age: u64) -> Seen {
        Seen {
            age_secs: Some(age),
            world_running: true,
            log_tail: "boom\n".into(),
            ..Seen::default()
        }
    }

    fn turn_with(seen: &Seen, rows: &str, carried: &Carry, now_ms: u64) -> Decision<Carry> {
        let facts = Facts {
            reads: [(ROWS.to_string(), rows.to_string())].into(),
            published: [(FACT.to_string(), serde_json::to_string(seen).unwrap())].into(),
            ..Facts::default()
        };
        Decide::default().decide(&Input {
            event: &Event::Woke,
            now_ms,
            facts: Ok(&facts),
            delivered: &[],
            carried,
            config: &config(),
        })
    }

    fn turn(seen: &Seen) -> Decision<Carry> {
        turn_with(seen, CERTIFIED, &Carry::default(), NOW_MS)
    }

    fn asks(d: &Decision<Carry>) -> Vec<(String, Escalation)> {
        d.effects
            .iter()
            .filter_map(|e| match e {
                Effect::Request(r) if r.name == ASK => {
                    Some((r.key.clone(), serde_json::from_str(&r.input).unwrap()))
                }
                _ => None,
            })
            .collect()
    }

    #[test_id(toczqhv)]
    #[test]
    fn a_leg_idle_past_the_limit_with_landable_work_asks_once_with_the_age_and_the_log_tail() {
        let d = turn(&idle_for(601));
        let [(key, ask)] = &asks(&d)[..] else {
            panic!("{:?}", d.effects)
        };
        assert_eq!(key, "stale-landing:9399");
        assert_eq!(*ask, escalation(601, "boom\n"));
        assert!(ask.subject.contains("601s") && ask.text.ends_with("boom\n"));
        assert_eq!(d.carry.escalated_stall_secs, Some(9_399));
    }

    #[test_id(tvkqbb1)]
    #[test]
    fn the_ask_trims_the_trailing_newline_of_the_tail_and_names_the_subject_the_runner_dedups_on() {
        let e = escalation(900, "line one\nline two\n");
        assert!(e.text.ends_with("line two\n") && !e.text.ends_with("\n\n"), "{:?}", e.text);
        assert!(e.subject.starts_with(SUBJECT));
        assert_eq!(e.cause, DEFAULT);
    }

    #[test_id(t87dehc)]
    #[test]
    fn a_stall_is_asked_once_and_a_later_stall_is_asked_again() {
        let first = turn(&idle_for(601));
        assert_eq!(asks(&first).len(), 1);
        let later = turn_with(&idle_for(601 + 3_600), CERTIFIED, &first.carry, NOW_MS + HOUR_MS);
        assert!(asks(&later).is_empty(), "{:?}", later.effects);
        assert_eq!(later.carry, first.carry);
        let relanded = turn_with(&idle_for(601), CERTIFIED, &first.carry, NOW_MS + HOUR_MS);
        assert_eq!(asks(&relanded).len(), 1);
    }

    #[test_id(t4gk2w9)]
    #[test]
    fn one_end_read_a_second_off_is_one_stall_and_an_end_beyond_the_tolerance_is_another() {
        let first = turn(&idle_for(601));
        let off_by_one = turn_with(&idle_for(602), CERTIFIED, &first.carry, NOW_MS + 61_000);
        assert!(asks(&off_by_one).is_empty(), "{:?}", off_by_one.effects);
        let off_by_three = turn_with(&idle_for(601), CERTIFIED, &first.carry, NOW_MS + 3_000);
        assert_eq!(asks(&off_by_three).len(), 1);
    }

    #[test_id(t7yrr01)]
    #[test]
    fn nothing_is_asked_while_the_leg_runs_under_the_limit_or_with_nothing_landable() {
        let running = Seen {
            running: true,
            ..idle_for(9_000)
        };
        assert!(asks(&turn(&running)).is_empty());
        assert!(asks(&turn(&idle_for(STALE))).is_empty());
        let none_known = Seen {
            age_secs: None,
            ..idle_for(0)
        };
        assert!(asks(&turn(&none_known)).is_empty());
        let d = turn_with(&idle_for(9_000), NOTHING, &Carry::default(), NOW_MS);
        assert!(asks(&d).is_empty());
    }

    #[test_id(tlm8081)]
    #[test]
    fn it_asks_whatever_the_world_or_the_release_and_for_a_rejudge_alone() {
        let halted = Seen {
            world_running: false,
            skew: Some("an older release".into()),
            ..idle_for(9_000)
        };
        assert_eq!(asks(&turn(&halted)).len(), 1);
        let rejudge = Seen {
            rejudge: vec!["sp-b".into()],
            ..idle_for(9_000)
        };
        let d = turn_with(&rejudge, NOTHING, &Carry::default(), NOW_MS);
        assert_eq!(asks(&d).len(), 1);
    }

    #[test_id(t490n1s)]
    #[test]
    fn the_only_wake_armed_is_the_moment_the_landing_turns_stale() {
        let d = turn(&idle_for(100));
        assert_eq!(d.next_wake_ms, Some(NOW_MS + (STALE + 1 - 100) * 1000));
        let asked = turn(&idle_for(700));
        assert_eq!(asked.next_wake_ms, None);
        let escalated = turn_with(&idle_for(9_000), CERTIFIED, &asked.carry, NOW_MS);
        assert_eq!(escalated.next_wake_ms, None);
    }

    #[test_id(tu95wgq)]
    #[test]
    fn a_source_that_is_down_asks_nothing_and_a_missing_pinned_limit_is_refused_by_name() {
        let down = Decide::default().decide(&Input {
            event: &Event::Woke,
            now_ms: NOW_MS,
            facts: Err("source-disk is down"),
            delivered: &[],
            carried: &Carry::default(),
            config: &config(),
        });
        assert!(down.effects.is_empty());
        let why = Decide::configure(&Values::of([("SPIRA_LAND_STALE", "0")]))
            .err()
            .expect("refused");
        assert!(why.contains("SPIRA_LAND_STALE"), "{why}");
    }
}
