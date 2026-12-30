//! HOLD LIFT: a `wait` hold whose recorded time has passed is lifted, unless the no-progress
//! breaker has tripped for its bead. The live waits and the history of the bead being swept
//! arrive as facts; the step is the `unhold` of the first elapsed wait of a finished sweep.

use decider::{Arg, Ask, Asked, Decider, Decision, Effect, Event, Input, Outcome, Request, Row, Values};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::row_hysteresis::{self as hysteresis, Keep, Limits, Reading};

pub const NAME: &str = "hold-lift";
const WAITS: &str = "waits";
const HISTORY: &str = "history";
const CLAIMS_KEY: &str = "SPIRA_NO_PROGRESS_BREAKER_CLAIMS";
const WINDOW_KEY: &str = "SPIRA_NO_PROGRESS_BREAKER_WINDOW_MINUTES";
/// What stands for no bead in the read of a history while no sweep is running.
const NO_BEAD: &str = "none";
const ACTOR: &str = "reconciler";
const SNOOZE_PREFIX: &str = "snooze-until:";
const CHECKPOINT_PREFIX: &str = "checkpoint-until:";
/// Who places the snooze that ends a session which moved nothing.
const NO_PROGRESS_ACTOR: &str = "dwarf";
const TERMINAL_STATES: [&str; 4] = ["LANDED", "SUPERSEDED", "DROPPED", "DONE"];
const ROW: hysteresis::Row = hysteresis::Row {
    name: NAME,
    resource: "holds",
    verb: "lift-wait",
    frees: false,
};

/// What this row reads besides the limits every row reads: how many no-progress exits inside
/// what window trip the breaker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub limits: Limits,
    pub claims: usize,
    pub window_secs: u64,
}

#[derive(Clone, Debug)]
pub struct Decide {
    asks: Vec<Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        Decide {
            asks: vec![
                Ask::read(
                    WAITS,
                    ["list", "--hold", "wait", "--live"].map(Arg::text).to_vec(),
                ),
                Ask::read(
                    HISTORY,
                    vec![
                        Arg::text("history"),
                        Arg::carried("/cursor", NO_BEAD), // not a path: a JSON pointer into the carry
                        Arg::text("--machine"),
                        Arg::text("bead"),
                    ],
                ),
            ],
        }
    }
}

/// A wait whose recorded time has passed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Elapsed {
    pub bead: String,
    pub until: u64,
}

/// A sweep of the live waits, one bead's history a turn.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sweep {
    /// The beads still to read, the one the next turn is given the history of first.
    pub pending: Vec<String>,
    pub found: Vec<Elapsed>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub keep: Keep,
    pub sweep: Option<Sweep>,
    /// The bead whose history the next turn is given, or [`NO_BEAD`].
    pub cursor: String,
}

impl Default for Carry {
    fn default() -> Self {
        Carry {
            keep: Keep::default(),
            sweep: None,
            cursor: NO_BEAD.to_string(),
        }
    }
}

