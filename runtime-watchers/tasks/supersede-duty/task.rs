//! SUPERSEDE REQUEST: the adjudication of each request. The
//! successor LANDED supersedes the bead, any other successor state lifts the hold. Each tick asks
//! the world what every manual hold reads as; the decision over that is `decide`, which does no
//! IO. The writes it calls for leave as `supersede-duty.act` effects, whose outcomes come back
//! here to be reported. Each standing request is also held on `watch/supersede-duty/<id>`.

pub mod config;
mod reads;
mod row;
pub use row::{TaskRow, CLASSES};

use std::collections::{BTreeMap, BTreeSet};

use runtime::event::*;
use runtime::rows::Part;
use serde::{Deserialize, Serialize};

use task_kernel::watch_topics::{self, Change, Published};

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

/// What this task asks of the host's effects.
pub trait HostBinding: crate::Host {
    fn supersede_snapshot(&self, known: &str) -> Result<String, String>;
    fn supersede_act(&self, input: &str) -> Result<String, String>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rigs::*;
    use runtime::taskrig::TaskRig;

    fn request(id: &str, succ: &str, own: &str, succ_state: &str) -> Held {
        Held {
            id: id.into(),
            version: "v1".into(),
            reading: Reading::Request {
                succ: succ.into(),
                own: own.into(),
                succ_state: succ_state.into(),
            },
        }
    }

    fn act_for(h: Held) -> Act {
        decide(&Carry::default(), &Snapshot { held: vec![h] })
            .1
            .remove(0)
    }

    #[test_id(tacqcvu)]
    #[test]
    fn a_landed_successor_supersedes_the_bead() {
        let a = act_for(request("b1", "b2", "OPEN", "LANDED"));
        assert_eq!((a.verb, a.succ.as_str()), (Verb::Supersede, "b2"));
    }

    #[test_id(takrxzk)]
    #[test]
    fn a_successor_that_is_not_landed_lifts_the_hold() {
        let a = act_for(request("b1", "b2", "OPEN", "BUILDING"));
        assert_eq!(a.verb, Verb::Unhold);
        assert!(a.note.contains("is BUILDING, not LANDED"));
    }

    #[test_id(t6ipks3)]
    #[test]
    fn a_successor_with_no_row_lifts_the_hold() {
        let a = act_for(request("b1", "b2", "OPEN", ""));
        assert_eq!(a.verb, Verb::Unhold);
        assert!(a.note.contains("no lifecycle row"));
    }

    #[test_id(tduof8i)]
    #[test]
    fn a_bead_naming_itself_is_refused_and_unheld() {
        let a = act_for(request("b1", "b1", "OPEN", "LANDED"));
        assert_eq!(a.verb, Verb::Unhold);
        assert!(a.note.contains("cannot supersede itself"));
    }

    #[test_id(tgn76nl)]
    #[test]
    fn a_bead_already_terminal_or_unread_calls_for_no_write() {
        let snap = Snapshot {
            held: vec![
                request("b1", "b2", "LANDED", "LANDED"),
                request("b3", "b2", "", "LANDED"),
                Held {
                    id: "b4".into(),
                    version: "v".into(),
                    reading: Reading::Unreadable,
                },
                Held {
                    id: "b5".into(),
                    version: "v".into(),
                    reading: Reading::Skipped,
                },
            ],
        };
        assert!(decide(&Carry::default(), &snap).1.is_empty());
    }

    #[test_id(t5a21li)]
    #[test]
    fn a_hold_read_as_no_request_is_remembered_at_its_version_and_skipped_after() {
        let h = Held {
            id: "b1".into(),
            version: "v1".into(),
            reading: Reading::NotARequest,
        };
        let (c, _) = decide(&Carry::default(), &Snapshot { held: vec![h] });
        assert_eq!(c.not_a_request.get("b1").map(String::as_str), Some("v1"));
        let again = request("b1", "b2", "OPEN", "LANDED");
        assert!(decide(&c, &Snapshot { held: vec![again] }).1.is_empty());
    }

