//! CONTENT DRIFT: the content store holding open, past a slack, beads whose lifecycle row is
//! terminal is a condition. A pass runs when what it compares changed or a sustain window ends, and
//! reads only beads and asks with a change since the last pass plus those still drifted then.

use decider::{Ask, Decider, Decision, Event, Input, Values};
use serde::{Deserialize, Serialize};

use crate::host_checks_wire::{turn, Carry, Cond, Probe, Reading};
use crate::sentinel_wire::EVERY_MS;
use crate::transition_topics::terminal;

pub const NAME: &str = "content-drift-check";
/// The message that asks for a `reconcile-content` dry run.
pub const READ: &str = "source-disk.content-drift.read";
pub const REFERENCE: &str = "incident:lifecycle-content-drift";
const MAX_FILE: &str = "SPIRA_CONDITIONS_MAX_FILE";

/// What a `reconcile-content --since-seq` dry run said: the newest event seq it read through and
/// the beads it would close. The decider carries the last one.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriftRead {
    pub through: u64,
    pub drifted: Vec<String>,
    /// The read stopped short of the head, so another is owed with nothing heard.
    #[serde(default)]
    pub behind: bool,
    /// When a pass is next owed with nothing heard, in ms: a sustain window's end, or the retry of
    /// an unanswered read. The source never says it.
    #[serde(default)]
    pub due_ms: Option<u64>,
}

/// What the source is asked to read: events after `since`, and the beads drifted then.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Since {
    pub since: u64,
    pub ids: Vec<String>,
}

/// The dry run's answer, Err when the store did not give one, and the source's configuration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seen {
    pub read: Result<DriftRead, String>,
    pub slack: usize,
    pub sustain_secs: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub max_file: usize,
}

pub fn cond(drifted: usize, slack: usize, sustain_secs: i64) -> Option<Cond> {
    if drifted <= slack {
        return None;
    }
    Some(Cond {
        key: "content-drift".into(),
        reference: REFERENCE.into(),
        title: "LIFECYCLE: the content store holds open beads whose lifecycle row is terminal".into(),
        body: format!(
            "`spira-lc reconcile-content` (dry run) would close {drifted} bead(s) the store still holds open though their lifecycle row is terminal (allowed excess {slack}). Every reader of content status sees a backlog that is not there.\n\nRun `spira-lc reconcile-content --apply`; find the terminal path that did not close its content bead.\n"
        ),
        priority: 1,
        sustain_secs,
    })
}

/// What the delivered messages change of what a pass compares.
#[derive(Default)]
struct Heard {
    changed: bool,
    /// Beads closed or reopened: no lifecycle event names them, so the read is told.
    content: Vec<String>,
}

fn heard(delivered: &[String]) -> Heard {
    #[derive(Deserialize)]
    struct Told {
        topic: String,
        payload: String,
    }
    #[derive(Deserialize)]
    struct Moved {
        state: String,
        from: Option<String>,
    }
    let mut out = Heard::default();
    for told in delivered
        .iter()
        .filter_map(|d| serde_json::from_str::<Told>(d.strip_prefix("topic:")?).ok())
    {
        match told.topic.split('/').collect::<Vec<_>>()[..] {
            ["bead", id, "content"] => {
                out.changed = true;
                out.content.push(id.to_string());
            }
            ["bead", _, "state"] => {
                out.changed |= serde_json::from_str::<Moved>(&told.payload)
                    .is_ok_and(|m| terminal(&m.state) || m.from.as_deref().is_some_and(terminal));
            }
            ["ask", ..] => out.changed = true,
            _ => {}
        }
    }
    out
}

#[derive(Clone, Debug, Default)]
pub struct Decide;

impl Probe for Decide {
    const FACT: &'static str = READ;
    const CAUSE: &'static str = "content-drift";
    type Config = Config;
    type Own = DriftRead;

    fn ask(_: &Config, own: &DriftRead, _: i64) -> String {
        serde_json::to_string(&Since {
            since: own.through,
            ids: own.drifted.clone(),
        })
        .unwrap_or_default()
    }

    fn reading(
        _: &Config,
        body: &str,
        own: &DriftRead,
        _: i64,
    ) -> Result<(Reading, DriftRead), String> {
        let seen: Seen = serde_json::from_str(body).map_err(|e| format!("{READ}: {e}"))?;
        let Ok(read) = seen.read else {
            return Ok((Reading::Unknown, own.clone()));
        };
        let standing = cond(read.drifted.len(), seen.slack, seen.sustain_secs);
        Ok((Reading::Standing(standing.into_iter().collect()), read))
    }

