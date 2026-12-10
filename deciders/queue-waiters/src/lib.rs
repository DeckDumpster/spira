//! QUEUE WAITERS: a ready bead that blocks on a bead in the queue's pipeline carries the queue-wait
//! label and a `wait` hold until the blocker lands.

use std::collections::{BTreeMap, HashSet};

use decider::{Arg, Ask, Decider, Decision, Effect, Event, Input, Request, Values};

use crate::sentinel_pure::{is_claimable, parse_beads, Bead};
use crate::sentinel_rows::{parse_rows, LcRow};
use crate::sentinel_wire::{EVERY_MS, STORE_MS};

pub const NAME: &str = "queue-waiters";
const ROWS: &str = "rows";
const BEADS: &str = "beads";
const HOLD_TEXT: &str = "blocker certified or batched, not yet landed";

/// The queue pipeline's states: a bead blocking on one of these has to wait.
fn active_blockers(rows: &[LcRow]) -> HashSet<&str> {
    rows.iter()
        .filter(|r| matches!(r.state.as_str(), "CERTIFIED" | "IN_DELIVERY"))
        .map(|r| r.bead_id.as_str())
        .collect()
}

/// One decision per ready bead (add when it blocks on an active blocker and is not yet labelled,
/// remove when it no longer does but is), plus a remove for every labelled id the ready list does
/// not name. `true` is add.
pub fn decisions(
    active: &HashSet<&str>,
    labelled: &HashSet<&str>,
    ready: &[Bead],
) -> Vec<(bool, String)> {
    let by_id: BTreeMap<&str, &Bead> = ready.iter().map(|b| (b.id.as_str(), b)).collect();
    let mut out = vec![];
    for (id, b) in &by_id {
        let currently = labelled.contains(id);
        let want = !active.is_empty() && b.blocks.iter().any(|t| active.contains(t.as_str()));
        if want && !currently {
            out.push((true, id.to_string()));
        } else if !want && currently {
            out.push((false, id.to_string()));
        }
    }
    let mut gone: Vec<&str> = labelled
        .iter()
        .copied()
        .filter(|id| !by_id.contains_key(id))
        .collect();
    gone.sort();
    out.extend(gone.into_iter().map(|id| (false, id.to_string())));
    out
}

fn label(id: &str, label: &str, op: &str) -> Effect {
    Effect::Request(Request::store_call(
        &format!("{id}:{label}:{op}"),
        &["content", "label", op, id, label],
        STORE_MS,
    ))
}

fn unhold(id: &str) -> Effect {
    Effect::Request(Request::store_call(
        &format!("{id}:wait"),
        &["unhold", id, "wait", "sentinel"],
        STORE_MS,
    ))
}

