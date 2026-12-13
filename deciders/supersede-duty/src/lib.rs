//! SUPERSEDE REQUEST: the adjudication of each standing supersede request. A successor LANDED
//! supersedes the bead; any other successor state lifts the hold. Each standing request is held
//! on `watch/supersede-duty/<id>`. The manual holds and the successors' states arrive as store
//! reads; each write leaves as a store call whose answer takes the next step.

use std::collections::{BTreeMap, BTreeSet};

use conditions::{resend, settle, Change, Published};
use decider::{
    store_argv, Arg, Ask, Asked, Decider, Decision, Effect, Event, Facts, Input, Outcome, Request,
    Row, Values, PUBLISH, STORE_CALL,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const NAME: &str = "supersede-duty";
pub const ACTOR: &str = "supersede-duty";
const INTERVAL_SECS: &str = "SPIRA_RUNTIME_SUPERSEDE_DUTY_SECS";
const CALL_DEADLINE_MS: u64 = 10_000;
const HELD: &str = "held";
const STATES: &str = "states";
/// A partial failure of a write that took: the bd-side supersede, which is not retried.
pub const BD_FAILED: &str = "bd-failed";
/// A partial failure of a write that took: the evidence note.
pub const NOTE_FAILED: &str = "note-failed";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub interval_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Verb {
    Unhold,
    Supersede,
}

/// One adjudication: `note` is the evidence left on the bead, `done` what is reported once it is
/// written, `fail` the reason held on its topic when the write did not take, and `flags` the
/// later steps that did not take.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Act {
    pub id: String,
    pub succ: String,
    pub verb: Verb,
    pub note: String,
    pub done: String,
    pub fail: String,
    #[serde(default)]
    pub flags: Vec<String>,
}

/// Carried between turns: the version at which a bead was read as holding something other than a
/// request, the beads whose failure was already reported, what is held on the broker, the ids
/// whose states the next turn reads, and the writes under way.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub not_a_request: BTreeMap<String, String>,
    pub failed: BTreeSet<String>,
    pub published: Published,
    /// Absent only in a carry journaled before it was kept: the store read that takes it as an
    /// argument is refused until a turn writes it.
    pub ids: Option<String>,
    pub acting: BTreeMap<String, Act>,
}

pub struct Decide {
    asks: Vec<Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        Decide {
            asks: vec![
                Ask::read(
                    HELD,
                    ["list", "--live", "--hold", "manual"]
                        .map(Arg::text)
                        .to_vec(),
                ),
                Ask::read(
                    STATES,
                    vec![
                        Arg::text("list"),
                        Arg::text("--bare"),
                        Arg::text("--ids"),
                        Arg::carried("/ids", ""), // not a path: a JSON pointer into the carry
                    ],
                ),
            ],
        }
    }
}

/// The leading capitals of a state read: `LANDED`, and not the words after it.
fn terminal(state: &str) -> bool {
    let head: String = state.chars().take_while(char::is_ascii_uppercase).collect();
    matches!(head.as_str(), "LANDED" | "SUPERSEDED" | "DROPPED" | "DONE")
}

/// The successor a record's standing manual hold names when it is a supersede-request.
fn request_of(manual_hold: &Value) -> Option<String> {
    (manual_hold["cause"] == "supersede-request")
        .then(|| manual_hold["detail"].as_str().unwrap_or("").to_string())
        .filter(|d| !d.is_empty())
}

fn text(v: &Value) -> String {
    v.as_str()
        .map(str::to_string)
        .unwrap_or_else(|| v.to_string())
}

fn rows(fact: &str, printed: &str) -> Result<Vec<Value>, String> {
    serde_json::from_str(printed).map_err(|e| format!("{fact} unparsed: {e}"))
}

/// A held bead: its id, its version, and the successor its request names with its own state, or
/// none when its hold is no request.
struct Held {
    id: String,
    version: String,
    request: Option<(String, String)>,
    /// It holds an operator ask, under which the machine refuses `Supersede`.
    asked: bool,
}

