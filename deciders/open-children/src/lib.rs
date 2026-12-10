//! OPEN CHILDREN: a claimable bead whose own children are open and that has no work of its own
//! carries the open-children label, so the claim leaves it until they close.

use std::collections::{BTreeSet, HashSet};

use decider::{Arg, Ask, Decider, Decision, Effect, Event, Input, Request, Values};
use serde::Serialize;

use crate::sentinel_pure::{is_claimable, is_terminal, parse_beads, Bead, View, SPLIT_LABEL};
use crate::sentinel_rows::parse_rows;
use crate::sentinel_wire::EVERY_MS;

pub const NAME: &str = "open-children";
const ROWS: &str = "rows";
const BEADS: &str = "beads";
pub const LABEL: &str = "sentinel-pass.content_label";
const DEADLINE_MS: u64 = 5_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub scope: String,
    pub label: String,
}

/// What the label's runner is handed.
#[derive(Serialize)]
struct Write<'a> {
    id: &'a str,
    label: &'a str,
    op: &'a str,
}

pub struct Decide {
    asks: Vec<Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        let text = |words: &[&str]| words.iter().map(|w| Arg::text(w)).collect::<Vec<_>>();
        Decide {
            asks: vec![
                Ask::read(ROWS, text(&["list", "--live"])),
                Ask::read(
                    BEADS,
                    text(&["content", "list", "--limit", "0", "--brief", "--json"]),
                ),
            ],
        }
    }
}

fn child_open(v: &View, b: &Bead) -> bool {
    match v.state(&b.id) {
        Some(state) => !is_terminal(state),
        None if matches!(b.kind.as_str(), "epic" | "event") => !crate::sentinel_pure::is_closed(&b.status),
        None => true,
    }
}

/// Every bead with at least one open child, by its row's parent or a `parent-child` dependency.
fn open_parents<'a>(v: &View<'a>) -> HashSet<&'a str> {
    let mut out = HashSet::new();
    for b in v
        .beads
        .iter()
        .filter(|b| child_open(v, b) && !b.has(SPLIT_LABEL))
    {
        out.extend(
            b.parents
                .iter()
                .map(String::as_str)
                .filter(|p| !p.is_empty() && *p != b.id),
        );
    }
    out
}

/// `(id, op)` for each label change over the claimable beads in scope and those already labelled.
pub fn changes(v: &View, scope: &str, label: &str) -> Vec<(String, &'static str)> {
    if label.is_empty() {
        return vec![];
    }
    let in_scope = |id: &str| scope.is_empty() || v.get(id).is_some_and(|b| b.has(scope));
    let ready: Vec<&str> = v
        .rows
        .iter()
        .filter(|r| is_claimable(&r.state) && in_scope(&r.bead_id))
        .map(|r| r.bead_id.as_str())
        .collect();
    let labelled: Vec<&str> = v
        .beads
        .iter()
        .filter(|b| v.state(&b.id).is_some_and(is_claimable) && b.has(label))
        .map(|b| b.id.as_str())
        .collect();
    let labelled_set: HashSet<&str> = labelled.iter().copied().collect();
    let open = open_parents(v);
    let mut seen = BTreeSet::new();
    let mut out = vec![];
    for id in ready.into_iter().chain(labelled) {
        if id.is_empty() || !seen.insert(id) {
            continue;
        }
        let has_open = open.contains(id) && !v.has_own_work(id);
        match (has_open, labelled_set.contains(id)) {
            (true, false) => out.push((id.to_string(), "add")),
            (false, true) => out.push((id.to_string(), "remove")),
            _ => {}
        }
    }
    out
}

impl Decider for Decide {
    type State = ();
    type Config = Config;

    fn min_gap_ms(_: &Config) -> u64 {
        EVERY_MS
    }

    fn configure(values: &Values) -> Result<Config, String> {
        Ok(Config {
            scope: values.get("SPIRA_SCOPE_LABEL")?.to_string(),
            label: values.get("SPIRA_OPEN_CHILDREN_LABEL")?.to_string(),
        })
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, (), Config>) -> Decision<()> {
        let config = input.config;
        let effects = match (input.event, input.facts) {
            (Event::Woke, Ok(facts)) => (|| {
                let rows = parse_rows(facts.read(ROWS)?)?;
                let beads = parse_beads(facts.read(BEADS)?)?;
                let view = View::new(&beads, &rows);
                Ok::<_, String>(
                    changes(&view, &config.scope, &config.label)
                        .into_iter()
                        .map(|(id, op)| {
                            Effect::Request(Request {
                                name: LABEL.into(),
                                key: format!("{id}:{}:{op}", config.label),
                                input: serde_json::to_string(&Write {
                                    id: &id,
                                    label: &config.label,
                                    op,
                                })
                                .unwrap_or_default(),
                                deadline_ms: DEADLINE_MS,
                            })
                        })
                        .collect(),
                )
            })()
            .unwrap_or_default(),
            _ => vec![],
        };
        Decision {
            effects,
            carry: (),
            next_wake_ms: Some(input.now_ms + EVERY_MS),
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
            scope: "spira".into(),
            label: "has-open-children".into(),
        }
    }