    #[test_id(tye2kbi)]
    #[test]
    fn the_terminal_states_are_the_leading_capitals() {
        assert!(terminal("LANDED by x"));
        assert!(terminal("DONE"));
        assert!(!terminal("OPEN"));
        assert!(!terminal("Landed"));
    }

    #[test_id(td5r9tg)]
    #[test]
    fn the_standing_request_is_the_latest_applied_manual_hold_when_it_is_a_supersede_request() {
        let row = |cause: &str, detail: &str| serde_json::json!({"applied": "1", "evidence": serde_json::json!({"Hold": {"kind": "manual", "cause": cause, "detail": detail}}).to_string()});
        let one = serde_json::json!([row("supersede-request", "b2")]).to_string();
        assert_eq!(request_in(&one), Ok(Some("b2".into())));
        let later =
            serde_json::json!([row("supersede-request", "b2"), row("other", "x")]).to_string();
        assert_eq!(request_in(&later), Ok(None));
        assert!(request_in("nope").is_err());
    }

    #[test_id(tarpwmr)]
    #[test]
    fn request_of_needs_the_cause_and_a_detail() {
        let hold = serde_json::json!({"cause": "supersede-request", "detail": "b2"});
        assert_eq!(request_of(&hold), Some("b2".into()));
        assert_eq!(
            request_of(&serde_json::json!({"cause": "supersede-request", "detail": ""})),
            None
        );
        assert_eq!(
            request_of(&serde_json::json!({"cause": "x", "detail": "b2"})),
            None
        );
    }

    #[test_id(tfb0em8)]
    #[test]
    fn a_first_failed_write_is_remembered_and_a_repeat_is_not_new() {
        let act = act_for(request("b1", "b2", "OPEN", "LANDED"));
        assert_eq!(settle(&Carry::default(), &act, Err(())), (true, vec![]));
        let mut c = Carry::default();
        c.failed.insert("b1".into());
        assert_eq!(settle(&c, &act, Err(())), (false, vec![]));
    }

    #[test_id(tktcjra)]
    #[test]
    fn a_done_write_reports_how_the_request_was_adjudicated() {
        let act = act_for(request("b1", "b2", "OPEN", "LANDED"));
        let (_, said) = settle(&Carry::default(), &act, Ok(DONE));
        assert_eq!(said, vec![act.done.clone()]);
    }

    #[test_id(tgosehk)]
    #[test]
    fn a_settled_bead_reports_nothing() {
        let act = act_for(request("b1", "b2", "OPEN", "LANDED"));
        assert_eq!(
            settle(&Carry::default(), &act, Ok(SETTLED)),
            (false, vec![])
        );
    }

    #[test_id(tv1qzw9)]
    #[test]
    fn a_write_that_took_in_part_reports_the_part_that_did_not() {
        let act = act_for(request("b1", "b2", "OPEN", "LANDED"));
        let (_, said) = settle(&Carry::default(), &act, Ok("note-failed bd-failed"));
        assert_eq!(said.len(), 3, "{said:?}");
        assert!(said[0].contains("bd supersede failed"));
        assert!(said[1].starts_with("NOTE FAILED b1"));
        assert_eq!(said[2], act.done);
    }

    #[test_id(t3eodom)]
    #[test]
    fn a_failed_request_reads_as_will_retry_on_its_topic() {
        let act = act_for(request("b1", "b2", "OPEN", "LANDED"));
        let mut c = Carry::default();
        c.failed.insert("b1".into());
        let (pub_, _) = topics(&c, &Snapshot::default(), &[act], 1000);
        assert!(pub_["b1"].text.ends_with("will retry"));
    }

