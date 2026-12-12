//! TAKEOVER END: a row reserved for a directed claim by a session that is gone is opened to
//! undirected claims again, by one versioned `TakeoverEnd` event and a note.

use decider::{Arg, Ask, Decider, Decision, Effect, Event, Input, Request, Values};

use crate::sentinel_rows::parse_rows;
use crate::sentinel_wire::{reaper_off, Liveness, EVERY_MS, LIVENESS, STORE_MS};

pub const NAME: &str = "takeover-end";
const ROWS: &str = "rows";

pub struct Decide {
    asks: Vec<Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        Decide {
            asks: vec![
                Ask::read(ROWS, ["list", "--live"].map(Arg::text).to_vec()),
                Ask::Published { fact: LIVENESS },
            ],
        }
    }
}

impl Decider for Decide {
    type State = ();
    type Config = bool;
    const UNITS: &'static [&'static str] = &["*"];

    fn min_gap_ms(_: &bool) -> u64 {
        EVERY_MS
    }

    fn period_ms(_: &bool) -> u64 {
        EVERY_MS
    }

    fn configure(values: &Values) -> Result<bool, String> {
        Ok(reaper_off(values.get("SPIRA_SKIP_RECLAIM")?))
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, (), bool>) -> Decision<()> {
        let mut effects = vec![];
        let mut held = false;
        if let (Event::Woke, Ok(facts), false) = (input.event, input.facts, *input.config) {
            let read = (|| {
                Ok::<_, String>((
                    parse_rows(facts.read(ROWS)?)?,
                    facts.published::<Liveness>(LIVENESS)?,
                ))
            })();
            held = read
                .as_ref()
                .map_or(true, |(rows, _)| rows.iter().any(|r| r.takeover_owner.is_some()));
            for row in read.iter().flat_map(|(rows, _)| rows) {
                let gone = |o: &str| {
                    read.iter()
                        .any(|(_, l)| l.session_gone.get(o).copied().unwrap_or(false))
                };
                let Some(owner) = row.takeover_owner.as_deref().filter(|o| gone(o)) else {
                    continue;
                };
                let id = row.bead_id.as_str();
                let version = row.version.to_string();
                let kind = serde_json::json!({ "TakeoverEnd": { "owner": owner } }).to_string();
                effects.push(Effect::Request(Request::store_call(
                    &format!("{id}:{}:TakeoverEnd", row.version),
                    &[
                        "event", "bead", id, "--expect", &row.state, "--version", &version,
                        "--actor", "sentinel", "--kind", &kind,
                    ],
                    STORE_MS,
                )));
                effects.push(Effect::Request(Request::store_call_with_body(
                    &format!("{id}:takeover-end:{}", row.version),
                    &["work", id, "note", "-", "--writer", "takeover-end"],
                    &format!("Takeover ended by CHECK 2: its owner {owner} is gone, so the bead is open to undirected claims again."),
                    STORE_MS,
                )));
            }
        }
        Decision {
            effects,
            carry: (),
            next_wake_ms: held.then(|| input.now_ms + EVERY_MS),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use decider::Facts;

    const NOW_MS: u64 = 100_000_000;

    fn row(owner: &str) -> String {
        format!(
            r#"{{"bead_id":"sp-a","state":"READY","version":"4","takeover":{{"owner":"{owner}"}}}}"#
        )
    }

    fn turn(rows: &str, gone: Option<bool>, off: bool, down: bool) -> Decision<()> {
        let live = Liveness {
            session_gone: gone.map(|g| ("sess-1".to_string(), g)).into_iter().collect(),
            ..Liveness::default()
        };
        let facts = Facts {
            reads: [(ROWS.to_string(), format!("[{rows}]"))].into(),
            published: [(LIVENESS.to_string(), serde_json::to_string(&live).unwrap())].into(),
            ..Facts::default()
        };
        Decide::default().decide(&Input {
            event: &Event::Woke,
            now_ms: NOW_MS,
            facts: if down { Err("source-disk: exited") } else { Ok(&facts) },
            delivered: &[],
            carried: &(),
            config: &off,
        })
    }

    fn argvs(d: &Decision<()>) -> Vec<Vec<String>> {
        d.effects
            .iter()
            .filter_map(|e| match e {
                Effect::Request(r) => decider::store_argv(&r.input),
                _ => None,
            })
            .collect()
    }

    #[test_id(tua15qi)]
    #[test]
    fn a_takeover_whose_owner_session_is_gone_is_ended_by_a_versioned_event_and_a_note() {
        let d = turn(&row("sess-1"), Some(true), false, false);
        let got = argvs(&d);
        assert_eq!(got.len(), 2, "{:?}", d.effects);
        assert_eq!(
            got[0],
            [
                "event", "bead", "sp-a", "--expect", "READY", "--version", "4", "--actor",
                "sentinel", "--kind", r#"{"TakeoverEnd":{"owner":"sess-1"}}"#
            ]
        );
        assert_eq!(got[1], ["work", "sp-a", "note", "-", "--writer", "takeover-end"]);
        let Effect::Request(note) = &d.effects[1] else { panic!("{:?}", d.effects) };
        assert!(decider::store_body(&note.input).unwrap().contains("its owner sess-1 is gone"));
    }

    #[test_id(t8fcuys)]
    #[test]
    fn a_takeover_whose_owner_lives_or_could_not_be_told_and_a_row_with_none_end_nothing() {
        assert!(turn(&row("sess-1"), Some(false), false, false).effects.is_empty());
        assert!(turn(&row("sess-1"), None, false, false).effects.is_empty());
        let none = r#"{"bead_id":"sp-a","state":"READY","version":"4"}"#;
        assert!(turn(none, Some(true), false, false).effects.is_empty());
    }

    #[test_id(ti9gnts)]
    #[test]
    fn the_reaper_turned_off_and_a_source_that_is_down_end_nothing_and_the_next_look_is_a_cadence_on() {
        assert!(turn(&row("sess-1"), Some(true), true, false).effects.is_empty());
        let down = turn(&row("sess-1"), Some(true), false, true);
        assert!(down.effects.is_empty());
        assert_eq!(down.next_wake_ms, None);
    }
}
