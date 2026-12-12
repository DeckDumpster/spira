//! BACKLOG ASK: actionable events a watcher produced that have reached no reader for
//! `SPIRA_NOTIFY_AGE`. Each stale row is offered to the SOP match, and what it did not handle is
//! asked of the operator once: the ask is stamped with its fingerprint when accepted.

use std::collections::BTreeMap;

use decider::{
    Ask, Decider, Decision, Effect, Event, Input, Outcome, Request, Row, Values,
};
use serde::{Deserialize, Serialize};
use watcher_pure::age::format_age;
use watcher_pure::ask::{ask_for, moved, oldest_stamp};
use watcher_pure::facts::{
    AskKind, Candidate, Offer, RowFacts, Rows, Verdicts, CADENCE_MS, DEADLINE_MS, ROWS,
};
use watcher_pure::text::NOTIFY_MAX;

use crate::inbox_sop::{asked_of, asking, offered};

pub const NAME: &str = watcher_pure::facts::BACKLOG_DECIDER;
const NOTIFY_AGE: &str = "SPIRA_NOTIFY_AGE";
const VERDICTS: &str = "inbox-backlog.verdicts";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub notify_age_s: u64,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Decide;

/// Carried between turns: where each row's oldest actionable line stood and since when, and the
/// fingerprint of the last accepted ask.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    /// Row → (the position of its first actionable unread line, the second it was first seen).
    pub pending: BTreeMap<String, (u64, u64)>,
    pub stamp: Option<String>,
}

fn shown(r: &RowFacts) -> Vec<&String> {
    r.actionable.iter().filter_map(|i| r.unread.get(*i)).collect()
}

/// The candidates of this pass and the clocks it starts or clears.
fn pass(carry: &Carry, rows: &Rows, now_ms: u64, age_limit: u64) -> (Carry, Vec<Candidate>) {
    let now = (now_ms / 1000) as i64;
    let mut next = carry.clone();
    let mut candidates = vec![];
    next.pending
        .retain(|name, _| rows.rows.iter().any(|r| &r.name == name));
    for r in &rows.rows {
        let lines = shown(r);
        let first = r.actionable.iter().min().copied();
        let (true, Some(first_idx)) = (r.lines > r.cursor, first) else {
            next.pending.remove(&r.name);
            continue;
        };
        let apos = r.cursor + first_idx as u64 + 1;
        let stamp = oldest_stamp(&lines, now).map(|oldest| now - oldest);
        let prev = carry.pending.get(&r.name).copied();
        if prev.map(|(p, _)| p) != Some(apos) {
            next.pending
                .insert(r.name.clone(), (apos, now.max(0) as u64));
            if stamp.is_none() {
                continue;
            }
        }
        let age = stamp
            .unwrap_or_else(|| now - prev.map_or(now, |(_, at)| at as i64))
            .max(0);
        if age < age_limit as i64 {
            continue;
        }
        let k = lines.len();
        let mut evidence = format!(
            "\n{} — {k} actionable event(s) with no reader, the oldest for {}\n",
            r.name,
            format_age(age)
        );
        for l in lines.iter().take(NOTIFY_MAX) {
            evidence.push_str(&format!("    {l}\n"));
        }
        if k > NOTIFY_MAX {
            evidence.push_str(&format!(
                "    ... and {} more — all of them: watchd drain {}\n",
                k - NOTIFY_MAX,
                r.name
            ));
        }
        candidates.push(Candidate {
            kind: AskKind::Backlog,
            row: r.name.clone(),
            key: format!("{}|{}|{}\n", r.name, apos, r.unread[first_idx]),
            payload: lines.iter().map(|l| l.as_str()).collect::<Vec<_>>().join("\n"),
            evidence,
        });
    }
    if candidates.is_empty() {
        next.stamp = None;
    }
    (next, candidates)
}

/// The first moment after `now_ms` a row's backlog reaches the age limit, epoch milliseconds.
fn due(next: &Carry, rows: &Rows, now_ms: u64, age_limit: u64) -> Option<u64> {
    let now = (now_ms / 1000) as i64;
    rows.rows
        .iter()
        .filter(|r| r.lines > r.cursor)
        .filter_map(|r| {
            let lines = shown(r);
            if lines.is_empty() {
                return None;
            }
            let start = oldest_stamp(&lines, now)
                .or_else(|| next.pending.get(&r.name).map(|(_, at)| *at as i64))?;
            Some(start.max(0) as u64 + age_limit)
        })
        .map(|t| t.saturating_mul(1000))
        .filter(|t| *t > now_ms)
        .min()
}

impl Decide {
    fn rows_read(&self) -> Effect {
        Effect::Probe(Request {
            name: ROWS.into(),
            key: String::new(),
            input: String::new(),
            deadline_ms: DEADLINE_MS,
        })
    }

