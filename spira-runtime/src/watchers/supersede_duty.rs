//! SUPERSEDE REQUEST: the adjudication of each request. The
//! successor LANDED supersedes the bead, any other successor state lifts the hold. Each tick asks
//! the world what every manual hold reads as; the decision over that is `decide`, which does no
//! IO. The writes it calls for leave as `supersede-duty.act` effects, whose outcomes come back
//! here to be reported. Each standing request is also held on `watch/supersede-duty/<id>`.

use std::collections::{BTreeMap, BTreeSet};

use runtime::event::*;
use runtime::rows::Part;
use serde::{Deserialize, Serialize};

use crate::watch_topics::{self, Change, Published};

pub const STREAM: &str = "watch.supersede-duty";
pub const TICK: EventKindTag = "supersede-duty.tick";
pub const STATE: EventKindTag = "supersede-duty.state";
pub const FAILED: EventKindTag = "supersede-duty.failed";
pub const OBSERVE: &str = "supersede-duty.observe";
pub const ACT: &str = "supersede-duty.act";
pub const NAME: &str = "supersede-duty";
pub const ACTOR: &str = "supersede-duty";
const ROW_PARTS: &[Part] = &[
    Part::Map {
        name: "not_a_request",
        drop: &[],
    },
    Part::Field("failed"),
    Part::Map {
        name: "published",
        drop: &[],
    },
];
/// What an act effect answers when the bead became terminal under it: nothing to report.
pub const SETTLED: &str = "terminal";
/// The act's answer when every write took.
pub const DONE: &str = "done";
/// What an act effect answers when the write took but the evidence note did not.
pub const NOTE_FAILED: &str = "note-failed";
/// What an act effect answers when the lifecycle row took but the bd-side supersede did not; it is not retried.
pub const BD_FAILED: &str = "bd-failed";

const OBSERVE_DEADLINE_MS: u64 = 30_000;
const ACT_DEADLINE_MS: u64 = 10_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SupersedeDuty {
    pub interval_ms: u64,
}

/// What a bead's latest manual hold reads as.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Reading {
    /// Not read: the bead's version is one already known to hold something else.
    Skipped,
    NotARequest,
    Unreadable,
    Request {
        succ: String,
        own: String,
        succ_state: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Held {
    pub id: String,
    pub version: String,
    pub reading: Reading,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub held: Vec<Held>,
}

/// Carried between ticks, as the body of the latest `supersede-duty.state`: the version at which a
/// bead was read as holding something other than a request, the beads whose failure was
/// already reported, and what is held on the broker.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub not_a_request: BTreeMap<String, String>,
    pub failed: BTreeSet<String>,
    pub published: Published,
}

/// What the observe is asked: the versions it need not read again, and the carried topics.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Asked {
    pub known: BTreeMap<String, String>,
    pub watch: String,
}

/// A state body is the whole carry; the bare map of versions is how it was written before.
#[derive(Deserialize)]
#[serde(untagged)]
enum Stored {
    Bare(BTreeMap<String, String>),
    Whole(Carry),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Verb {
    Unhold,
    Supersede,
}

/// One write: `note` is the evidence left on the bead, `fail` the reason held on its topic when
/// it did not take.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Act {
    pub id: String,
    pub succ: String,
    pub verb: Verb,
    pub note: String,
    pub done: String,
    pub fail: String,
}

/// The leading capitals of a state read: `LANDED`, and not the words after it.
pub fn terminal(state: &str) -> bool {
    let head: String = state.chars().take_while(char::is_ascii_uppercase).collect();
    matches!(head.as_str(), "LANDED" | "SUPERSEDED" | "DROPPED" | "DONE")
}

/// The successor named by the bead's standing supersede-request, read from its history rows;
/// `Ok(None)` when its latest operator hold is anything else, `Err` when the rows are unreadable.
pub fn request_in(history: &str) -> Result<Option<String>, String> {
    let rows: Vec<serde_json::Value> =
        serde_json::from_str(history).map_err(|e| format!("history unparsed: {e}"))?;
    let applied = |r: &serde_json::Value| {
        matches!(&r["applied"], serde_json::Value::String(s) if s == "1" || s == "true")
            || r["applied"] == 1
    };
    let mut by = None;
    for r in rows.iter().filter(|r| applied(r)) {
        let Some(hold) = r["evidence"]
            .as_str()
            .and_then(|e| serde_json::from_str::<serde_json::Value>(e).ok())
            .map(|e| e["Hold"].clone())
        else {
            continue;
        };
        if hold.as_object().is_some_and(|h| !h.is_empty())
            && matches!(
                hold["kind"].as_str().map(str::to_lowercase).as_deref(),
                Some("manual" | "operator")
            )
        {
            by = (hold["cause"] == "supersede-request")
                .then(|| hold["detail"].as_str().unwrap_or("").to_string())
                .filter(|d| !d.is_empty());
        }
    }
    Ok(by)
}