    fn turn(rows: &str, beads: &str) -> Decision<()> {
        let facts = Facts {
            reads: [
                (ROWS.to_string(), rows.to_string()),
                (BEADS.to_string(), beads.to_string()),
            ]
            .into(),
            ..Facts::default()
        };
        Decide::default().decide(&Input {
            event: &Event::Woke,
            now_ms: NOW_MS,
            facts: Ok(&facts),
            delivered: &[],
            carried: &(),
            config: &config(),
        })
    }

    fn labelled(d: &Decision<()>) -> Vec<(String, serde_json::Value)> {
        d.effects
            .iter()
            .filter_map(|e| match e {
                Effect::Request(r) if r.name == LABEL => {
                    Some((r.key.clone(), serde_json::from_str(&r.input).unwrap()))
                }
                _ => None,
            })
            .collect()
    }

    const PARENT_WITH_OPEN_CHILD: &str = r#"[
        {"id":"sp-p","labels":["spira"]},
        {"id":"sp-c","labels":["spira"],"parent":"sp-p"}]"#;
    const BOTH_READY: &str = r#"[{"bead_id":"sp-p","state":"READY"},{"bead_id":"sp-c","state":"READY"}]"#;

    #[test_id(tey2dpk)]
    #[test]
    fn a_claimable_bead_with_an_open_child_and_no_work_of_its_own_is_labelled() {
        let got = labelled(&turn(BOTH_READY, PARENT_WITH_OPEN_CHILD));
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].0, "sp-p:has-open-children:add");
        assert_eq!(
            got[0].1,
            serde_json::json!({"id":"sp-p","label":"has-open-children","op":"add"})
        );
    }

    #[test_id(tiv793q)]
    #[test]
    fn the_label_comes_off_when_the_children_are_closed_and_is_left_when_it_is_right() {
        let landed = r#"[{"bead_id":"sp-p","state":"READY"},{"bead_id":"sp-c","state":"LANDED"}]"#;
        let on = r#"[{"id":"sp-p","labels":["spira","has-open-children"]},
                     {"id":"sp-c","labels":["spira"],"parent":"sp-p"}]"#;
        let got = labelled(&turn(landed, on));
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].0, "sp-p:has-open-children:remove");
        assert!(labelled(&turn(
            BOTH_READY,
            r#"[{"id":"sp-p","labels":["spira","has-open-children"]},
                {"id":"sp-c","labels":["spira"],"parent":"sp-p"}]"#
        ))
        .is_empty());
    }

    #[test_id(twiltf5)]
    #[test]
    fn a_child_waiting_for_its_parent_and_a_parent_with_work_of_its_own_are_not_labelled() {
        let split = r#"[{"id":"sp-p","labels":["spira"]},
                        {"id":"sp-c","labels":["spira","split-child"],"parent":"sp-p"}]"#;
        assert!(labelled(&turn(BOTH_READY, split)).is_empty());
        let own = r#"[{"bead_id":"sp-p","state":"REWORK","tip":"t1"},{"bead_id":"sp-c","state":"READY"}]"#;
        assert!(labelled(&turn(own, PARENT_WITH_OPEN_CHILD)).is_empty());
    }

    #[test_id(tdytlam)]
    #[test]
    fn an_empty_label_or_rows_that_could_not_be_read_label_nothing() {
        let off = Config { label: String::new(), ..config() };
        let facts = Facts {
            reads: [
                (ROWS.to_string(), BOTH_READY.to_string()),
                (BEADS.to_string(), PARENT_WITH_OPEN_CHILD.to_string()),
            ]
            .into(),
            ..Facts::default()
        };
        let d = Decide::default().decide(&Input {
            event: &Event::Woke,
            now_ms: NOW_MS,
            facts: Ok(&facts),
            delivered: &[],
            carried: &(),
            config: &off,
        });
        assert!(labelled(&d).is_empty());
        assert!(labelled(&turn("not json", PARENT_WITH_OPEN_CHILD)).is_empty());
        assert!(labelled(&turn(BOTH_READY, "no")).is_empty());
    }
}