/// `list` prints `holds` as JSON text. Unreadable is an error, never "no ask".
fn asked(id: &str, row: &Value) -> Result<bool, String> {
    let holds: Vec<String> = row["holds"]
        .as_str()
        .and_then(|s| serde_json::from_str(s).ok())
        .ok_or_else(|| format!("{id}: holds is not a JSON array: {}", row["holds"]))?;
    Ok(holds.iter().any(|h| h == "ask"))
}

fn held(printed: &str) -> Result<Vec<Held>, String> {
    rows(HELD, printed)?
        .iter()
        .filter(|r| !r["bead_id"].is_null())
        .map(|r| {
            let id = text(&r["bead_id"]);
            let hold = Some(&r["manual_hold"]).filter(|m| m.is_object()).ok_or_else(|| format!("{id}: held manual but its record has no manual_hold; the store has not applied the manual_hold migration"))?;
            Ok(Held {
                asked: asked(&id, r)?,
                version: text(&r["version"]),
                request: request_of(hold)
                    .map(|succ| (succ, r["state"].as_str().unwrap_or("").to_string())),
                id,
            })
        })
        .collect()
}

fn states(printed: &str) -> Result<BTreeMap<String, String>, String> {
    Ok(rows(STATES, printed)?
        .iter()
        .filter(|r| !r["bead_id"].is_null())
        .map(|r| (text(&r["bead_id"]), text(&r["state"])))
        .collect())
}