/// The successor a record's standing manual hold names when it is a supersede-request.
pub fn request_of(manual_hold: &serde_json::Value) -> Option<String> {
    (manual_hold["cause"] == "supersede-request")
        .then(|| manual_hold["detail"].as_str().unwrap_or("").to_string())
        .filter(|d| !d.is_empty())
}

fn adjudicate(id: &str, succ: &str, own: &str, st: &str) -> Act {
    let act = |verb, fail: &str, note: String, done: String| Act {
        id: id.into(),
        succ: succ.into(),
        verb,
        note,
        done: format!("SUPERSEDE REQUEST {id}: {done}"),
        fail: fail.into(),
    };
    if succ == id {
        act(Verb::Unhold, "unhold failed", format!("supersede-request names the bead itself ({own}): a bead cannot supersede itself. Hold lifted; a merged pull request is recorded LANDED by the landing pass, not by this request."), format!("refused, the successor is the bead itself ({own}); unheld"))
    } else if st.is_empty() {
        act(Verb::Unhold, "unhold failed", format!("supersede-request by {succ} refused: no lifecycle row for {succ}. Hold lifted; the bead proceeds."), format!("refused, successor {succ} has no usable row; unheld"))
    } else if st == "LANDED" {
        act(
            Verb::Supersede,
            "supersede failed",
            format!("supersede-request confirmed: {succ} is LANDED. Superseded by {succ}."),
            format!("confirmed, superseded by LANDED {succ}"),
        )
    } else {
        act(Verb::Unhold, "unhold failed", format!("supersede-request by {succ} refused: {succ} is {st}, not LANDED. Hold lifted; the bead proceeds."), format!("refused, {succ} is {st}; unheld"))
    }
}

/// The writes a snapshot calls for, and the state to carry into the next tick.
pub fn decide(carry: &Carry, snap: &Snapshot) -> (Carry, Vec<Act>) {
    let mut c = carry.clone();
    let mut out = vec![];
    for h in &snap.held {
        if c.not_a_request.get(&h.id) == Some(&h.version) {
            continue;
        }
        match &h.reading {
            Reading::NotARequest => {
                c.not_a_request.insert(h.id.clone(), h.version.clone());
            }
            Reading::Request {
                succ,
                own,
                succ_state,
            } if !own.is_empty() && !terminal(own) => {
                out.push(adjudicate(&h.id, succ, own, succ_state))
            }
            _ => {}
        }
    }
    (c, out)
}

fn will_retry(id: &str, fail: &str) -> String {
    format!("SUPERSEDE REQUEST {id}: {fail} — will retry")
}

/// The pass's topics over `decide`'s writes: a request's condition holds while the observe still
/// finds it, which is while `decide` calls for its write. It reads as the successor line, or as
/// the failure once one is carried. A hold that could not be read this pass is not a request gone.
pub fn topics(
    carry: &Carry,
    snap: &Snapshot,
    acts: &[Act],
    now_ms: u64,
) -> (Published, Option<Change>) {
    let mut conditions: BTreeMap<String, String> = acts
        .iter()
        .map(|a| {
            let line = if carry.failed.contains(&a.id) {
                will_retry(&a.id, &a.fail)
            } else {
                format!("SUPERSEDE REQUEST {}: successor {}", a.id, a.succ)
            };
            (a.id.clone(), line)
        })
        .collect();
    for h in snap
        .held
        .iter()
        .filter(|h| h.reading == Reading::Unreadable)
    {
        if let Some(held) = carry.published.get(&h.id) {
            conditions.insert(h.id.clone(), held.text.clone());
        }
    }
    watch_topics::settle(NAME, &carry.published, conditions, now_ms)
}

/// Whether an act's outcome is the bead's first failure, and what it reports once: how a request
/// was adjudicated, after any write that took only in part and is not retried.
pub fn settle(carry: &Carry, act: &Act, outcome: Result<&str, ()>) -> (bool, Vec<String>) {
    match outcome {
        Err(()) => (!carry.failed.contains(&act.id), vec![]),
        Ok(SETTLED) => (false, vec![]),
        Ok(detail) => {
            let mut said = vec![];
            let failed = |flag: &str| detail.split(' ').any(|f| f == flag);
            if failed(BD_FAILED) {
                said.push(format!("SUPERSEDE REQUEST {}: lifecycle row SUPERSEDED but bd supersede failed (not retried)", act.id));
            }
            if failed(NOTE_FAILED) {
                said.push(format!("NOTE FAILED {}: {}", act.id, act.note));
            }
            if detail == DONE || !said.is_empty() {
                said.push(act.done.clone());
            }
            (false, said)
        }
    }
}