    fn on_rows(&self, input: &Input<'_, Carry, Config>, body: &str) -> Decision<Carry> {
        let carried = input.carried;
        let Ok(rows) = serde_json::from_str::<Rows>(body) else {
            return Decision {
                effects: vec![],
                carry: carried.clone(),
                next_wake_ms: None,
            };
        };
        let age = input.config.notify_age_s;
        let (carry, candidates) = pass(carried, &rows, input.now_ms, age);
        let effects = moved(carried.stamp.as_deref(), &candidates, AskKind::Backlog)
            .then(|| {
                offered(&Offer {
                    from: AskKind::Backlog,
                    candidates,
                })
            })
            .into_iter()
            .collect();
        let cadence = input.now_ms + CADENCE_MS;
        Decision {
            effects,
            next_wake_ms: Some(due(&carry, &rows, input.now_ms, age).map_or(cadence, |d| d.min(cadence))),
            carry,
        }
    }

    fn on_verdicts(&self, input: &Input<'_, Carry, Config>, body: &str) -> Vec<Effect> {
        let Ok(Verdicts { offer, tried }) = serde_json::from_str(body) else {
            return vec![];
        };
        ask_for(AskKind::Backlog, input.carried.stamp.as_deref(), &offer, &tried)
            .map(|ask| asking(&ask))
            .into_iter()
            .collect()
    }
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;

    const ROWS: &'static [Row] = &[Row::Map("pending"), Row::Field("stamp")];
    const HEARS: &'static [&'static str] = &[VERDICTS];

    fn min_gap_ms(_: &Config) -> u64 {
        CADENCE_MS
    }

    fn period_ms(_: &Config) -> u64 {
        CADENCE_MS
    }

    fn configure(values: &Values) -> Result<Config, String> {
        let raw = values.get(NOTIFY_AGE)?;
        Ok(Config {
            notify_age_s: raw
                .trim()
                .parse()
                .map_err(|_| format!("{NOTIFY_AGE} must be a whole number of seconds, got {raw:?}"))?,
        })
    }

    fn declares(&self) -> &[Ask] {
        &[]
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let unchanged = |effects: Vec<Effect>, next_wake_ms| Decision {
            effects,
            carry: input.carried.clone(),
            next_wake_ms,
        };
        match input.event {
            Event::Woke => unchanged(
                vec![self.rows_read()],
                Some(input.now_ms + CADENCE_MS),
            ),
            Event::Answered {
                asked,
                outcome: Outcome::Succeeded(body),
            } if asked.name == ROWS => self.on_rows(input, body),
            Event::Answered {
                asked,
                outcome: Outcome::Succeeded(_),
            } => match asked_of(asked) {
                Some(ask) if ask.kind == AskKind::Backlog => Decision {
                    effects: vec![],
                    carry: Carry {
                        stamp: Some(ask.fingerprint),
                        ..input.carried.clone()
                    },
                    next_wake_ms: None,
                },
                _ => unchanged(vec![], None),
            },
            Event::Heard { tag, body } if tag == VERDICTS => {
                unchanged(self.on_verdicts(input, body), None)
            }
            Event::Heard { .. } | Event::Answered { .. } => unchanged(vec![], None),
        }
    }
}

#[cfg(test)]
mod tests {
    use decider::{Asked, Facts};

    use super::*;

    const AGE: u64 = 1_800;
    const NOW_S: u64 = 1_000_000;

    fn cfg() -> Config {
        Config { notify_age_s: AGE }
    }

    fn row(name: &str, lines: u64, cursor: u64, unread: &[&str]) -> RowFacts {
        RowFacts {
            name: name.into(),
            kind: "log".into(),
            lines,
            cursor,
            unread: unread.iter().map(|s| s.to_string()).collect(),
            actionable: unread
                .iter()
                .enumerate()
                .filter(|(_, l)| l.contains("ERROR"))
                .map(|(i, _)| i)
                .collect(),
        }
    }

    fn rows(rs: Vec<RowFacts>) -> String {
        serde_json::to_string(&Rows { rows: rs }).unwrap()
    }

    fn turn(event: &Event, carried: &Carry, now_s: u64) -> Decision<Carry> {
        Decide.decide(&Input {
            event,
            now_ms: now_s * 1000,
            facts: Ok(&Facts::default()),
            delivered: &[],
            carried,
            config: &cfg(),
        })
    }

    fn seen(body: String) -> Event {
        Event::Answered {
            asked: Asked {
                name: ROWS.into(),
                input: String::new(),
            },
            outcome: Outcome::Succeeded(body),
        }
    }

    fn offer_of(d: &Decision<Carry>) -> Option<Offer> {
        d.effects.iter().find_map(|e| match e {
            Effect::Emit { body, .. } => serde_json::from_str(body).ok(),
            _ => None,
        })
    }

