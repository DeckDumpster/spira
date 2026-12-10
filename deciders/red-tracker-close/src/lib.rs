//! RED TRACKER CLOSE: a red tracker whose every fix has landed is closed, with the fixes named.

use std::collections::{BTreeMap, BTreeSet};

use decider::{Arg, Ask, Decider, Decision, Effect, Event, Input, Request, Values};
use serde::{Deserialize, Serialize};

use crate::sentinel_pure::{is_terminal, parse_beads, Bead};
use crate::sentinel_rows::parse_rows;
use crate::sentinel_wire::{EVERY_MS, STORE_MS};

pub const NAME: &str = "red-tracker-close";
const ROWS: &str = "rows";
const BEADS: &str = "beads";
const FIXES: &str = "fixes";
/// Stands for no id until the carry holds the ids to read.
pub const NO_IDS: &str = "none";
/// How soon the turn after one that asked for more rows looks.
const REREAD_MS: u64 = 1_000;

/// What is carried: the ids the next read of the fixes' rows asks for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub asking: String,
}

impl Default for Carry {
    fn default() -> Self {
        Carry {
            asking: NO_IDS.to_string(),
        }
    }
}

/// The close reason a landed tracker is given.
pub fn reason(fixes: &[String]) -> String {
    format!(
        "No code change: every failure this tracker names is fixed by a landed bead ({}).",
        fixes.join(", ")
    )
}

/// The `blocks` targets of the beads carrying `label` that no live row names.
fn unread(beads: &[Bead], label: &str, live: &BTreeSet<&str>) -> BTreeSet<String> {
    beads
        .iter()
        .filter(|b| b.has(label))
        .flat_map(|b| b.blocks.iter().cloned())
        .filter(|id| !live.contains(id.as_str()))
        .collect()
}

pub struct Decide {
    asks: Vec<Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        let text = |words: &[&str]| words.iter().map(|w| Arg::text(w)).collect::<Vec<_>>();
        let mut fixes = text(&["list", "--ids"]);
        fixes.push(Arg::carried("/asking", NO_IDS)); // not a path: a JSON pointer into the carry
        Decide {
            asks: vec![
                Ask::read(ROWS, text(&["list", "--live"])),
                Ask::read(
                    BEADS,
                    text(&["content", "list", "--limit", "0", "--brief", "--json"]),
                ),
                Ask::read(FIXES, fixes),
            ],
        }
    }
}

impl Decide {
    fn woke(&self, input: &Input<'_, Carry, String>) -> Decision<Carry> {
        let (label, carried) = (input.config, input.carried);
        let idle = |carry: Carry, next: u64| Decision {
            effects: vec![],
            carry,
            next_wake_ms: Some(next),
        };
        let read = input.facts.map_err(str::to_string).and_then(|facts| {
            Ok((
                parse_rows(facts.read(ROWS)?)?,
                parse_beads(facts.read(BEADS)?)?,
                parse_rows(facts.read(FIXES)?)?,
            ))
        });
        let Ok((live, beads, fixed)) = read else {
            return idle(carried.clone(), input.now_ms + EVERY_MS);
        };
        if label.is_empty() {
            return idle(carried.clone(), input.now_ms + EVERY_MS);
        }
        let live_ids: BTreeSet<&str> = live.iter().map(|r| r.bead_id.as_str()).collect();
        let wanted = unread(&beads, label, &live_ids);
        let asked: BTreeSet<&str> = carried.asking.split(',').filter(|i| *i != NO_IDS).collect();
        if !wanted.iter().all(|w| asked.contains(w.as_str())) {
            let asking = wanted.iter().cloned().collect::<Vec<_>>().join(",");
            return idle(Carry { asking }, input.now_ms + REREAD_MS);
        }
        let states: BTreeMap<&str, &str> = fixed
            .iter()
            .chain(live.iter())
            .map(|r| (r.bead_id.as_str(), r.state.as_str()))
            .collect();
        let effects = beads
            .iter()
            .filter(|b| b.has(label))
            .filter(|b| states.get(b.id.as_str()).is_some_and(|s| !is_terminal(s)))
            .filter(|b| {
                !b.blocks.is_empty()
                    && b.blocks.iter().all(|f| states.get(f.as_str()) == Some(&"LANDED"))
            })
            .map(|b| {
                Effect::Request(Request::store_call_with_body(
                    &b.id,
                    &["close", &b.id, "--reason-file", "-", "--actor", "sentinel"],
                    &reason(&b.blocks),
                    STORE_MS,
                ))
            })
            .collect();
        Decision {
            effects,
            carry: carried.clone(),
            next_wake_ms: Some(input.now_ms + EVERY_MS),
        }
    }
}

impl Decider for Decide {
    type State = Carry;
    type Config = String;

    fn min_gap_ms(_: &String) -> u64 {
        EVERY_MS
    }

