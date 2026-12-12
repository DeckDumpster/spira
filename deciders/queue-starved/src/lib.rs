//! QUEUE STARVED: work the queue holds back, said once while it stands. A stack-conflict marker
//! that has stood past its report age on a prerequisite still at the marked tip, and a builder
//! queue most of whose READY beads are held, are each one `queue.starved` incident event.

use std::collections::BTreeMap;

use decider::{
    Arg, Ask, Asked, Decider, Decision, Effect, Event, Input, Outcome, Request, Values,
};
use serde::{Deserialize, Serialize};

use crate::sentinel_pure::{is_claimable, parse_beads, View};
use crate::sentinel_rows::{parse_rows, LcRow};
use crate::sentinel_wire::EVERY_MS;

pub const NAME: &str = "queue-starved";
const ROWS: &str = "rows";
const BEADS: &str = "beads";
/// The fact `source-disk` publishes: each stack-conflict marker.
pub const MARKERS: &str = "stack-conflicts.read";
pub const INCIDENT: &str = "sentinel-pass.incident_event";
const KIND: &str = "queue.starved";
const DEADLINE_MS: u64 = 5_000;
const STARVED_PCT: usize = 25;
const STARVED_MIN_HELD: usize = 3;

/// What `source-disk` publishes as [`MARKERS`]: how old a marker must be to be reported, and each
/// prerequisite's marker as its recorded tip and its age in seconds.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seen {
    pub report_secs: u64,
    pub markers: BTreeMap<String, (String, u64)>,
}

/// A finding as it is remembered: what must differ for it to be asked for again.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    pub kind: String,
    pub target: String,
    /// The title without anything that changes while the finding stands, such as a marker's age.
    pub subject: String,
}

/// What is carried: the findings that stand and have been asked for.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub starved_asked: Vec<Finding>,
}

/// What the incident event's runner is handed. `cause` carries the remembered subject, so a failed
/// event can be forgotten.
#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct Write {
    kind: String,
    id: String,
    cause: String,
    subject: String,
    text: String,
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
                Ask::Published { fact: MARKERS },
            ],
        }
    }
}

/// `(dependent, prerequisite, age_secs)` for each READY or REWORK bead depending on a certified
/// prerequisite whose marker is at least `report_secs` old and names the prerequisite's tip.
pub fn stale_conflicts(v: &View, seen: &Seen) -> Vec<(String, String, u64)> {
    let mut out = vec![];
    for p in v
        .rows
        .iter()
        .filter(|r| matches!(r.state.as_str(), "CERTIFIED" | "IN_DELIVERY"))
    {
        let Some((tip, age)) = seen.markers.get(&p.bead_id) else {
            continue;
        };
        if *age < seen.report_secs || p.tip.as_ref() != Some(tip) {
            continue;
        }
        for b in v
            .beads
            .iter()
            .filter(|b| b.depends.contains(&p.bead_id))
        {
            if v.state(&b.id).is_some_and(is_claimable) {
                out.push((b.id.clone(), p.bead_id.clone(), *age));
            }
        }
    }
    out
}

/// `(held, ready, starved)` over the READY rows.
pub fn starvation(rows: &[&LcRow]) -> (usize, usize, bool) {
    let ready: Vec<&&LcRow> = rows.iter().filter(|r| r.state == "READY").collect();
    let held = ready.iter().filter(|r| !r.holds.is_empty()).count();
    (
        held,
        ready.len(),
        held >= STARVED_MIN_HELD && held * 100 > ready.len() * STARVED_PCT,
    )
}

/// The standing findings, each with the event that says it.
fn standing(now_s: i64, rows: &[LcRow], v: &View, seen: &Seen) -> Vec<(Finding, String, String)> {
    let finding = |target: &str, subject: &str| Finding {
        kind: KIND.into(),
        target: target.into(),
        subject: subject.into(),
    };
    let mut out = vec![];
    for (bead, prereq, age) in stale_conflicts(v, seen) {
        let subject =
            format!("{bead} is excluded from the ready set by a stack-conflict marker on {prereq}");
        out.push((
            finding(&bead, &subject),
            format!("{subject}, {age}s old"),
            "the marker lapses on its own; the next claim attempt re-records it if the conflict stands".to_string(),
        ));
    }
    let unparked: Vec<&LcRow> = rows
        .iter()
        .filter(|r| r.parked_until(now_s).is_none())
        .collect();
    let (held, ready, starved) = starvation(&unparked);
    if starved {
        let title = format!("{held} of {ready} READY beads are held — the builder queue is starved");
        out.push((
            finding("-", &title),
            title,
            "withdraw holds whose cause is gone: spira-lc list --hold ask".to_string(),
        ));
    }
    out
}