fn text(v: &Value, k: &str) -> Option<String> {
    match v.get(k).filter(|x| !x.is_null())? {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn epoch(v: &Value, k: &str) -> Option<u64> {
    text(v, k)?
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|f| *f >= 0.0)
        .map(|f| f as u64)
}

fn snooze_until(reason: &str) -> Option<u64> {
    let rest = reason
        .strip_prefix(SNOOZE_PREFIX)
        .or_else(|| reason.strip_prefix(CHECKPOINT_PREFIX))?;
    rest.split_whitespace().next()?.parse().ok()
}

fn bead_ids(listed: &str) -> Result<Vec<String>, String> {
    let v: Value = serde_json::from_str(listed.trim())
        .map_err(|e| format!("spira-lc list: not JSON: {e}"))?;
    let rows = v.as_array().ok_or("spira-lc list: not a JSON array")?;
    Ok(rows.iter().filter_map(|r| text(r, "bead_id")).collect())
}

/// The events of `history` that were applied, each with its evidence read as an object.
fn applied(history: &str) -> Result<Vec<(Value, Value)>, String> {
    let v: Value = serde_json::from_str(history.trim())
        .map_err(|e| format!("spira-lc history: not JSON: {e}"))?;
    let events = v.as_array().ok_or("spira-lc history: not a JSON array")?;
    Ok(events
        .iter()
        .filter(|e| !text(e, "applied").is_some_and(|a| a == "0" || a == "false"))
        .map(|e| {
            let evidence = match e.get("evidence").filter(|x| !x.is_null()) {
                Some(Value::String(s)) => serde_json::from_str::<Value>(s).unwrap_or(Value::Null),
                Some(other) => other.clone(),
                None => Value::Null,
            };
            let name = text(e, "event").unwrap_or_default();
            let body = evidence.get(&name).cloned().unwrap_or(Value::Null);
            (e.clone(), body)
        })
        .collect())
}

fn kind_is(body: &Value, kind: &str) -> bool {
    text(body, "kind").is_some_and(|k| k.eq_ignore_ascii_case(kind))
}

/// True when the last applied event left the bead in a terminal state: the machine refuses every
/// unhold there, so a hold it still lists is not this row's to lift.
fn ends_terminal(history: &str) -> Result<bool, String> {
    Ok(applied(history)?
        .last()
        .and_then(|(e, _)| text(e, "to_state"))
        .is_some_and(|s| TERMINAL_STATES.iter().any(|t| s.eq_ignore_ascii_case(t))))
}

/// The reason of the live `wait` hold the event log says the bead holds; none when it was lifted since.
fn live_wait_detail(history: &str) -> Result<Option<String>, String> {
    let mut live = None;
    for (e, body) in applied(history)? {
        match text(&e, "event").unwrap_or_default().as_str() {
            "Hold" if kind_is(&body, "wait") => live = Some(text(&body, "detail")),
            "Unhold" if kind_is(&body, "wait") => live = None,
            _ => {}
        }
    }
    Ok(live.flatten())
}

/// When each claim that ended in a no-progress snooze since the bead's last Submit or answer
/// ended, oldest first; none while an ask on the bead is live.
fn exits(history: &str) -> Result<Vec<u64>, String> {
    let (mut ends, mut ask_live) = (Vec::new(), false);
    for (e, body) in applied(history)? {
        match text(&e, "event").unwrap_or_default().as_str() {
            "Submit" => ends.clear(),
            "Reply" | "AskWithdrawn" => {
                ends.clear();
                ask_live = false;
            }
            "Hold" if kind_is(&body, "ask") => ask_live = true,
            "Unhold" if kind_is(&body, "ask") => ask_live = false,
            "Hold"
                if kind_is(&body, "wait")
                    && text(&e, "actor").is_some_and(|a| a == NO_PROGRESS_ACTOR) =>
            {
                let detail = text(&body, "detail").unwrap_or_default();
                if snooze_until(&detail).is_some() && !detail.starts_with(CHECKPOINT_PREFIX) {
                    ends.push(epoch(&e, "at").unwrap_or(0));
                }
            }
            _ => {}
        }
    }
    Ok(if ask_live { Vec::new() } else { ends })
}

/// Whether `claims` consecutive exits ended inside `window_secs` of each other.
fn tripped(ends: &[u64], claims: usize, window_secs: u64) -> bool {
    ends.windows(claims)
        .any(|w| w[claims - 1].saturating_sub(w[0]) <= window_secs)
}

/// What the history of `bead` makes of its wait: elapsed at `now_secs` and not held back by the breaker.
fn elapsed(bead: &str, history: &str, now_secs: u64, cfg: &Config) -> Result<Option<Elapsed>, String> {
    if ends_terminal(history)? {
        return Ok(None);
    }
    let Some(until) = live_wait_detail(history)?.as_deref().and_then(snooze_until) else {
        return Ok(None);
    };
    if now_secs <= until || tripped(&exits(history)?, cfg.claims, cfg.window_secs) {
        return Ok(None);
    }
    Ok(Some(Elapsed {
        bead: bead.to_string(),
        until,
    }))
}

impl Decide {
    /// One turn of a sweep: starts one over the live waits, or reads the history of the bead it
    /// stands at. `Err` abandons it.
    fn swept(&self, input: &Input<'_, Carry, Config>) -> Result<(Option<Sweep>, String, bool), String> {
        let facts = input.facts.map_err(str::to_string)?;
        let Some(mut sweep) = input.carried.sweep.clone() else {
            let pending = bead_ids(facts.read(WAITS)?)?;
            let cursor = pending.first().cloned().unwrap_or_else(|| NO_BEAD.to_string());
            let started = !pending.is_empty();
            return Ok((
                Some(Sweep {
                    pending,
                    found: vec![],
                }),
                cursor,
                started,
            ));
        };
        let history = facts.read(HISTORY)?;
        if !sweep.pending.is_empty() {
            let bead = sweep.pending.remove(0);
            sweep
                .found
                .extend(elapsed(&bead, history, input.now_ms / 1000, input.config)?);
        }
        let more = !sweep.pending.is_empty();
        let cursor = sweep.pending.first().cloned().unwrap_or_else(|| NO_BEAD.to_string());
        Ok((Some(sweep), cursor, more))
    }

    fn woke(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let (now, limits) = (input.now_ms, &input.config.limits);
        let mut keep = input.carried.keep.clone();
        let (sweep, cursor, more) = match self.swept(input) {
            Ok(step) => step,
            Err(_) => {
                return Decision {
                    effects: vec![],
                    carry: Carry {
                        keep,
                        sweep: None,
                        cursor: NO_BEAD.to_string(),
                    },
                    next_wake_ms: input.carried.keep.next_wake_ms(now, limits),
                }
            }
        };
        if more {
            return Decision {
                effects: vec![],
                carry: Carry { keep, sweep, cursor },
                next_wake_ms: Some(now),
            };
        }
        let found = sweep.map(|s| s.found).unwrap_or_default();
        let first = found.first().cloned();
        let held: Vec<&str> = found.iter().map(|w| w.bead.as_str()).collect();
        keep.what = format!("waits elapsed and not lifted: {}", hysteresis::named(&held));
        let (effects, due) = hysteresis::advance(
            &mut keep,
            now,
            Reading::Gap(found.len() as f64),
            &ROW,
            limits,
            |_| {
                first.map(|wait| {
                    Effect::Request(Request::store_call(
                        &format!("{NAME}:{now}"),
                        &["unhold", &wait.bead, "wait", ACTOR],
                        hysteresis::CALL_DEADLINE_MS,
                    ))
                })
            },
        );
        Decision {
            effects,
            carry: Carry {
                keep,
                sweep: None,
                cursor: NO_BEAD.to_string(),
            },
            next_wake_ms: due,
        }
    }

    fn answered(&self, asked: &Asked, outcome: &Outcome, carried: &Carry) -> Decision<Carry> {
        let mut keep = carried.keep.clone();
        if hysteresis::is_raise(&asked.input) && !matches!(outcome, Outcome::Succeeded(_)) {
            keep.handoff_refused();
        }
        Decision {
            effects: vec![],
            carry: Carry { keep, ..carried.clone() },
            next_wake_ms: None,
        }
    }
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;

    fn period_ms(config: &Config) -> u64 {
        config.limits.backstop_ms
    }
    const ROWS: &'static [Row] = &[];

    fn configure(values: &Values) -> Result<Config, String> {
        let claims: usize = values.positive(CLAIMS_KEY)?;
        let window: u64 = values.positive(WINDOW_KEY)?;
        Ok(Config {
            limits: Limits::configure(values)?,
            claims,
            window_secs: window * 60,
        })
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        match input.event {
            Event::Woke => self.woke(input),
            Event::Answered { asked, outcome } => self.answered(asked, outcome, input.carried),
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
    use std::collections::BTreeMap;

    use decider::Facts;

    use super::*;
    use crate::row_hysteresis::fixture::*;

    const UNTIL: u64 = 1_000;
    const AFTER: u64 = (UNTIL + 1) * 1000;

    fn config() -> Config {
        Decide::configure(&values(&[(CLAIMS_KEY, "2"), (WINDOW_KEY, "30")])).unwrap()
    }

    fn event(name: &str, kind: &str, detail: &str, actor: &str, at: u64) -> Value {
        serde_json::json!({
            "event": name, "applied": "1", "actor": actor, "at": at.to_string(),
            "to_state": "READY",
            "evidence": { name: {"kind": kind, "detail": detail} },
        })
    }

    fn wait(until: u64) -> Value {
        event("Hold", "wait", &format!("snooze-until:{until}"), "operator", 100_000)
    }

    fn history(events: &[Value]) -> String {
        serde_json::to_string(events).unwrap()
    }

    /// The store: the live waits, and each held bead's history.
    struct Store(BTreeMap<String, String>);

    impl Store {
        fn of(beads: &[(&str, String)]) -> Store {
            Store(beads.iter().map(|(b, h)| (b.to_string(), h.clone())).collect())
        }

        fn facts(&self, cursor: &str) -> Facts {
            let waits: Vec<Value> = self.0.keys().map(|b| serde_json::json!({"bead_id": b})).collect();
            Facts {
                reads: BTreeMap::from([
                    (WAITS.into(), serde_json::to_string(&waits).unwrap()),
                    (HISTORY.into(), self.0.get(cursor).cloned().unwrap_or("[]".into())),
                ]),
                ..Facts::default()
            }
        }
    }

    fn turn(now: u64, carried: &Carry, facts: Result<&Facts, &str>) -> Decision<Carry> {
        Decide::default().decide(&Input {
            event: &Event::Woke,
            now_ms: now,
            facts,
            delivered: &[],
            carried,
            config: &config(),
        })
    }

    /// One sweep: the turns the row wakes itself for at once, until it asks to wake later.
    fn sweep(now: u64, carried: &Carry, store: &Store) -> (Decision<Carry>, Vec<Effect>, usize) {
        let (mut carried, mut effects, mut turns) = (carried.clone(), vec![], 0);
        loop {
            let d = turn(now, &carried, Ok(&store.facts(&carried.cursor)));
            turns += 1;
            effects.extend(d.effects.clone());
            carried = d.carry.clone();
            if d.next_wake_ms != Some(now) || turns > 50 {
                return (d, effects, turns);
            }
        }
    }

    fn lifted(effects: &[Effect]) -> Vec<Vec<String>> {
        calls(effects).into_iter().filter(|c| c[0] == "unhold").collect()
    }

    #[test_id(tbmiby2)]
    #[test]
    fn a_wait_whose_time_has_passed_is_lifted_once_its_history_has_been_read() {
        let store = Store::of(&[("sp-w", history(&[wait(UNTIL)]))]);
        let first = turn(AFTER, &Carry::default(), Ok(&store.facts(NO_BEAD)));
        assert!(first.effects.is_empty(), "a sweep reads before it steps");
        assert_eq!(first.carry.cursor, "sp-w");
        assert_eq!(first.next_wake_ms, Some(AFTER));
        let done = turn(AFTER, &first.carry, Ok(&store.facts("sp-w")));
        assert_eq!(lifted(&done.effects), [["unhold", "sp-w", "wait", "reconciler"]]);
        assert_eq!(done.next_wake_ms, Some(AFTER + BACKSTOP_MS));
        assert_eq!((done.carry.cursor.as_str(), done.carry.sweep), (NO_BEAD, None));
    }

    #[test_id(ttzcj8b)]
    #[test]
    fn a_wait_still_running_is_left_alone_and_so_is_one_ending_this_second() {
        let store = Store::of(&[("sp-w", history(&[wait(UNTIL)]))]);
        for now in [0, UNTIL * 1000] {
            let (d, effects, _) = sweep(now, &Carry::default(), &store);
            assert!(effects.is_empty(), "{now}");
            assert_eq!(d.carry.keep, Keep::default());
        }
    }

    #[test_id(tkztu10)]
    #[test]
    fn a_checkpoint_that_has_run_out_is_lifted_like_a_snooze() {
        let held = event("Hold", "wait", &format!("checkpoint-until:{UNTIL}"), "operator", 100_000);
        let store = Store::of(&[("sp-w", history(&[held]))]);
        let (_, effects, _) = sweep(AFTER, &Carry::default(), &store);
        assert_eq!(lifted(&effects).len(), 1);
    }

    #[test_id(t2jwcin)]
    #[test]
    fn nothing_is_lifted_while_no_wait_is_held() {
        let (d, effects, turns) = sweep(AFTER, &Carry::default(), &Store::of(&[]));
        assert!((effects.is_empty(), turns) == (true, 1));
        assert_eq!(d.carry.keep, Keep::default());
    }

    #[test_id(t8w1pnt)]
    #[test]
    fn the_sweep_reads_one_history_a_turn_and_lifts_the_first_elapsed_wait_only() {
        let store = Store::of(&[
            ("sp-a", history(&[wait(UNTIL)])),
            ("sp-b", history(&[wait(UNTIL * 100)])),
            ("sp-c", history(&[wait(UNTIL)])),
        ]);
        let (d, effects, turns) = sweep(AFTER, &Carry::default(), &store);
        assert_eq!(turns, 4);
        assert_eq!(lifted(&effects), [["unhold", "sp-a", "wait", "reconciler"]]);
        assert_eq!(d.carry.keep.steps[0].gap_before, 2.0);
    }

    #[test_id(tp0cr14)]
    #[test]
    fn a_wait_on_a_bead_that_has_ended_is_not_lifted() {
        let mut landed = wait(UNTIL);
        landed["to_state"] = "LANDED".into();
        let store = Store::of(&[("sp-w", history(&[landed]))]);
        assert!(sweep(AFTER, &Carry::default(), &store).1.is_empty());
    }

    #[test_id(tdhogqb)]
    #[test]
    fn a_wait_the_event_log_shows_lifted_or_with_no_time_is_not_lifted() {
        let unheld = event("Unhold", "wait", "", "operator", 100_001);
        let timeless = event("Hold", "wait", "waiting on a design", "operator", 100_000);
        let store = Store::of(&[
            ("sp-a", history(&[wait(UNTIL), unheld])),
            ("sp-b", history(&[timeless])),
        ]);
        assert!(sweep(AFTER, &Carry::default(), &store).1.is_empty());
    }

    #[test_id(t0m1a7m)]
    #[test]
    fn a_bead_the_no_progress_breaker_has_tripped_for_is_not_lifted() {
        let snooze = |at| event("Hold", "wait", &format!("snooze-until:{}", at + 10), "dwarf", at);
        let tripped = history(&[snooze(100), snooze(200), wait(UNTIL)]);
        let spread = history(&[snooze(100), snooze(100 + 31 * 60), wait(UNTIL)]);
        for (history, lifts) in [(tripped, false), (spread, true)] {
            let store = Store::of(&[("sp-w", history)]);
            assert_eq!(!lifted(&sweep(AFTER, &Carry::default(), &store).1).is_empty(), lifts);
        }
    }

    #[test_id(tw4a2ro)]
    #[test]
    fn a_submit_forgets_the_exits_before_it_and_a_checkpoint_is_no_exit() {
        let snooze = |at| event("Hold", "wait", &format!("snooze-until:{}", at + 10), "dwarf", at);
        let checkpoint = event("Hold", "wait", "checkpoint-until:500", "dwarf", 300);
        let submit = serde_json::json!({"event": "Submit", "applied": "1", "at": "150"});
        let store = Store::of(&[
            ("sp-a", history(&[snooze(100), submit, snooze(200), wait(UNTIL)])),
            ("sp-b", history(&[snooze(100), checkpoint, wait(UNTIL)])),
        ]);
        let (d, effects, _) = sweep(AFTER, &Carry::default(), &store);
        assert_eq!(lifted(&effects).len(), 1);
        assert_eq!(d.carry.keep.steps[0].gap_before, 2.0, "both are elapsed and neither is held back");
    }

    #[test_id(typuv3r)]
    #[test]
    fn a_read_the_store_could_not_answer_abandons_the_sweep_and_raises_nothing_however_long_it_stands() {
        let store = Store::of(&[("sp-w", history(&[wait(UNTIL)]))]);
        let started = turn(AFTER, &Carry::default(), Ok(&store.facts(NO_BEAD)));
        assert!(started.carry.sweep.is_some());
        let mut carried = started.carry;
        for now in [AFTER, AFTER + GRACE_MS, AFTER + 10 * GRACE_MS] {
            let d = turn(now, &carried, Err("store unavailable"));
            assert!(d.effects.is_empty());
            assert_eq!((d.carry.sweep.as_ref(), d.carry.cursor.as_str()), (None, NO_BEAD));
            carried = d.carry;
        }
        assert_eq!(carried.keep, Keep::default());
    }

    #[test_id(tjgnbrf)]
    #[test]
    fn steps_that_do_not_close_the_gap_are_handed_to_an_incident_at_the_handoff_count() {
        let store = Store::of(&[("sp-w", history(&[wait(UNTIL)]))]);
        let (mut carried, mut now) = (Carry::default(), AFTER);
        let (mut steps, mut raised) = (0, vec![]);
        for _ in 0..40 {
            let (d, effects, _) = sweep(now, &carried, &store);
            steps += lifted(&effects).len();
            raised.extend(incidents(&effects));
            (carried, now) = (d.carry, d.next_wake_ms.unwrap_or(now + BACKSTOP_MS));
        }
        assert_eq!(steps, HANDOFF as usize);
        assert_eq!(
            raised,
            [(
                "reconciler:hold-lift".to_string(),
                "reconciler row hold-lift: waits elapsed and not lifted: sp-w".to_string()
            )]
        );
    }

    #[test_id(t76v3rn)]
    #[test]
    fn a_lifted_wait_closes_the_gap_and_the_next_sweep_takes_no_step() {
        let store = Store::of(&[("sp-w", history(&[wait(UNTIL)]))]);
        let (stepped, _, _) = sweep(AFTER, &Carry::default(), &store);
        let (next, effects, _) = sweep(AFTER + BACKSTOP_MS, &stepped.carry, &Store::of(&[]));
        assert!(effects.is_empty());
        assert_eq!(next.carry.keep, Keep::default());
    }

    #[test_id(tcgxg2h)]
    #[test]
    fn an_incident_the_store_refused_is_raised_again() {
        let keep = Keep {
            handed_off_ms: Some(1),
            ..Keep::default()
        };
        let held = Carry {
            keep,
            ..Carry::default()
        };
        let answer = |outcome| {
            Decide::default().decide(&Input {
                event: &Event::Answered {
                    asked: Asked {
                        name: decider::STORE_CALL.into(),
                        input: Request::store_call("k", &["incidents", "raise", "{}"], 1).input,
                    },
                    outcome,
                },
                now_ms: 0,
                facts: Ok(&Facts::default()),
                delivered: &[],
                carried: &held,
                config: &config(),
            })
        };
        assert_eq!(answer(Outcome::Failed("no".into())).carry.keep.handed_off_ms, None);
        assert_eq!(answer(Outcome::Succeeded(String::new())).carry, held);
    }

    #[test_id(tyi2rv3)]
    #[test]
    fn the_breaker_keys_are_read_as_a_count_and_a_window_in_minutes_and_a_bad_one_is_refused_by_name() {
        let cfg = config();
        assert_eq!((cfg.claims, cfg.window_secs, cfg.limits), (2, 1_800, limits()));
        for (key, bad) in [(CLAIMS_KEY, "0"), (WINDOW_KEY, "x")] {
            let mut pairs = vec![(CLAIMS_KEY, "2"), (WINDOW_KEY, "30")];
            pairs.retain(|(k, _)| *k != key);
            pairs.push((key, bad));
            let why = Decide::configure(&values(&pairs)).unwrap_err();
            assert!(why.contains(key), "{why}");
        }
    }
}