    fn max_file(cfg: &Config) -> usize {
        cfg.max_file
    }

    fn due(_: &str, own: &DriftRead, now_s: i64) -> Option<i64> {
        own.behind.then(|| now_s + (EVERY_MS / 1000) as i64)
    }
}

impl Decider for Decide {
    type State = Carry<DriftRead>;
    type Config = Config;
    const TOPICS: &'static [&'static str] = &["bead/+/state", "bead/+/content", "ask/#"];

    fn min_gap_ms(_: &Config) -> u64 {
        EVERY_MS
    }

    fn configure(values: &Values) -> Result<Config, String> {
        let raw = values.get(MAX_FILE)?;
        let max_file = raw
            .trim()
            .parse::<i64>()
            .map_err(|e| format!("{MAX_FILE} must be a number, got {raw:?}: {e}"))?;
        Ok(Config {
            max_file: max_file.max(1) as usize,
        })
    }

    fn declares(&self) -> &[Ask] {
        &[]
    }

    fn decide(&self, input: &Input<'_, Carry<DriftRead>, Config>) -> Decision<Carry<DriftRead>> {
        let mut carried = input.carried.clone();
        if matches!(input.event, Event::Woke) {
            let heard = heard(input.delivered);
            let due = carried.own.due_ms;
            // A wake with nothing delivered is the armed deadline or a boot tick.
            let cause = input.delivered.is_empty()
                || heard.changed
                || due.is_some_and(|at| at <= input.now_ms);
            if !cause {
                return Decision {
                    effects: vec![],
                    carry: carried,
                    next_wake_ms: due,
                };
            }
            // Owed until a read answers.
            carried.own.due_ms = Some(input.now_ms + EVERY_MS);
            for id in heard.content {
                if !carried.own.drifted.contains(&id) {
                    carried.own.drifted.push(id);
                }
            }
        }
        let mut d = turn::<Decide>(&Input {
            carried: &carried,
            ..*input
        });
        if matches!(input.event, Event::Answered { asked, .. } if asked.name == READ) {
            match d.next_wake_ms {
                Some(at) => d.carry.own.due_ms = Some(at),
                None => d.next_wake_ms = d.carry.own.due_ms,
            }
        }
        d
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host_checks_wire::{CondAct, CONDITION, NOTED};
    use decider::{Asked, Effect, Event, Outcome};

    const SLACK: usize = 4;
    const SUSTAIN: i64 = 1800;

    fn answered(name: &str, input: &str, outcome: Outcome) -> Event {
        Event::Answered {
            asked: Asked {
                name: name.into(),
                input: input.into(),
            },
            outcome,
        }
    }

    fn drifted(through: u64, n: usize) -> Event {
        let seen = Seen {
            read: Ok(DriftRead {
                through,
                drifted: (0..n).map(|i| format!("sp-{i}")).collect(),
                ..Default::default()
            }),
            slack: SLACK,
            sustain_secs: SUSTAIN,
        };
        answered(
            READ,
            "",
            Outcome::Succeeded(serde_json::to_string(&seen).unwrap()),
        )
    }

    fn turn_at(
        event: &Event,
        now_s: u64,
        carried: &Carry<DriftRead>,
    ) -> Decision<Carry<DriftRead>> {
        Decide.decide(&Input {
            event,
            now_ms: now_s * 1000,
            facts: Ok(&decider::Facts::default()),
            delivered: &[],
            carried,
            config: &Config { max_file: 3 },
        })
    }

    fn acts(d: &Decision<Carry<DriftRead>>) -> Vec<CondAct> {
        d.effects
            .iter()
            .filter_map(|e| match e {
                Effect::Request(r) if r.name == CONDITION => serde_json::from_str(&r.input).ok(),
                _ => None,
            })
            .collect()
    }

    #[test_id(tn7g1cf)]
    #[test]
    fn one_drifted_bead_past_the_slack_raises_after_the_sustain_and_the_slack_itself_never_does() {
        let t0 = 1_000_000;
        let first = turn_at(&drifted(10, SLACK + 1), t0, &Carry::default());
        assert!(first.effects.is_empty(), "{:?}", first.effects);
        let early = turn_at(&drifted(11, SLACK + 1), t0 + 1799, &first.carry);
        assert!(early.effects.is_empty(), "{:?}", early.effects);
        let due = turn_at(&drifted(12, SLACK + 1), t0 + 1800, &early.carry);
        let [CondAct::Raise {
            reference,
            priority,
            body,
            ..
        }] = &acts(&due)[..]
        else {
            panic!("{:?}", due.effects)
        };
        assert_eq!((reference.as_str(), *priority), (REFERENCE, 1));
        assert!(body.contains("would close 5 bead(s)"), "{body}");
        let mut at_slack = turn_at(&drifted(10, SLACK), t0, &Carry::default());
        for later in [1800, 3600] {
            at_slack = turn_at(&drifted(10, SLACK), t0 + later, &at_slack.carry);
            assert!(at_slack.effects.is_empty(), "{:?}", at_slack.effects);
        }
    }

    #[test_id(t2ium92)]
    #[test]
    fn the_condition_clears_once_the_drift_is_back_within_the_slack() {
        let over = turn_at(&drifted(1, SLACK + 3), 0, &Carry::default());
        let due = turn_at(&drifted(2, SLACK + 3), 1800, &over.carry);
        let [Effect::Request(r)] = &due.effects[..] else {
            panic!("{:?}", due.effects)
        };
        let raised = turn_at(
            &answered(CONDITION, &r.input, Outcome::Succeeded(NOTED.into())),
            1800,
            &due.carry,
        );
        let back = turn_at(&drifted(3, SLACK), 1920, &raised.carry);
        let [CondAct::Clear { reference, .. }] = &acts(&back)[..] else {
            panic!("{:?}", back.effects)
        };
        assert_eq!(reference, REFERENCE);
    }

    #[test_id(tb7x4qe)]
    #[test]
    fn a_read_short_of_the_head_is_followed_by_another_with_nothing_heard() {
        let seen = Seen {
            read: Ok(DriftRead {
                through: 5,
                behind: true,
                ..Default::default()
            }),
            slack: SLACK,
            sustain_secs: SUSTAIN,
        };
        let event = answered(
            READ,
            "",
            Outcome::Succeeded(serde_json::to_string(&seen).unwrap()),
        );
        let d = turn_at(&event, 1_000, &Carry::default());
        assert_eq!(d.next_wake_ms, Some(1_000_000 + EVERY_MS));
        assert_eq!(d.carry.own.due_ms, d.next_wake_ms);
    }

    #[test_id(tvq5soq)]
    #[test]
    fn a_wake_asks_from_the_last_read_through_seq_with_the_beads_drifted_then() {
        let read = turn_at(&drifted(42, 2), 1_000, &Carry::default());
        assert_eq!(read.carry.own.through, 42);
        let woke = turn_at(&Event::Woke, 1_120, &read.carry);
        let [Effect::Probe(p)] = &woke.effects[..] else {
            panic!("{:?}", woke.effects)
        };
        assert_eq!(p.name, READ);
        assert_eq!(woke.next_wake_ms, None);
        let asked: Since = serde_json::from_str(&p.input).unwrap();
        assert_eq!(asked.since, 42);
        assert_eq!(asked.ids, ["sp-0", "sp-1"]);
    }

    #[test_id(tdjyi8w)]
    #[test]
    fn a_source_reported_down_or_a_store_that_did_not_answer_raises_clears_and_moves_nothing() {
        let raised = Carry {
            standing: crate::host_checks_wire::Standing {
                filed: [("content-drift".to_string(), REFERENCE.to_string())].into(),
                ..Default::default()
            },
            own: DriftRead {
                behind: false,
                through: 9,
                drifted: vec!["sp-a".into()],
                due_ms: None,
            },
        };
        let unanswered = Seen {
            read: Err("store unreachable".into()),
            slack: SLACK,
            sustain_secs: SUSTAIN,
        };
        for event in [
            answered(READ, "", Outcome::Failed("source-disk exited".into())),
            answered(
                READ,
                "",
                Outcome::TimedOut {
                    lost_at_restart: false,
                },
            ),
            answered(
                READ,
                "",
                Outcome::Succeeded(serde_json::to_string(&unanswered).unwrap()),
            ),
        ] {
            let d = turn_at(&event, 5_000, &raised);
            assert!(d.effects.is_empty(), "{:?}", d.effects);
            assert_eq!(d.carry, raised);
        }
    }

    #[test_id(t71kj0t)]
    #[test]
    fn the_declared_key_is_read_as_a_number_and_one_that_is_not_is_refused_by_name() {
        let cfg = Decide::configure(&Values::of([(MAX_FILE, "4")])).unwrap();
        assert_eq!(cfg, Config { max_file: 4 });
        let refused = Decide::configure(&Values::of([(MAX_FILE, "x")])).unwrap_err();
        assert!(refused.contains(MAX_FILE), "{refused}");
    }
}