    fn stale() -> String {
        rows(vec![row("a", 5, 3, &["ERROR one", "quiet"])])
    }

    #[test_id(tqbgqno)]
    #[test]
    fn a_wake_asks_the_source_for_the_rows_and_arms_the_next_look_a_cadence_ahead() {
        let d = turn(&Event::Woke, &Carry::default(), NOW_S);
        let [Effect::Probe(r)] = &d.effects[..] else {
            panic!("one read: {:?}", d.effects);
        };
        assert_eq!(r.name, "source-watchers.rows");
        assert_eq!(r.deadline_ms, DEADLINE_MS);
        assert_eq!(d.next_wake_ms, Some(NOW_S * 1000 + CADENCE_MS));
    }

    #[test_id(tmnusea)]
    #[test]
    fn a_backlog_seen_for_the_first_time_starts_its_clock_and_asks_nothing() {
        let d = turn(&seen(stale()), &Carry::default(), NOW_S);
        assert!(d.effects.is_empty(), "{:?}", d.effects);
        assert_eq!(d.carry.pending["a"], (4, NOW_S));
        assert_eq!(d.next_wake_ms, Some(NOW_S * 1000 + CADENCE_MS));
    }

    #[test_id(t5lmbcy)]
    #[test]
    fn a_clock_that_runs_out_before_the_next_look_wakes_the_decider_when_it_does() {
        let carried = Carry {
            pending: [("a".to_string(), (4, NOW_S + 100 - AGE))].into(),
            stamp: None,
        };
        let d = turn(&seen(stale()), &carried, NOW_S);
        assert_eq!(d.next_wake_ms, Some((NOW_S + 100) * 1000));
    }

    #[test_id(tkcci3q)]
    #[test]
    fn a_backlog_that_reaches_the_notify_age_is_offered_once_with_its_evidence() {
        let first = turn(&seen(stale()), &Carry::default(), NOW_S);
        let d = turn(&seen(stale()), &first.carry, NOW_S + AGE);
        let offer = offer_of(&d).expect("offered");
        assert_eq!(offer.from, AskKind::Backlog);
        let [c] = &offer.candidates[..] else {
            panic!("one candidate");
        };
        assert_eq!(c.row, "a");
        assert!(c.evidence.contains("a — 1 actionable event(s) with no reader, the oldest for 30m"));
        assert!(c.evidence.contains("    ERROR one"));
        let young = turn(&seen(stale()), &first.carry, NOW_S + AGE - 1);
        assert!(offer_of(&young).is_none());
    }

    #[test_id(t3n50v2)]
    #[test]
    fn an_actionable_line_stamped_by_its_producer_is_aged_by_its_stamp_and_not_by_the_clock_started() {
        let old = rows(vec![row("a", 2, 0, &["[1970-01-01T00:00:00Z] ERROR old", "x"])]);
        let d = turn(&seen(old), &Carry::default(), NOW_S);
        assert!(offer_of(&d).is_some(), "stamped, so it needs no clock of its own");
    }

    #[test_id(twqs4sh)]
    #[test]
    fn a_caught_up_row_clears_its_clock_and_a_pass_with_nothing_stale_clears_the_stamp() {
        let carried = Carry {
            pending: [("a".to_string(), (4, 1))].into(),
            stamp: Some("old".into()),
        };
        let d = turn(&seen(rows(vec![row("a", 5, 5, &[])])), &carried, NOW_S);
        assert!(d.carry.pending.is_empty() && d.carry.stamp.is_none());
        assert!(d.effects.is_empty());
        assert_eq!(d.next_wake_ms, Some(NOW_S * 1000 + CADENCE_MS));
    }

    #[test_id(trktci4)]
    #[test]
    fn a_standing_backlog_whose_ask_was_accepted_is_not_offered_again() {
        let first = turn(&seen(stale()), &Carry::default(), NOW_S);
        let offer = offer_of(&turn(&seen(stale()), &first.carry, NOW_S + AGE)).unwrap();
        let ask = ask_for(AskKind::Backlog, None, &offer, &[]).unwrap();
        let accepted = turn(
            &Event::Answered {
                asked: Asked {
                    name: watcher_pure::facts::ASK.into(),
                    input: serde_json::to_string(&ask).unwrap(),
                },
                outcome: Outcome::Succeeded("asked".into()),
            },
            &first.carry,
            NOW_S + AGE,
        );
        assert_eq!(accepted.carry.stamp.as_deref(), Some(ask.fingerprint.as_str()));
        let later = turn(&seen(stale()), &accepted.carry, NOW_S + AGE + 300);
        assert!(offer_of(&later).is_none(), "{:?}", later.effects);
    }