fn adjudicate(id: &str, succ: &str, own: &str, st: &str) -> Act {
    let act = |verb, fail: &str, note: String, done: String| Act {
        id: id.into(),
        succ: succ.into(),
        verb,
        note,
        done: format!("SUPERSEDE REQUEST {id}: {done}"),
        fail: fail.into(),
        flags: vec![],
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

fn call(argv: &[&str]) -> Effect {
    Effect::Request(Request::store_call(
        &format!("{NAME}:{}", argv.join(":")),
        argv,
        CALL_DEADLINE_MS,
    ))
}

/// The first write an adjudication calls for.
fn write(act: &Act) -> Effect {
    match act.verb {
        Verb::Unhold => call(&["unhold", &act.id, "manual", ACTOR]),
        Verb::Supersede => call(&["supersede", &act.id, &act.succ, ACTOR]),
    }
}

/// What a written adjudication reports once: any later step that did not take, then how the
/// request was adjudicated.
pub fn said(act: &Act) -> Vec<String> {
    let mut out = vec![];
    if act.flags.iter().any(|f| f == BD_FAILED) {
        out.push(format!(
            "SUPERSEDE REQUEST {}: lifecycle row SUPERSEDED but bd supersede failed (not retried)",
            act.id
        ));
    }
    if act.flags.iter().any(|f| f == NOTE_FAILED) {
        out.push(format!("NOTE FAILED {}: {}", act.id, act.note));
    }
    out.push(act.done.clone());
    out
}

fn will_retry(id: &str, fail: &str) -> String {
    format!("SUPERSEDE REQUEST {id}: {fail} — will retry")
}

impl Decide {
    fn pass(
        &self,
        carry: &Carry,
        facts: &Facts,
        now_ms: u64,
    ) -> Result<(Carry, Vec<Effect>, bool), String> {
        let held = held(facts.read(HELD)?)?;
        let states = states(facts.read(STATES)?)?;
        let read: BTreeSet<&str> = carry
            .ids
            .iter()
            .flat_map(|ids| ids.split(','))
            .filter(|s| !s.is_empty())
            .collect();
        let mut next = carry.clone();
        let (mut standing, mut writes, mut unread) = (vec![], vec![], false);
        for h in held {
            if carry.not_a_request.get(&h.id) == Some(&h.version) {
                continue;
            }
            let Some((succ, own)) = h.request else {
                next.not_a_request.insert(h.id, h.version);
                continue;
            };
            if own.is_empty() || terminal(&own) {
                continue;
            }
            let act = match carry.acting.get(&h.id) {
                Some(act) => Some(act.clone()),
                None if read.contains(succ.as_str()) => {
                    let st = states.get(&succ).map_or("", String::as_str);
                    let act = adjudicate(&h.id, &succ, &own, st);
                    if h.asked && act.verb == Verb::Supersede {
                        standing.push((h.id, succ, None));
                        continue;
                    }
                    writes.push(write(&act));
                    next.acting.insert(h.id.clone(), act.clone());
                    Some(act)
                }
                None => {
                    unread = true;
                    None
                }
            };
            standing.push((h.id, succ, act));
        }
        let mut ids: BTreeSet<String> = standing.iter().map(|(_, succ, _)| succ.clone()).collect();
        ids.extend(next.acting.keys().cloned());
        next.ids = Some(ids.into_iter().collect::<Vec<_>>().join(","));
        let conditions = standing
            .into_iter()
            .map(|(id, succ, act)| {
                let line = match act {
                    Some(act) if carry.failed.contains(&id) => will_retry(&id, &act.fail),
                    _ => format!("SUPERSEDE REQUEST {id}: successor {succ}"),
                };
                (id, line)
            })
            .collect();
        let (published, change) = settle(NAME, &carry.published, conditions, now_ms);
        next.published = published;
        writes.extend(change.map(Effect::Publish));
        Ok((next, writes, unread))
    }

    /// The step after the store answered `argv` for the adjudication under way on its bead.
    fn step(
        &self,
        input: &Input<'_, Carry, Config>,
        argv: &[String],
        outcome: &Outcome,
    ) -> Option<(Carry, Vec<Effect>, Option<u64>)> {
        let carry = input.carried;
        let (verb, id) = (argv.first()?.as_str(), argv.get(1)?);
        let act = carry.acting.get(id)?.clone();
        let took = matches!(outcome, Outcome::Succeeded(_));
        let mut next = carry.clone();
        let now = input.now_ms;
        match verb {
            "unhold" | "supersede" if took => Some((
                next,
                vec![match act.verb {
                    Verb::Supersede => call(&["bd-supersede", &act.id, &act.succ]),
                    Verb::Unhold => call(&["bd-note", &act.id, &act.note, "--writer", NAME]),
                }],
                None,
            )),
            "unhold" | "supersede" => {
                next.acting.remove(id);
                let settled = act.verb == Verb::Supersede
                    && input
                        .facts
                        .ok()
                        .and_then(|f| states(f.read(STATES).ok()?).ok())
                        .and_then(|s| s.get(id).cloned())
                        .is_some_and(|s| terminal(&s));
                if settled {
                    return Some((next, vec![], None));
                }
                next.failed.insert(id.clone());
                Some((next, vec![], None))
            }
            "bd-supersede" => {
                let mut act = act;
                if !took {
                    act.flags.push(BD_FAILED.into());
                }
                let note = call(&["bd-note", &act.id, &act.note, "--writer", NAME]);
                next.acting.insert(id.clone(), act);
                Some((next, vec![note], None))
            }
            "bd-note" => {
                let mut act = act;
                if !took {
                    act.flags.push(NOTE_FAILED.into());
                }
                next.acting.remove(id);
                let said = said(&act)
                    .iter()
                    .map(|l| Effect::Publish(conditions::report(NAME, l, now)))
                    .collect();
                Some((next, said, None))
            }
            _ => None,
        }
    }

    fn lost_publish(&self, asked: &Asked, carry: &Carry) -> Option<Change> {
        let lost: Change = serde_json::from_str(&asked.input).ok()?;
        resend(&lost, &carry.published)
    }
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;
    const ROWS: &'static [Row] = &[
        Row::Map("not_a_request"),
        Row::Field("failed"),
        Row::Map("published"),
        Row::Field("ids"),
        Row::Map("acting"),
    ];

    fn min_gap_ms(config: &Config) -> u64 {
        config.interval_ms
    }

    fn configure(values: &Values) -> Result<Config, String> {
        Ok(Config {
            interval_ms: values.positive::<u64>(INTERVAL_SECS)? * 1000,
        })
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let carried = input.carried;
        let unchanged = |next_wake_ms| Decision {
            effects: vec![],
            carry: carried.clone(),
            next_wake_ms,
        };
        match input.event {
            Event::Woke => match input
                .facts
                .map_err(str::to_string)
                .and_then(|f| self.pass(carried, f, input.now_ms))
            {
                Ok((carry, effects, unread)) => Decision {
                    effects,
                    carry,
                    next_wake_ms: unread.then_some(input.now_ms),
                },
                Err(_) if carried.ids.is_none() => Decision {
                    effects: vec![],
                    carry: Carry {
                        ids: Some(String::new()),
                        ..carried.clone()
                    },
                    next_wake_ms: Some(input.now_ms),
                },
                Err(_) => unchanged(None),
            },
            Event::Answered {
                asked,
                outcome:
                    Outcome::TimedOut {
                        lost_at_restart: true,
                    },
            } if asked.name == PUBLISH => Decision {
                effects: self
                    .lost_publish(asked, carried)
                    .map(Effect::Publish)
                    .into_iter()
                    .collect(),
                carry: carried.clone(),
                next_wake_ms: None,
            },
            Event::Answered { asked, outcome } if asked.name == STORE_CALL => {
                match store_argv(&asked.input).and_then(|argv| self.step(input, &argv, outcome)) {
                    Some((carry, effects, next_wake_ms)) => Decision {
                        effects,
                        carry,
                        next_wake_ms,
                    },
                    None => unchanged(None),
                }
            }
            Event::Answered { .. } | Event::Heard { .. } => unchanged(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INTERVAL_MS: u64 = 61_000;

    fn config() -> Config {
        Config {
            interval_ms: INTERVAL_MS,
        }
    }

    /// A row of the manual-hold list: `succ` empty is a hold that is no request.
    fn hold(id: &str, version: &str, own: &str, succ: &str) -> Value {
        let cause = if succ.is_empty() {
            "review"
        } else {
            "supersede-request"
        };
        serde_json::json!({"bead_id": id, "version": version, "state": own,
            "holds": r#"["manual"]"#,
            "manual_hold": {"cause": cause, "detail": succ}})
    }

    fn facts(held: &[Value], states: &[(&str, &str)]) -> Facts {
        let states: Vec<Value> = states
            .iter()
            .map(|(id, st)| serde_json::json!({"bead_id": id, "state": st}))
            .collect();
        Facts {
            reads: [
                (HELD.to_string(), Value::from(held.to_vec()).to_string()),
                (STATES.to_string(), Value::from(states).to_string()),
            ]
            .into(),
            ..Facts::default()
        }
    }

    fn turn(
        event: &Event,
        facts: Result<&Facts, &str>,
        carried: &Carry,
        now_ms: u64,
    ) -> Decision<Carry> {
        Decide::default().decide(&Input {
            event,
            now_ms,
            facts,
            delivered: &[],
            carried,
            config: &config(),
        })
    }

    fn woke(facts: &Facts, carried: &Carry, now_ms: u64) -> Decision<Carry> {
        turn(&Event::Woke, Ok(facts), carried, now_ms)
    }

    /// The carry that has read `succ`'s state, so a request naming it is adjudicated.
    fn reading(succ: &str) -> Carry {
        Carry {
            ids: Some(succ.into()),
            ..Carry::default()
        }
    }

    fn calls(d: &Decision<Carry>) -> Vec<Vec<String>> {
        d.effects
            .iter()
            .filter_map(|e| match e {
                Effect::Request(r) if r.name == STORE_CALL => store_argv(&r.input),
                _ => None,
            })
            .collect()
    }

    fn changes(d: &Decision<Carry>) -> Vec<Change> {
        d.effects
            .iter()
            .filter_map(|e| match e {
                Effect::Publish(c) => Some(c.clone()),
                _ => None,
            })
            .collect()
    }

    fn reports(d: &Decision<Carry>) -> Vec<String> {
        changes(d)
            .into_iter()
            .filter_map(|c| c.event.map(|r| r.text))
            .collect()
    }

    fn adjudicated(own: &str, succ: &str, succ_state: &str) -> Decision<Carry> {
        let states: Vec<(&str, &str)> = [(succ, succ_state)]
            .into_iter()
            .filter(|(_, st)| !st.is_empty())
            .collect();
        woke(
            &facts(&[hold("b1", "v1", own, succ)], &states),
            &reading(succ),
            1_000,
        )
    }

    fn answered(argv: &[&str], outcome: Outcome) -> Event {
        Event::Answered {
            asked: Asked {
                name: STORE_CALL.into(),
                input: serde_json::json!({ "argv": argv }).to_string(),
            },
            outcome,
        }
    }

    fn ok() -> Outcome {
        Outcome::Succeeded(String::new())
    }

    fn failed() -> Outcome {
        Outcome::Failed("store down".into())
    }

    fn argv(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| w.to_string()).collect()
    }

    #[test_id(tacqcvu)]
    #[test]
    fn a_landed_successor_supersedes_the_bead() {
        let d = adjudicated("OPEN", "b2", "LANDED");
        assert_eq!(calls(&d), [argv(&["supersede", "b1", "b2", ACTOR])]);
        assert_eq!(d.carry.acting["b1"].verb, Verb::Supersede);
    }

    #[test_id(takrxzk)]
    #[test]
    fn a_successor_that_is_not_landed_lifts_the_hold() {
        let d = adjudicated("OPEN", "b2", "BUILDING");
        assert_eq!(calls(&d), [argv(&["unhold", "b1", "manual", ACTOR])]);
        assert!(d.carry.acting["b1"]
            .note
            .contains("is BUILDING, not LANDED"));
    }

    #[test_id(t6ipks3)]
    #[test]
    fn a_successor_with_no_row_lifts_the_hold() {
        let d = adjudicated("OPEN", "b2", "");
        assert_eq!(calls(&d), [argv(&["unhold", "b1", "manual", ACTOR])]);
        assert!(d.carry.acting["b1"].note.contains("no lifecycle row"));
    }

    #[test_id(tduof8i)]
    #[test]
    fn a_bead_naming_itself_is_refused_and_unheld() {
        let d = adjudicated("OPEN", "b1", "OPEN");
        assert_eq!(calls(&d), [argv(&["unhold", "b1", "manual", ACTOR])]);
        assert!(d.carry.acting["b1"]
            .note
            .contains("cannot supersede itself"));
    }

    #[test_id(tgn76nl)]
    #[test]
    fn a_bead_already_terminal_or_with_no_state_calls_for_no_write() {
        assert_eq!(calls(&adjudicated("OPEN", "b2", "LANDED")).len(), 1);
        for own in ["LANDED", ""] {
            let d = adjudicated(own, "b2", "LANDED");
            assert!(calls(&d).is_empty(), "{own:?}: {:?}", d.effects);
            assert!(changes(&d).is_empty());
        }
    }

    #[test_id(t5a21li)]
    #[test]
    fn a_hold_read_as_no_request_is_remembered_at_its_version_and_skipped_after() {
        let first = woke(
            &facts(&[hold("b1", "v1", "OPEN", "")], &[]),
            &Carry::default(),
            1_000,
        );
        assert_eq!(
            first.carry.not_a_request.get("b1").map(String::as_str),
            Some("v1")
        );
        let mut carry = first.carry;
        carry.ids = Some("b2".into());
        let same_version = facts(&[hold("b1", "v1", "OPEN", "b2")], &[("b2", "LANDED")]);
        assert!(calls(&woke(&same_version, &carry, 2_000)).is_empty());
        let moved = facts(&[hold("b1", "v2", "OPEN", "b2")], &[("b2", "LANDED")]);
        assert_eq!(calls(&woke(&moved, &carry, 3_000)).len(), 1);
    }

    #[test_id(tye2kbi)]
    #[test]
    fn the_terminal_states_are_the_leading_capitals() {
        for own in ["LANDED by x", "DONE", "SUPERSEDED", "DROPPED"] {
            assert!(calls(&adjudicated(own, "b2", "LANDED")).is_empty(), "{own}");
        }
        for own in ["OPEN", "Landed"] {
            assert_eq!(calls(&adjudicated(own, "b2", "LANDED")).len(), 1, "{own}");
        }
    }

    #[test_id(tarpwmr)]
    #[test]
    fn a_hold_is_a_request_only_with_the_supersede_cause_and_a_successor() {
        let raised = |cause: &str, detail: &str| {
            let row = serde_json::json!({"bead_id": "b1", "version": "v1", "state": "OPEN",
                "holds": r#"["manual"]"#, "manual_hold": {"cause": cause, "detail": detail}});
            woke(&facts(&[row], &[("b2", "LANDED")]), &reading("b2"), 1_000)
        };
        let request = raised("supersede-request", "b2");
        assert_eq!(calls(&request).len(), 1);
        for (cause, detail) in [("supersede-request", ""), ("x", "b2")] {
            let d = raised(cause, detail);
            assert!(calls(&d).is_empty(), "{cause} {detail:?}");
            assert_eq!(d.carry.not_a_request["b1"], "v1");
        }
    }

    #[test_id(tlsvw8d)]
    #[test]
    fn a_new_successor_is_held_and_read_at_once_before_the_request_is_adjudicated() {
        let world = facts(&[hold("b1", "v1", "OPEN", "b2")], &[]);
        let first = woke(&world, &Carry::default(), 1_000);
        assert!(calls(&first).is_empty());
        assert_eq!(first.carry.ids.as_deref(), Some("b2"));
        assert_eq!(first.next_wake_ms, Some(1_000));
        assert_eq!(
            changes(&first)[0].set["b1"].text,
            "SUPERSEDE REQUEST b1: successor b2"
        );
        let landed = facts(&[hold("b1", "v1", "OPEN", "b2")], &[("b2", "LANDED")]);
        let second = woke(&landed, &first.carry, 1_000);
        assert_eq!(calls(&second), [argv(&["supersede", "b1", "b2", ACTOR])]);
        assert_eq!(second.next_wake_ms, None);
        assert!(changes(&second).is_empty(), "the held line is unchanged");
        assert_eq!(
            second.carry.ids.as_deref(),
            Some("b1,b2"),
            "the bead under way is read too"
        );
    }

    #[test_id(tgz49bu)]
    #[test]
    fn a_supersede_runs_its_three_writes_in_turn_and_reports_how_it_was_adjudicated() {
        let world = facts(&[], &[]);
        let start = adjudicated("OPEN", "b2", "LANDED");
        let written = turn(
            &answered(&["supersede", "b1", "b2", ACTOR], ok()),
            Ok(&world),
            &start.carry,
            2_000,
        );
        assert_eq!(calls(&written), [argv(&["bd-supersede", "b1", "b2"])]);
        let bd = turn(
            &answered(&["bd-supersede", "b1", "b2"], ok()),
            Ok(&world),
            &written.carry,
            3_000,
        );
        let note = "supersede-request confirmed: b2 is LANDED. Superseded by b2.";
        assert_eq!(calls(&bd), [argv(&["bd-note", "b1", note, "--writer", "supersede-duty"])]);
        let noted = turn(
            &answered(&["bd-note", "b1", note, "--writer", "supersede-duty"], ok()),
            Ok(&world),
            &bd.carry,
            4_000,
        );
        assert_eq!(
            reports(&noted),
            ["SUPERSEDE REQUEST b1: confirmed, superseded by LANDED b2"]
        );
        assert!(noted.carry.acting.is_empty());
        assert_eq!(noted.next_wake_ms, None);
    }

    #[test_id(tyg8lxv)]
    #[test]
    fn an_unhold_that_took_leaves_its_note_and_reports() {
        let world = facts(&[], &[]);
        let start = adjudicated("OPEN", "b2", "BUILDING");
        let note = start.carry.acting["b1"].note.clone();
        let written = turn(
            &answered(&["unhold", "b1", "manual", ACTOR], ok()),
            Ok(&world),
            &start.carry,
            2_000,
        );
        assert_eq!(calls(&written), [argv(&["bd-note", "b1", &note, "--writer", "supersede-duty"])]);
        let noted = turn(
            &answered(&["bd-note", "b1", &note, "--writer", "supersede-duty"], ok()),
            Ok(&world),
            &written.carry,
            3_000,
        );
        assert_eq!(
            reports(&noted),
            ["SUPERSEDE REQUEST b1: refused, b2 is BUILDING; unheld"]
        );
    }

    #[test_id(tv1qzw9)]
    #[test]
    fn a_write_that_took_in_part_reports_the_part_that_did_not() {
        let world = facts(&[], &[]);
        let start = adjudicated("OPEN", "b2", "LANDED");
        let written = turn(
            &answered(&["supersede", "b1", "b2", ACTOR], ok()),
            Ok(&world),
            &start.carry,
            2_000,
        );
        let bd = turn(
            &answered(&["bd-supersede", "b1", "b2"], failed()),
            Ok(&world),
            &written.carry,
            3_000,
        );
        let note = bd.carry.acting["b1"].note.clone();
        assert_eq!(
            calls(&bd),
            [argv(&["bd-note", "b1", &note, "--writer", "supersede-duty"])],
            "the note is still left"
        );
        let noted = turn(
            &answered(&["bd-note", "b1", &note, "--writer", "supersede-duty"], failed()),
            Ok(&world),
            &bd.carry,
            4_000,
        );
        let said = reports(&noted);
        assert_eq!(said.len(), 3, "{said:?}");
        assert!(said[0].contains("bd supersede failed"));
        assert!(said[1].starts_with("NOTE FAILED b1"));
        assert_eq!(
            said[2],
            "SUPERSEDE REQUEST b1: confirmed, superseded by LANDED b2"
        );
    }

    #[test_id(tfb0em8)]
    #[test]
    fn a_failed_write_is_remembered_and_asked_again_an_interval_later() {
        let start = adjudicated("OPEN", "b2", "LANDED");
        let still = facts(
            &[hold("b1", "v1", "OPEN", "b2")],
            &[("b1", "OPEN"), ("b2", "LANDED")],
        );
        let refused = turn(
            &answered(&["supersede", "b1", "b2", ACTOR], failed()),
            Ok(&still),
            &start.carry,
            2_000,
        );
        assert!(refused.effects.is_empty());
        assert!(refused.carry.failed.contains("b1"));
        assert!(refused.carry.acting.is_empty());
        assert_eq!(refused.next_wake_ms, None);
        let again = woke(&still, &refused.carry, 2_000 + INTERVAL_MS);
        assert_eq!(calls(&again), [argv(&["supersede", "b1", "b2", ACTOR])]);
    }

    #[test_id(tunc6ns)]
    #[test]
    fn a_bead_holding_an_ask_is_not_superseded_until_the_ask_is_answered() {
        let mut asked = hold("b1", "v1", "READY", "b2");
        asked["holds"] = r#"["ask", "manual"]"#.into();
        let landed = [("b2", "LANDED")];
        let waiting = woke(&facts(&[asked], &landed), &reading("b2"), 1_000);
        assert!(calls(&waiting).is_empty());
        assert!(waiting.carry.acting.is_empty());

        let answered = facts(&[hold("b1", "v2", "READY", "b2")], &landed);
        let d = woke(&answered, &waiting.carry, 1_000 + INTERVAL_MS);
        assert_eq!(calls(&d), [argv(&["supersede", "b1", "b2", ACTOR])]);
    }

    #[test_id(tgosehk)]
    #[test]
    fn a_supersede_that_failed_because_the_bead_became_terminal_reports_nothing() {
        let start = adjudicated("OPEN", "b2", "LANDED");
        assert!(start.carry.acting.contains_key("b1"));
        let gone = facts(&[], &[("b1", "SUPERSEDED"), ("b2", "LANDED")]);
        let settled = turn(
            &answered(&["supersede", "b1", "b2", ACTOR], failed()),
            Ok(&gone),
            &start.carry,
            2_000,
        );
        assert!(settled.effects.is_empty());
        assert!(settled.carry.failed.is_empty());
        assert!(settled.carry.acting.is_empty());
        assert_eq!(settled.next_wake_ms, None);
    }

    #[test_id(t3eodom)]
    #[test]
    fn a_failed_request_reads_as_will_retry_on_its_topic() {
        let mut carry = reading("b2");
        carry.failed.insert("b1".into());
        let d = woke(
            &facts(&[hold("b1", "v1", "OPEN", "b2")], &[("b2", "LANDED")]),
            &carry,
            1_000,
        );
        assert_eq!(
            changes(&d)[0].set["b1"].text,
            "SUPERSEDE REQUEST b1: supersede failed — will retry"
        );
    }

    #[test_id(td4j8m8)]
    #[test]
    fn a_gone_request_clears_its_topic() {
        let held = adjudicated("OPEN", "b2", "BUILDING");
        assert_eq!(held.carry.published.len(), 1);
        let gone = woke(&facts(&[], &[]), &held.carry, 2_000);
        assert_eq!(changes(&gone)[0].clear, ["b1"]);
        assert!(gone.carry.published.is_empty());
    }

    #[test_id(tpvx33c)]
    #[test]
    fn a_request_whose_write_is_under_way_is_not_written_again() {
        let start = adjudicated("OPEN", "b2", "LANDED");
        assert_eq!(calls(&start).len(), 1);
        let world = facts(&[hold("b1", "v1", "OPEN", "b2")], &[("b2", "LANDED")]);
        let d = woke(&world, &start.carry, 2_000);
        assert!(calls(&d).is_empty());
        assert_eq!(d.carry.acting, start.carry.acting);
    }

    #[test_id(t1qphl6)]
    #[test]
    fn a_hold_list_without_the_manual_hold_or_facts_the_scheduler_could_not_fetch_change_nothing() {
        let held = adjudicated("OPEN", "b2", "BUILDING").carry;
        let mut bare = hold("b9", "v1", "OPEN", "b2");
        bare.as_object_mut().unwrap().remove("manual_hold");
        let unmigrated = facts(&[bare], &[]);
        for d in [
            woke(&unmigrated, &held, 5_000),
            turn(&Event::Woke, Err("store unavailable"), &held, 5_000),
        ] {
            assert!(d.effects.is_empty());
            assert_eq!(d.carry, held);
            assert_eq!(d.next_wake_ms, None);
        }
    }

    #[test_id(tcffs9v)]
    #[test]
    fn a_publish_lost_with_a_stopping_process_is_said_again_for_what_is_still_held() {
        let held = adjudicated("OPEN", "b2", "BUILDING");
        let lost = changes(&held)[0].clone();
        let answer = |lost_at_restart| {
            turn(
                &Event::Answered {
                    asked: Asked {
                        name: PUBLISH.into(),
                        input: serde_json::to_string(&lost).unwrap(),
                    },
                    outcome: Outcome::TimedOut { lost_at_restart },
                },
                Ok(&Facts::default()),
                &held.carry,
                3_000,
            )
        };
        assert_eq!(changes(&answer(true))[0].set, lost.set);
        assert!(answer(false).effects.is_empty());
    }

    #[test_id(t9toqvu)]
    #[test]
    fn the_interval_is_read_in_seconds_and_a_bad_one_is_refused_by_name() {
        assert_eq!(
            Decide::configure(&Values::of([(INTERVAL_SECS, "90")])),
            Ok(Config {
                interval_ms: 90_000
            })
        );
        assert!(Decide::configure(&Values::of([(INTERVAL_SECS, "0")]))
            .unwrap_err()
            .contains(INTERVAL_SECS));
    }

    #[test_id(tbvki3u)]
    #[test]
    fn a_carry_journaled_before_the_move_is_read_whole_and_a_turn_refused_for_its_missing_ids_writes_them(
    ) {
        let old = r#"{"not_a_request":{"b1":"v1"},"failed":["b2"],"published":{}}"#;
        let carry: Carry = serde_json::from_str(old).unwrap();
        assert_eq!(carry.not_a_request["b1"], "v1");
        assert!(carry.failed.contains("b2"));
        assert_eq!((carry.ids.as_deref(), carry.acting.len()), (None, 0));
        let refused = turn(
            &Event::Woke,
            Err("states: /ids of the carry is None, not a scalar"),
            &carry,
            7_000,
        );
        assert_eq!(refused.carry.ids.as_deref(), Some(""));
        assert_eq!(refused.next_wake_ms, Some(7_000));
        assert_eq!(
            (refused.carry.not_a_request, refused.carry.failed),
            (carry.not_a_request, carry.failed)
        );
    }
}