fn stored(body: &str) -> Option<Carry> {
    match serde_json::from_str(body).ok()? {
        Stored::Bare(not_a_request) => Some(Carry {
            not_a_request,
            ..Carry::default()
        }),
        Stored::Whole(carry) => Some(carry),
    }
}

#[cfg(test)]
mod stored_tests {
    use super::*;

    #[test_id(tyhcpuz)]
    #[test]
    fn a_state_row_written_as_a_bare_map_still_reads() {
        let carry = stored(r#"{"sp-old":"3"}"#).expect("bare map reads");
        assert_eq!(
            carry.not_a_request.get("sp-old").map(String::as_str),
            Some("3")
        );
        assert!(carry.failed.is_empty());
    }

    #[test_id(t4imqt1)]
    #[test]
    fn a_whole_state_row_reads_as_written() {
        let whole = Carry {
            not_a_request: BTreeMap::from([("a".into(), "1".into())]),
            failed: BTreeSet::from(["b".into()]),
            ..Carry::default()
        };
        assert_eq!(stored(&serde_json::to_string(&whole).unwrap()), Some(whole));
    }
}

impl SupersedeDuty {
    pub fn registration(self) -> Registration {
        Registration::new(NAME, self).with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("supersede-duty/boot", STREAM, EventKind::new(TICK, ""))
    }

    fn carry(view: &Projection, stream: &StreamKey) -> Carry {
        let events = view.events(stream);
        let mut carry = events
            .iter()
            .rev()
            .find(|e| e.kind.tag == STATE)
            .and_then(|e| stored(&e.kind.body))
            .unwrap_or_default();
        carry.failed.extend(
            events
                .iter()
                .filter(|e| e.kind.tag == FAILED)
                .map(|e| e.kind.body.clone()),
        );
        carry
    }

    fn state(carry: &Carry) -> Command {
        Command::Emit(EventKind::new(
            STATE,
            &serde_json::to_string(carry).unwrap_or_default(),
        ))
    }