impl Decide {
    fn woke(&self, input: &Input<'_, Carry, ()>) -> Decision<Carry> {
        let now_ms = input.now_ms;
        let read = input.facts.map_err(str::to_string).and_then(|facts| {
            let rows = parse_rows(facts.read(ROWS)?)?;
            let beads = parse_beads(facts.read(BEADS)?)?;
            let seen: Seen = facts.published(MARKERS)?;
            let view = View::new(&beads, &rows);
            let now_s = (now_ms / 1000) as i64;
            let unparks = rows
                .iter()
                .filter_map(|r| r.parked_until(now_s))
                .filter_map(|due| u64::try_from(due.saturating_mul(1000)).ok())
                .min();
            Ok((standing(now_s, &rows, &view, &seen), seen, unparks))
        });
        let Ok((found, seen, unparks)) = read else {
            return Decision {
                effects: vec![],
                carry: input.carried.clone(),
                next_wake_ms: None,
            };
        };
        let effects = found
            .iter()
            .filter(|(f, _, _)| !input.carried.starved_asked.contains(f))
            .map(|(f, title, detail)| {
                Effect::Request(Request {
                    name: INCIDENT.into(),
                    key: format!("{}:{}:{title}", f.kind, f.target),
                    input: serde_json::to_string(&Write {
                        kind: f.kind.clone(),
                        id: f.target.clone(),
                        cause: f.subject.clone(),
                        subject: title.clone(),
                        text: detail.clone(),
                    })
                    .unwrap_or_default(),
                    deadline_ms: DEADLINE_MS,
                })
            })
            .collect();
        let young = seen
            .markers
            .values()
            .filter(|(_, age)| *age < seen.report_secs)
            .map(|(_, age)| now_ms + (seen.report_secs - age) * 1000);
        Decision {
            effects,
            carry: Carry {
                starved_asked: found.into_iter().map(|(f, _, _)| f).collect(),
            },
            next_wake_ms: young.chain(unparks).min(),
        }
    }

    /// An event that failed is forgotten, so the next turn asks for it again.
    fn answered(&self, input: &Input<'_, Carry, ()>, asked: &Asked, outcome: &Outcome) -> Decision<Carry> {
        let mut carry = input.carried.clone();
        if asked.name == INCIDENT && !matches!(outcome, Outcome::Succeeded(_)) {
            if let Ok(w) = serde_json::from_str::<Write>(&asked.input) {
                carry
                    .starved_asked
                    .retain(|f| (&f.kind, &f.target, &f.subject) != (&w.kind, &w.id, &w.cause));
            }
        }
        Decision {
            effects: vec![],
            carry,
            next_wake_ms: None,
        }
    }
}

impl Decider for Decide {
    type State = Carry;
    type Config = ();

    const WATCHES: &'static [decider::Watch] =
        &[decider::Watch::UnderTo(decider::Root::Run, "stack-conflict", 0)];

    fn min_gap_ms(_: &()) -> u64 {
        EVERY_MS
    }