/// The label and hold changes for `waiting_label` over the rows and beads.
pub fn changes(rows: &[LcRow], beads: &[Bead], waiting_label: &str, ready: &[Bead]) -> Vec<Effect> {
    if waiting_label.is_empty() {
        return vec![];
    }
    let labelled: Vec<&Bead> = beads.iter().filter(|b| b.has(waiting_label)).collect();
    let claimable: HashSet<&str> = labelled
        .iter()
        .filter(|b| rows.iter().any(|r| r.bead_id == b.id && is_claimable(&r.state)))
        .map(|b| b.id.as_str())
        .collect();
    let mut out = vec![];
    for (add, id) in decisions(&active_blockers(rows), &claimable, ready) {
        if add {
            out.push(label(&id, waiting_label, "add"));
            out.push(Effect::Request(Request::store_call(
                &format!("{id}:wait"),
                &["hold", &id, "wait", HOLD_TEXT, "sentinel"],
                STORE_MS,
            )));
        } else {
            out.push(label(&id, waiting_label, "remove"));
            out.push(unhold(&id));
        }
    }
    for b in labelled
        .iter()
        .filter(|b| rows.iter().any(|r| r.bead_id == b.id && r.state == "LANDED"))
    {
        out.push(label(&b.id, waiting_label, "remove"));
        out.push(unhold(&b.id));
    }
    out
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

impl Decider for Decide {
    type State = ();
    type Config = String;

    fn min_gap_ms(_: &String) -> u64 {
        EVERY_MS
    }

    fn configure(values: &Values) -> Result<String, String> {
        Ok(values.get("SPIRA_QUEUE_WAIT_LABEL")?.to_string())
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, (), String>) -> Decision<()> {
        let effects = match (input.event, input.facts) {
            (Event::Woke, Ok(facts)) => (|| {
                let rows = parse_rows(facts.read(ROWS)?)?;
                let beads = parse_beads(facts.read(BEADS)?)?;
                Ok::<_, String>(changes(&rows, &beads, input.config, &[]))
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

    fn rows(items: &[(&str, &str)]) -> Vec<LcRow> {
        items
            .iter()
            .map(|(id, state)| LcRow {
                bead_id: id.to_string(),
                state: state.to_string(),
                ..LcRow::default()
            })
            .collect()
    }

    fn bead(id: &str, labels: &[&str], blocks: &[&str]) -> Bead {
        Bead {
            id: id.into(),
            labels: labels.iter().map(|l| l.to_string()).collect(),
            blocks: blocks.iter().map(|b| b.to_string()).collect(),
            ..Bead::default()
        }
    }

    fn argvs(effects: &[Effect]) -> Vec<Vec<String>> {
        effects
            .iter()
            .filter_map(|e| match e {
                Effect::Request(r) => decider::store_argv(&r.input),
                _ => None,
            })
            .collect()
    }

    #[test_id(taet3nd)]
    #[test]
    fn a_ready_bead_blocking_on_a_queued_bead_gets_the_label_and_a_wait_hold() {
        let rs = rows(&[("sp-b", "CERTIFIED"), ("sp-a", "READY")]);
        let a = bead("sp-a", &[], &["sp-b"]);
        let ready = [a.clone()];
        let got = argvs(&changes(&rs, &[a], "queue-wait", &ready));
        assert_eq!(
            got,
            [
                vec!["content", "label", "add", "sp-a", "queue-wait"],
                vec!["hold", "sp-a", "wait", HOLD_TEXT, "sentinel"],
            ]
        );
    }

    #[test_id(t0hmdkh)]
    #[test]
    fn a_labelled_bead_whose_blocker_left_the_queue_or_that_the_ready_list_lacks_loses_label_and_hold() {
        let rs = rows(&[("sp-b", "LANDED"), ("sp-a", "READY"), ("sp-c", "READY")]);
        let a = bead("sp-a", &["queue-wait"], &["sp-b"]);
        let c = bead("sp-c", &["queue-wait"], &[]);
        let got = argvs(&changes(&rs, &[a.clone(), c], "queue-wait", &[a]));
        assert_eq!(
            got,
            [
                vec!["content", "label", "remove", "sp-a", "queue-wait"],
                vec!["unhold", "sp-a", "wait", "sentinel"],
                vec!["content", "label", "remove", "sp-c", "queue-wait"],
                vec!["unhold", "sp-c", "wait", "sentinel"],
            ]
        );
    }

    #[test_id(t6yrdn8)]
    #[test]
    fn a_labelled_bead_whose_row_landed_loses_label_and_hold_and_a_bead_with_no_row_is_left_alone() {
        let rs = rows(&[("sp-a", "LANDED")]);
        let labelled = [bead("sp-a", &["queue-wait"], &[]), bead("sp-z", &["queue-wait"], &[])];
        let got = argvs(&changes(&rs, &labelled, "queue-wait", &[]));
        assert_eq!(
            got,
            [
                vec!["content", "label", "remove", "sp-a", "queue-wait"],
                vec!["unhold", "sp-a", "wait", "sentinel"],
            ]
        );
    }

    #[test_id(t4m55hz)]
    #[test]
    fn with_no_label_pinned_nothing_is_decided_and_unreadable_facts_decide_nothing() {
        let rs = rows(&[("sp-a", "LANDED")]);
        assert!(changes(&rs, &[bead("sp-a", &["queue-wait"], &[])], "", &[]).is_empty());
        let turn = |facts: Result<&Facts, &str>| {
            Decide::default().decide(&Input {
                event: &Event::Woke,
                now_ms: NOW_MS,
                facts,
                delivered: &[],
                carried: &(),
                config: &"queue-wait".to_string(),
            })
        };
        let down = turn(Err("store down"));
        assert!(down.effects.is_empty());
        assert_eq!(down.next_wake_ms, Some(NOW_MS + EVERY_MS));
        let bad = Facts {
            reads: [(ROWS.to_string(), "not json".to_string()), (BEADS.to_string(), "[]".to_string())].into(),
            ..Facts::default()
        };
        assert!(turn(Ok(&bad)).effects.is_empty());
    }

    #[test_id(teldg83)]
    #[test]
    fn the_decider_reads_no_ready_list_so_a_labelled_claimable_bead_is_removed_and_none_is_added() {
        let facts = Facts {
            reads: [
                (ROWS.to_string(), r#"[{"bead_id":"sp-b","state":"CERTIFIED"},{"bead_id":"sp-a","state":"READY"}]"#.to_string()),
                (BEADS.to_string(), r#"[{"id":"sp-a","status":"open","labels":["queue-wait"],"dependencies":[{"depends_on_id":"sp-b","type":"blocks"}]}]"#.to_string()),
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
            config: &"queue-wait".to_string(),
        });
        assert_eq!(
            argvs(&d.effects),
            [
                vec!["content", "label", "remove", "sp-a", "queue-wait"],
                vec!["unhold", "sp-a", "wait", "sentinel"],
            ]
        );
    }
}