    fn configure(values: &Values) -> Result<String, String> {
        Ok(values.get("SPIRA_RED_TRACKER_LABEL")?.to_string())
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, Carry, String>) -> Decision<Carry> {
        match input.event {
            Event::Woke => self.woke(input),
            _ => Decision {
                effects: vec![],
                carry: input.carried.clone(),
                next_wake_ms: None,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use decider::Facts;

    const NOW_MS: u64 = 1_000_000;

    fn tracker(id: &str, fixes: &[&str]) -> String {
        let deps: Vec<String> = fixes
            .iter()
            .map(|f| format!(r#"{{"depends_on_id":"{f}","type":"blocks"}}"#))
            .collect();
        format!(
            r#"{{"id":"{id}","status":"open","labels":["red"],"dependencies":[{}]}}"#,
            deps.join(",")
        )
    }

    fn row(id: &str, state: &str) -> String {
        format!(r#"{{"bead_id":"{id}","state":"{state}"}}"#)
    }

    fn turn(live: &[String], beads: &[String], fixed: &[String], carried: &Carry) -> Decision<Carry> {
        let join = |v: &[String]| format!("[{}]", v.join(","));
        let facts = Facts {
            reads: [
                (ROWS.to_string(), join(live)),
                (BEADS.to_string(), join(beads)),
                (FIXES.to_string(), join(fixed)),
            ]
            .into(),
            ..Facts::default()
        };
        Decide::default().decide(&Input {
            event: &Event::Woke,
            now_ms: NOW_MS,
            facts: Ok(&facts),
            delivered: &[],
            carried,
            config: &"red".to_string(),
        })
    }

    fn asked(ids: &str) -> Carry {
        Carry { asking: ids.into() }
    }

    #[test_id(ttlpjj4)]
    #[test]
    fn a_tracker_whose_every_fix_landed_is_closed_with_the_fixes_named() {
        let d = turn(
            &[row("sp-t", "READY")],
            &[tracker("sp-t", &["sp-f1", "sp-f2"])],
            &[row("sp-f1", "LANDED"), row("sp-f2", "LANDED")],
            &asked("sp-f1,sp-f2"),
        );
        assert_eq!(d.effects.len(), 1, "{:?}", d.effects);
        let Effect::Request(close) = &d.effects[0] else { panic!("{:?}", d.effects) };
        assert_eq!(
            decider::store_argv(&close.input).unwrap(),
            ["close", "sp-t", "--reason-file", "-", "--actor", "sentinel"]
        );
        assert_eq!(
            decider::store_body(&close.input).unwrap(),
            "No code change: every failure this tracker names is fixed by a landed bead (sp-f1, sp-f2)."
        );
        assert_eq!(close.key, "sp-t");
    }

    #[test_id(txi19wr)]
    #[test]
    fn a_tracker_with_a_fix_not_landed_none_or_already_closed_is_not_closed() {
        let rows = |s: &str| [row("sp-t", "READY"), row("sp-f1", s)].to_vec();
        let open = turn(&rows("WORKING"), &[tracker("sp-t", &["sp-f1"])], &[], &asked(NO_IDS));
        assert!(open.effects.is_empty(), "{:?}", open.effects);
        let none = turn(&[row("sp-t", "READY")], &[tracker("sp-t", &[])], &[], &asked(NO_IDS));
        assert!(none.effects.is_empty());
        let done = turn(
            &[],
            &[tracker("sp-t", &["sp-f1"])],
            &[row("sp-t", "LANDED"), row("sp-f1", "LANDED")],
            &asked("sp-f1"),
        );
        assert!(done.effects.is_empty());
    }

    #[test_id(tds2ven)]
    #[test]
    fn the_rows_of_fixes_the_live_rows_lack_are_asked_for_first_and_nothing_closes_until_they_are_read() {
        let d = turn(&[row("sp-t", "READY")], &[tracker("sp-t", &["sp-f1"])], &[], &Carry::default());
        assert!(d.effects.is_empty());
        assert_eq!(d.carry.asking, "sp-f1");
        assert_eq!(d.next_wake_ms, Some(NOW_MS + REREAD_MS));
    }

    #[test_id(thkb6wj)]
    #[test]
    fn with_no_label_pinned_or_a_read_that_failed_nothing_is_closed_and_the_carry_stays() {
        let facts = Facts {
            reads: [(ROWS.to_string(), "not json".to_string())].into(),
            ..Facts::default()
        };
        let carried = asked("sp-f1");
        let bad = Decide::default().decide(&Input {
            event: &Event::Woke,
            now_ms: NOW_MS,
            facts: Ok(&facts),
            delivered: &[],
            carried: &carried,
            config: &"red".to_string(),
        });
        assert!((bad.effects.is_empty(), bad.carry.clone(), bad.next_wake_ms) == (true, carried.clone(), Some(NOW_MS + EVERY_MS)));
        let unlabelled = Decide::default().decide(&Input {
            event: &Event::Woke,
            now_ms: NOW_MS,
            facts: Ok(&Facts {
                reads: [
                    (ROWS.to_string(), format!("[{}]", row("sp-t", "READY"))),
                    (BEADS.to_string(), format!("[{}]", tracker("sp-t", &["sp-f1"]))),
                    (FIXES.to_string(), format!("[{}]", row("sp-f1", "LANDED"))),
                ]
                .into(),
                ..Facts::default()
            }),
            delivered: &[],
            carried: &carried,
            config: &String::new(),
        });
        assert!(unlabelled.effects.is_empty());
    }
}