    fn configure(_: &Values) -> Result<(), String> {
        Ok(())
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, Carry, ()>) -> Decision<Carry> {
        match input.event {
            Event::Woke => self.woke(input),
            Event::Answered { asked, outcome } => self.answered(input, asked, outcome),
            Event::Heard { .. } => Decision {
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

    const NOW_MS: u64 = 10_000_000;

    fn markers(report_secs: u64, pairs: &[(&str, &str, u64)]) -> String {
        serde_json::to_string(&Seen {
            report_secs,
            markers: pairs
                .iter()
                .map(|(p, t, a)| (p.to_string(), (t.to_string(), *a)))
                .collect(),
        })
        .unwrap()
    }

    fn turn_at(now_ms: u64, rows: &str, beads: &str, published: &str, carried: &Carry) -> Decision<Carry> {
        let facts = Facts {
            reads: [
                (ROWS.to_string(), rows.to_string()),
                (BEADS.to_string(), beads.to_string()),
            ]
            .into(),
            published: [(MARKERS.to_string(), published.to_string())].into(),
            ..Facts::default()
        };
        Decide::default().decide(&Input {
            event: &Event::Woke,
            now_ms,
            facts: Ok(&facts),
            delivered: &[],
            carried,
            config: &(),
        })
    }

    fn turn(rows: &str, beads: &str, published: &str, carried: &Carry) -> Decision<Carry> {
        turn_at(NOW_MS, rows, beads, published, carried)
    }

    fn events(d: &Decision<Carry>) -> Vec<(String, serde_json::Value)> {
        d.effects
            .iter()
            .filter_map(|e| match e {
                Effect::Request(r) if r.name == INCIDENT => {
                    Some((r.key.clone(), serde_json::from_str(&r.input).unwrap()))
                }
                _ => None,
            })
            .collect()
    }

    const CERTIFIED: &str = r#"[{"bead_id":"sp-p","state":"CERTIFIED","tip":"t1"},{"bead_id":"sp-d","state":"READY"}]"#;
    const DEPENDENT: &str = r#"[{"id":"sp-p"},{"id":"sp-d","dependencies":[{"depends_on_id":"sp-p","type":"related"}]}]"#;

    #[test_id(tgm4is0)]
    #[test]
    fn a_dependent_kept_out_by_an_old_marker_on_a_prerequisite_at_the_marked_tip_is_one_event() {
        let d = turn(CERTIFIED, DEPENDENT, &markers(3600, &[("sp-p", "t1", 4000)]), &Carry::default());
        let got = events(&d);
        assert_eq!(got.len(), 1, "{:?}", d.effects);
        let subject = "sp-d is excluded from the ready set by a stack-conflict marker on sp-p";
        assert_eq!(got[0].0, format!("queue.starved:sp-d:{subject}, 4000s old"));
        assert_eq!(
            got[0].1,
            serde_json::json!({
                "kind": "queue.starved", "id": "sp-d", "cause": subject,
                "subject": format!("{subject}, 4000s old"),
                "text": "the marker lapses on its own; the next claim attempt re-records it if the conflict stands"
            })
        );
    }

    #[test_id(t6rmhnd)]
    #[test]
    fn a_young_marker_one_at_another_tip_or_a_dependent_not_waiting_is_no_finding() {
        for (published, rows) in [
            (markers(3600, &[("sp-p", "t1", 3599)]), CERTIFIED),
            (markers(3600, &[("sp-p", "t0", 4000)]), CERTIFIED),
            (
                markers(3600, &[("sp-p", "t1", 4000)]),
                r#"[{"bead_id":"sp-p","state":"CERTIFIED","tip":"t1"},{"bead_id":"sp-d","state":"WORKING"}]"#,
            ),
        ] {
            assert!(events(&turn(rows, DEPENDENT, &published, &Carry::default())).is_empty(), "{published}");
        }
    }

    #[test_id(tsgsg6m)]
    #[test]
    fn a_finding_is_asked_for_once_while_it_stands_though_its_age_changes_and_again_after_it_ends() {
        let first = turn(CERTIFIED, DEPENDENT, &markers(3600, &[("sp-p", "t1", 4000)]), &Carry::default());
        let older = turn(CERTIFIED, DEPENDENT, &markers(3600, &[("sp-p", "t1", 4120)]), &first.carry);
        assert!(events(&older).is_empty());
        assert_eq!(older.carry, first.carry);
        let ended = turn(CERTIFIED, DEPENDENT, &markers(3600, &[]), &older.carry);
        assert!(events(&ended).is_empty());
        assert!(ended.carry.starved_asked.is_empty());
        let again = turn(CERTIFIED, DEPENDENT, &markers(3600, &[("sp-p", "t1", 4000)]), &ended.carry);
        assert_eq!(events(&again).len(), 1);
    }

    fn held_queue(ready: usize, held: usize) -> String {
        let rows: Vec<_> = (0..ready)
            .map(|n| {
                serde_json::json!({
                    "bead_id": format!("sp-{n}"), "state": "READY",
                    "holds": if n < held { vec!["ask"] } else { vec![] },
                })
            })
            .collect();
        serde_json::to_string(&rows).unwrap()
    }

    #[test_id(tr1i1cc)]
    #[test]
    fn a_queue_with_three_held_of_ten_ready_is_starved_and_with_two_held_or_a_quarter_it_is_not() {
        let at = |rows: &str| turn(rows, "[]", &markers(3600, &[]), &Carry::default());
        let starved = at(&held_queue(10, 3));
        let got = events(&starved);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].1["subject"], "3 of 10 READY beads are held — the builder queue is starved");
        assert_eq!(got[0].1["id"], "-");
        assert!(events(&at(&held_queue(10, 2))).is_empty());
        assert!(events(&at(&held_queue(12, 3))).is_empty());
    }

    #[test_id(tpfkt4k)]
    #[test]
    fn rows_a_manual_hold_parks_until_its_review_date_do_not_count_as_held() {
        let mut rows: Vec<serde_json::Value> = serde_json::from_str(&held_queue(10, 3)).unwrap();
        for row in rows.iter_mut().take(3) {
            row["holds"] = serde_json::json!(["manual"]);
            row["reason"] = "review-by:2999-01-01 later".into();
        }
        let d = turn(&serde_json::to_string(&rows).unwrap(), "[]", &markers(3600, &[]), &Carry::default());
        assert!(events(&d).is_empty(), "{:?}", d.effects);
    }

    #[test_id(tcdxrkj)]
    #[test]
    fn an_event_that_failed_is_forgotten_so_the_next_turn_asks_again_and_one_that_ran_is_kept() {
        let first = turn(&held_queue(10, 3), "[]", &markers(3600, &[]), &Carry::default());
        let Effect::Request(sent) = &first.effects[0] else { panic!("{:?}", first.effects) };
        let asked = Asked { name: sent.name.clone(), input: sent.input.clone() };
        let answered = |outcome| {
            Decide::default().decide(&Input {
                event: &Event::Answered { asked: asked.clone(), outcome },
                now_ms: NOW_MS,
                facts: Ok(&Facts::default()),
                delivered: &[],
                carried: &first.carry,
                config: &(),
            })
        };
        assert_eq!(answered(Outcome::Succeeded(String::new())).carry, first.carry);
        for failed in [Outcome::Failed("no".into()), Outcome::TimedOut { lost_at_restart: false }] {
            let d = answered(failed);
            assert!(d.carry.starved_asked.is_empty());
            assert_eq!(events(&turn(&held_queue(10, 3), "[]", &markers(3600, &[]), &d.carry)).len(), 1);
        }
    }

    #[test_id(tzbr271)]
    #[test]
    fn anything_unreadable_decides_nothing_and_leaves_the_findings_carried() {
        let first = turn(&held_queue(10, 3), "[]", &markers(3600, &[]), &Carry::default());
        for (rows, beads, published) in [
            ("not json".to_string(), "[]", markers(3600, &[])),
            (held_queue(10, 3), "no", markers(3600, &[])),
            (held_queue(10, 3), "[]", "no".to_string()),
        ] {
            let d = turn(&rows, beads, &published, &first.carry);
            assert!(events(&d).is_empty());
            assert_eq!(d.carry, first.carry);
        }
        let down = Decide::default().decide(&Input {
            event: &Event::Woke,
            now_ms: NOW_MS,
            facts: Err("source-disk exited"),
            delivered: &[],
            carried: &first.carry,
            config: &(),
        });
        assert_eq!((down.effects.len(), &down.carry), (0, &first.carry));
    }

    #[test_id(tbvilc8)]
    #[test]
    fn a_marker_still_short_of_its_report_age_wakes_the_decider_when_it_comes_to_it() {
        let d = turn(CERTIFIED, DEPENDENT, &markers(3600, &[("sp-p", "t1", 3500)]), &Carry::default());
        assert_eq!(d.next_wake_ms, Some(NOW_MS + 100_000));
        let none = turn(CERTIFIED, DEPENDENT, &markers(3600, &[]), &Carry::default());
        assert_eq!(none.next_wake_ms, None);
    }
}