    #[test_id(t3h5rqz)]
    #[test]
    fn an_ask_that_was_refused_leaves_the_stamp_so_the_next_pass_offers_it_again() {
        let first = turn(&seen(stale()), &Carry::default(), NOW_S);
        let offer = offer_of(&turn(&seen(stale()), &first.carry, NOW_S + AGE)).unwrap();
        let ask = ask_for(AskKind::Backlog, None, &offer, &[]).unwrap();
        for outcome in [
            Outcome::Failed("mail refused".into()),
            Outcome::TimedOut { lost_at_restart: false },
        ] {
            let refused = turn(
                &Event::Answered {
                    asked: Asked {
                        name: watcher_pure::facts::ASK.into(),
                        input: serde_json::to_string(&ask).unwrap(),
                    },
                    outcome,
                },
                &first.carry,
                NOW_S + AGE,
            );
            assert_eq!(refused.carry, first.carry);
            let again = turn(&seen(stale()), &refused.carry, NOW_S + AGE + 300);
            assert!(offer_of(&again).is_some());
        }
    }

    #[test_id(tqv5dpk)]
    #[test]
    fn the_verdicts_of_an_offer_become_one_ask_of_what_no_sop_handled_unless_it_was_stamped() {
        let first = turn(&seen(stale()), &Carry::default(), NOW_S);
        let offer = offer_of(&turn(&seen(stale()), &first.carry, NOW_S + AGE)).unwrap();
        let verdicts = |tried| Event::Heard {
            tag: VERDICTS.into(),
            body: serde_json::to_string(&Verdicts { offer: offer.clone(), tried }).unwrap(),
        };
        let d = turn(&verdicts(vec![]), &first.carry, NOW_S + AGE);
        let [Effect::Request(r)] = &d.effects[..] else {
            panic!("one ask: {:?}", d.effects);
        };
        assert_eq!(r.name, "source-watchers.ask");
        let ask: watcher_pure::facts::Ask = serde_json::from_str(&r.input).unwrap();
        assert_eq!(ask.subject, watcher_pure::text::BACKLOG_SUBJECT);
        assert!(ask.body.contains("    ERROR one"));
        let handled = vec![watcher_pure::facts::Tried { handled: true, note: None }];
        assert!(turn(&verdicts(handled), &first.carry, NOW_S + AGE).effects.is_empty());
        let stamped = Carry { stamp: Some(ask.fingerprint), ..first.carry };
        assert!(turn(&verdicts(vec![]), &stamped, NOW_S + AGE).effects.is_empty());
    }

    #[test_id(t27uhsb)]
    #[test]
    fn a_source_reported_down_asks_nothing_and_changes_nothing() {
        let carried = Carry {
            pending: [("a".to_string(), (4, 1))].into(),
            stamp: Some("s".into()),
        };
        for outcome in [
            Outcome::Failed("source-watchers exited: exit status: 1".into()),
            Outcome::TimedOut { lost_at_restart: true },
        ] {
            let d = turn(
                &Event::Answered {
                    asked: Asked {
                        name: ROWS.into(),
                        input: String::new(),
                    },
                    outcome,
                },
                &carried,
                NOW_S,
            );
            assert!(d.effects.is_empty());
            assert_eq!(d.carry, carried);
        }
    }

    #[test_id(trdphhj)]
    #[test]
    fn a_row_that_leaves_the_manifest_takes_its_clock_with_it() {
        let carried = Carry {
            pending: [("gone".to_string(), (4, 1))].into(),
            stamp: None,
        };
        let d = turn(&seen(rows(vec![])), &carried, NOW_S);
        assert!(d.carry.pending.is_empty());
    }

    #[test_id(tupyv4m)]
    #[test]
    fn more_lines_than_an_ask_shows_are_counted_and_the_rest_named_by_the_command_that_drains_them() {
        let many: Vec<String> = (0..15).map(|i| format!("ERROR {i}")).collect();
        let refs: Vec<&str> = many.iter().map(String::as_str).collect();
        let big = rows(vec![row("a", 15, 0, &refs)]);
        let first = turn(&seen(big.clone()), &Carry::default(), NOW_S);
        let offer = offer_of(&turn(&seen(big), &first.carry, NOW_S + AGE)).unwrap();
        let e = &offer.candidates[0].evidence;
        assert!(e.contains("15 actionable") && e.contains("... and 3 more — all of them: watchd drain a"));
        assert!(e.contains("ERROR 11") && !e.contains("ERROR 12"));
    }

    #[test_id(tmvznna)]
    #[test]
    fn the_notify_age_is_a_whole_number_of_seconds_and_anything_else_is_refused_by_name() {
        assert_eq!(
            Decide::configure(&Values::of([(NOTIFY_AGE, "600")])),
            Ok(Config { notify_age_s: 600 })
        );
        let why = Decide::configure(&Values::of([(NOTIFY_AGE, "soon")])).unwrap_err();
        assert!(why.contains(NOTIFY_AGE), "{why}");
    }
}