    #[test_id(td4j8m8)]
    #[test]
    fn an_unreadable_hold_keeps_the_condition_it_had_and_a_gone_request_clears_it() {
        let act = act_for(request("b1", "b2", "OPEN", "LANDED"));
        let (held, _) = topics(&Carry::default(), &Snapshot::default(), &[act], 1000);
        let c = Carry {
            published: held,
            ..Carry::default()
        };
        let unreadable = Snapshot {
            held: vec![Held {
                id: "b1".into(),
                version: "v".into(),
                reading: Reading::Unreadable,
            }],
        };
        let (kept, change) = topics(&c, &unreadable, &[], 2000);
        assert!(kept.contains_key("b1") && change.is_none());
        let (gone, change) = topics(&c, &Snapshot::default(), &[], 2000);
        assert!(gone.is_empty() && change.is_some());
    }

    #[test_id(tqvfsqn)]
    #[test]
    fn a_bare_map_of_versions_reads_as_the_old_state_body() {
        let c = stored(r#"{"b1":"v1"}"#).unwrap();
        assert_eq!(c.not_a_request.get("b1").map(String::as_str), Some("v1"));
        assert!(stored("[1]").is_none());
    }

    fn rig(world: Snapshot, act: Result<&'static str, &'static str>) -> TaskRig {
        watching(
            SupersedeDuty {
                interval_ms: 60_000,
            }
            .registration(),
            OBSERVE,
            move || serde_json::to_string(&world).unwrap(),
        )
        .double(ACT, move |_| act.map(String::from).map_err(String::from))
    }

    fn acts(rig: &TaskRig) -> Vec<Act> {
        rig.requested()
            .iter()
            .filter(|q| q.name == ACT)
            .map(|q| serde_json::from_str(&q.input).unwrap())
            .collect()
    }

    #[test_id(tgyo6k0)]
    #[test]
    fn a_tick_observes_and_commands_the_write_for_a_landed_successor() {
        let mut rig = rig(
            Snapshot {
                held: vec![request("b1", "b2", "OPEN", "LANDED")],
            },
            Ok(DONE),
        );
        tick(&mut rig, STREAM, TICK);
        assert_eq!(
            acts(&rig).iter().map(|a| a.verb).collect::<Vec<_>>(),
            vec![Verb::Supersede]
        );
        assert!(publishes(&rig)
            .iter()
            .any(|p| p.to_string().contains("successor b2")));
        assert!(publishes(&rig)
            .iter()
            .any(|p| p.to_string().contains("confirmed, superseded by LANDED b2")));
    }

    #[test_id(tgcz6yx)]
    #[test]
    fn a_failed_write_is_recorded_once_and_asked_again_a_period_later() {
        let mut rig = rig(
            Snapshot {
                held: vec![request("b1", "b2", "OPEN", "LANDED")],
            },
            Err("store down"),
        );
        tick(&mut rig, STREAM, TICK);
        let failures = rig
            .journaled()
            .iter()
            .filter(|e| e.kind.tag == FAILED)
            .count();
        assert_eq!(failures, 1);
        rig.advance(60_000).unwrap();
        assert_eq!(
            rig.journaled()
                .iter()
                .filter(|e| e.kind.tag == FAILED)
                .count(),
            1
        );
        assert!(acts(&rig).len() >= 2);
    }

    #[test_id(t0ao4u5)]
    #[test]
    fn a_hold_that_is_no_request_is_not_read_again_at_the_same_version() {
        let h = Held {
            id: "b1".into(),
            version: "v1".into(),
            reading: Reading::NotARequest,
        };
        let mut rig = rig(Snapshot { held: vec![h] }, Ok(DONE));
        tick(&mut rig, STREAM, TICK);
        rig.advance(60_000).unwrap();
        let known = rig
            .requested()
            .iter()
            .rfind(|q| q.name == OBSERVE)
            .map(|q| serde_json::from_str::<Asked>(&q.input).unwrap().known)
            .unwrap();
        assert_eq!(known.get("b1").map(String::as_str), Some("v1"));
    }
}