    /// The effect request an outcome event answers: its spec's name and input.
    fn request_of(view: &Projection, ev: &Event) -> Option<(String, String)> {
        let cause = ev.cause.as_ref()?;
        let req = view
            .events(&ev.stream)
            .iter()
            .rev()
            .find(|e| &e.id == cause && e.kind.tag == EFFECT_REQUESTED)?;
        let body = serde_json::from_str::<serde_json::Value>(&req.kind.body).ok()?;
        Some((
            body["spec"]["name"].as_str()?.to_string(),
            body["spec"]["input"].as_str()?.to_string(),
        ))
    }
}

impl Handler for SupersedeDuty {
    fn interests(&self) -> &[EventKindTag] {
        &[TICK, EFFECT_SUCCEEDED, EFFECT_FAILED, EFFECT_TIMED_OUT]
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        if ev.stream.0 != STREAM {
            return vec![];
        }
        let carry = Self::carry(view, &ev.stream);
        if ev.kind.tag == TICK {
            let asked = Asked {
                known: carry.not_a_request.clone(),
                watch: watch_topics::carried(NAME, &carry.published),
            };
            let input = serde_json::to_string(&asked).unwrap_or_default();
            return vec![
                Command::Probe(EffectSpec::probe(OBSERVE, input, OBSERVE_DEADLINE_MS)),
                Command::Timer {
                    at: ev.at + self.interval_ms,
                    kind: EventKind::new(TICK, ""),
                },
            ];
        }
        if ev.kind.tag == EFFECT_TIMED_OUT {
            if let Some(again) = watch_topics::again(view, ev, &carry.published) {
                return vec![Command::Effect(again)];
            }
        }
        let Some((name, input)) = Self::request_of(view, ev) else {
            return vec![];
        };
        match name.as_str() {
            OBSERVE if ev.kind.tag == EFFECT_SUCCEEDED => {
                let Ok(snap) = serde_json::from_str::<Snapshot>(&ev.kind.body) else {
                    return vec![];
                };
                let (mut next, out) = decide(&carry, &snap);
                let (published, change) = topics(&carry, &snap, &out, ev.at);
                next.published = published;
                ctx.event()
                    .set("supersede_duty.held", snap.held.len() as u64);
                let mut cmds = vec![];
                if next != carry {
                    cmds.push(Self::state(&next));
                }
                for a in out {
                    let input = serde_json::to_string(&a).unwrap_or_default();
                    cmds.push(Command::Effect(EffectSpec::keyed(
                        ACT,
                        format!("{NAME}:act:{:016x}", runtime::event::fnv1a(&input)),
                        input,
                        ACT_DEADLINE_MS,
                    )));
                }
                if let Some(change) = change {
                    cmds.extend(
                        watch_topics::effects(change, ev.at)
                            .into_iter()
                            .map(Command::Effect),
                    );
                }
                cmds
            }
            ACT => {
                let Ok(act) = serde_json::from_str::<Act>(&input) else {
                    return vec![];
                };
                let outcome = if ev.kind.tag == EFFECT_SUCCEEDED {
                    Ok(ev.kind.body.as_str())
                } else {
                    Err(())
                };
                let (first_failure, said) = settle(&carry, &act, outcome);
                let mut cmds = vec![];
                if first_failure {
                    let mut next = carry.clone();
                    next.failed.insert(act.id.clone());
                    cmds.push(Command::Emit(EventKind::new(FAILED, &act.id)));
                    cmds.push(Self::state(&next));
                }
                cmds.extend(
                    said.iter()
                        .map(|line| Command::Effect(watch_topics::report(NAME, line, ev.at))),
                );
                if outcome.is_err() {
                    cmds.push(Command::Due {
                        at: ev.at + self.interval_ms,
                    });
                }
                cmds
            }
            _ => vec![],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(id: &str, succ: &str, own: &str, st: &str) -> Held {
        Held {
            id: id.into(),
            version: "3".into(),
            reading: Reading::Request {
                succ: succ.into(),
                own: own.into(),
                succ_state: st.into(),
            },
        }
    }

    fn only_act(out: &[Act]) -> &Act {
        match out {
            [a] => a,
            other => panic!("{other:?}"),
        }
    }

    #[test_id(t5w3qzr)]
    #[test]
    fn a_landed_successor_supersedes_and_any_other_state_lifts_the_hold() {
        let go = |succ: &str, st: &str| {
            decide(
                &Carry::default(),
                &Snapshot {
                    held: vec![request("sp-a", succ, "WORKING", st)],
                },
            )
            .1
        };
        let verb = |succ: &str, st: &str| only_act(&go(succ, st)).verb;
        assert_eq!(verb("sp-b", "LANDED"), Verb::Supersede);
        assert!(only_act(&go("sp-b", "WORKING"))
            .note
            .contains("sp-b is WORKING, not LANDED"));
        assert_eq!(verb("sp-b", "WORKING"), Verb::Unhold);
        assert!(only_act(&go("sp-b", ""))
            .note
            .contains("no lifecycle row for sp-b"));
        assert_eq!(verb("sp-a", "WORKING"), Verb::Unhold);
    }

    #[test_id(towcnli)]
    #[test]
    fn the_latest_operator_hold_decides_whether_a_request_stands() {
        let hold = |kind: &str, cause: &str, detail: &str, applied: &str| {
            format!(
                r#"{{"applied":"{applied}","evidence":"{{\"Hold\":{{\"kind\":\"{kind}\",\"cause\":\"{cause}\",\"detail\":\"{detail}\"}}}}"}}"#
            )
        };
        let rows = |hs: &[String]| format!("[{}]", hs.join(","));
        assert_eq!(
            request_in(&rows(&[hold("manual", "supersede-request", "sp-b", "1")])),
            Ok(Some("sp-b".into()))
        );
        assert_eq!(
            request_in(&rows(&[
                hold("manual", "supersede-request", "sp-b", "1"),
                hold("manual", "ask", "q", "1")
            ])),
            Ok(None)
        );
        assert_eq!(
            request_in(&rows(&[
                hold("manual", "supersede-request", "sp-b", "1"),
                hold("wait", "x", "y", "1")
            ])),
            Ok(Some("sp-b".into())),
            "other kinds of hold do not displace it"
        );
        assert_eq!(
            request_in(&rows(&[hold(
                "Operator",
                "supersede-request",
                "sp-b",
                "true"
            )])),
            Ok(Some("sp-b".into()))
        );
        assert_eq!(
            request_in(&rows(&[hold("manual", "supersede-request", "sp-b", "0")])),
            Ok(None),
            "an unapplied event is not a hold"
        );
        assert!(request_in("not json").is_err());
    }

    #[test_id(t6tj3kx)]
    #[test]
    fn a_bead_already_terminal_or_without_a_row_is_left_alone() {
        for own in ["", "LANDED", "SUPERSEDED x", "DROPPED"] {
            assert!(
                decide(
                    &Carry::default(),
                    &Snapshot {
                        held: vec![request("sp-a", "sp-b", own, "LANDED")]
                    }
                )
                .1
                .is_empty(),
                "{own:?}"
            );
        }
        assert!(
            terminal("LANDED (tip abc)") && !terminal("LANDEDX1") && !terminal("REWORK"),
            "only the leading capitals count"
        );
    }

    #[test_id(tnm9fsy)]
    #[test]
    fn a_hold_read_as_something_else_is_not_read_again_until_its_version_moves() {
        let other = |v: &str| Snapshot {
            held: vec![Held {
                id: "sp-a".into(),
                version: v.into(),
                reading: Reading::NotARequest,
            }],
        };
        let (c, _) = decide(&Carry::default(), &other("1"));
        let again = Snapshot {
            held: vec![request("sp-a", "sp-b", "WORKING", "LANDED")],
        };
        assert!(decide(
            &c,
            &Snapshot {
                held: vec![Held {
                    version: "1".into(),
                    ..again.held[0].clone()
                }]
            }
        )
        .1
        .is_empty());
        assert!(
            !decide(&c, &again).1.is_empty(),
            "a new version is read afresh"
        );
    }

    #[test_id(t5atliq)]
    #[test]
    fn an_unreadable_hold_says_nothing_and_is_read_again_next_tick() {
        let held = |id: &str, reading| Held {
            id: id.into(),
            version: "1".into(),
            reading,
        };
        let snap = Snapshot {
            held: vec![
                held("sp-a", Reading::Unreadable),
                held("sp-b", Reading::Skipped),
            ],
        };
        let (c, out) = decide(&Carry::default(), &snap);
        assert!(out.is_empty() && c == Carry::default(), "{c:?} {out:?}");
    }

    #[test_id(t500qo3)]
    #[test]
    fn a_write_that_fails_is_a_first_failure_once() {
        let snap = Snapshot {
            held: vec![request("sp-a", "sp-b", "WORKING", "LANDED")],
        };
        let (_, out) = decide(&Carry::default(), &snap);
        assert_eq!(
            settle(&Carry::default(), only_act(&out), Err(())),
            (true, vec![])
        );
        assert_eq!(
            settle(&Carry::default(), only_act(&out), Ok(SETTLED)),
            (false, vec![])
        );
        let c = Carry {
            failed: ["sp-a".to_string()].into(),
            ..Carry::default()
        };
        assert_eq!(settle(&c, only_act(&out), Err(())), (false, vec![]));
        let (_, retry) = decide(&c, &snap);
        assert_eq!(retry.len(), 1, "{retry:?}");
    }

    #[test_id(tx7421l)]
    #[test]
    fn a_write_that_took_only_in_part_is_reported() {
        let (_, out) = decide(
            &Carry::default(),
            &Snapshot {
                held: vec![request("sp-a", "sp-b", "WORKING", "LANDED")],
            },
        );
        let (retry, said) = settle(
            &Carry::default(),
            only_act(&out),
            Ok(&format!("{BD_FAILED} {NOTE_FAILED}")),
        );
        assert!(!retry);
        assert!(
            said[0].ends_with("bd supersede failed (not retried)")
                && said[1].starts_with("NOTE FAILED sp-a: "),
            "{said:?}"
        );
        assert_eq!(said.len(), 3, "and then how it was adjudicated: {said:?}");
    }

    #[test_id(tumegsx)]
    #[test]
    fn a_failed_act_is_tried_again_at_the_failure_plus_the_interval_and_not_before() {
        let world = serde_json::to_string(&Snapshot {
            held: vec![request("sp-a", "sp-b", "WORKING", "LANDED")],
        })
        .unwrap();
        let mut rig = crate::watchers::due_rig(
            SupersedeDuty {
                interval_ms: 60_000,
            }
            .registration(),
            60_000,
        )
        .double(OBSERVE, move |_| Ok(world.clone()))
        .double(ACT, |_| Err("store down".into()));
        let (_, stream, kind) = SupersedeDuty::boot();
        rig.tick(stream, kind).unwrap();
        assert_eq!(crate::watchers::asked_for(&rig, ACT), 1);
        rig.advance(59_999).unwrap();
        assert_eq!(
            crate::watchers::asked_for(&rig, OBSERVE),
            1,
            "not before the interval"
        );
        rig.advance(1).unwrap();
        assert_eq!(crate::watchers::asked_for(&rig, OBSERVE), 2);
    }
}
