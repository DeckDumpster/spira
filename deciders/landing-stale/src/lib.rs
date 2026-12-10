//! LANDING STALE: landable work, no leg running and none completed within `SPIRA_LAND_STALE` is
//! asked about once, and not again within `SPIRA_LAND_ESCALATE_EVERY`. The ask is refused by its
//! runner while an open ask carries the subject.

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

/// When the last escalation was asked, epoch milliseconds.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Carry {
    pub escalated_at_ms: Option<u64>,
}

/// The limits of the escalation, as pinned.
pub struct Config {
    pub stale_secs: u64,
    pub escalate_every_secs: u64,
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
            escalate_every_secs: values.positive("SPIRA_LAND_ESCALATE_EVERY")?,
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
        let last = input.carried.escalated_at_ms;
        let floor_secs = last.map_or(u64::MAX, |at| now.saturating_sub(at) / 1000);
        if age > cfg.stale_secs && floor_secs >= cfg.escalate_every_secs {
            let e = escalation(age, &seen.log_tail);
            return Decision {
                effects: vec![Effect::Request(Request {
                    name: ASK.into(),
                    key: format!("stale-landing:{}", now / 1000),
                    input: serde_json::to_string(&e).unwrap_or_default(),
                    deadline_ms: DEADLINE_MS,
                })],
                carry: Carry {
                    escalated_at_ms: Some(now),
                },
                next_wake_ms: Some(now + cfg.escalate_every_secs * 1000),
            };
        }
        let at = match last {
            Some(at) if age > cfg.stale_secs => at + cfg.escalate_every_secs * 1000,
            _ => now + (cfg.stale_secs + 1).saturating_sub(age) * 1000,
        };
        quiet(Some(at).filter(|t| *t > now))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use decider::Facts;

    const NOW_MS: u64 = 10_000_000;
    const STALE: u64 = 600;
    const EVERY: u64 = 3_600;
    const CERTIFIED: &str = r#"[{"bead_id":"sp-a","state":"CERTIFIED"}]"#;
    const NOTHING: &str = r#"[{"bead_id":"sp-a","state":"WORKING"}]"#;

    fn config() -> Config {
        Config {
            stale_secs: STALE,
            escalate_every_secs: EVERY,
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
        assert_eq!(key, "stale-landing:10000");
        assert_eq!(*ask, escalation(601, "boom\n"));
        assert!(ask.subject.contains("601s") && ask.text.ends_with("boom\n"));
        assert_eq!(d.carry.escalated_at_ms, Some(NOW_MS));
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
    fn it_is_not_repeated_within_the_floor_and_is_asked_again_once_it_ends() {
        let seen = idle_for(9_000);
        let within = Carry {
            escalated_at_ms: Some(NOW_MS - (EVERY - 1) * 1000),
        };
        let d = turn_with(&seen, CERTIFIED, &within, NOW_MS);
        assert!(asks(&d).is_empty(), "{:?}", d.effects);
        assert_eq!(d.carry, within);
        let due = Carry {
            escalated_at_ms: Some(NOW_MS - EVERY * 1000),
        };
        let d = turn_with(&seen, CERTIFIED, &due, NOW_MS);
        assert_eq!(asks(&d).len(), 1);
        assert_eq!(d.carry.escalated_at_ms, Some(NOW_MS));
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
    fn the_next_wake_is_the_moment_the_leg_turns_stale_then_the_end_of_the_floor() {
        let d = turn(&idle_for(100));
        assert_eq!(d.next_wake_ms, Some(NOW_MS + (STALE + 1 - 100) * 1000));
        let asked = Carry {
            escalated_at_ms: Some(9_000_000),
        };
        let d = turn_with(&idle_for(700), CERTIFIED, &asked, NOW_MS);
        assert_eq!(d.next_wake_ms, Some(9_000_000 + EVERY * 1000));
        let d = turn(&idle_for(9_000));
        assert_eq!(d.next_wake_ms, Some(NOW_MS + EVERY * 1000));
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
        let why = Decide::configure(&Values::of([("SPIRA_LAND_STALE", "1800")]))
            .err()
            .expect("refused");
        assert!(why.contains("SPIRA_LAND_ESCALATE_EVERY"), "{why}");
    }
}
