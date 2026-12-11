//! What `watch.mend` decides: from the store's mender-bounds answer (a declared read) and the
//! scoped stops the observe reads from files, which breaches and stop findings to log, once each
//! while they stand, and which stops to lift. Whether a stop's bead reached its state is read from
//! the bead's history, one bead a turn, the cursor naming it. A lift repeats each turn until the
//! stop is gone; its line does not.

use std::collections::BTreeSet;

use decider::{
    Arg, Ask, Decider, Decision, Effect, Event, Facts, Input, Outcome, Request, Row, Values,
};
use serde::{Deserialize, Serialize};

pub const NAME: &str = "watch.mend";
pub const STREAM: &str = "watch.mend";
pub const TICK: &str = "watch.mend.tick";
pub const STATE: &str = "watch.mend.state";
pub const OBSERVE: &str = "watch.mend.observe";
pub const LOG_APPEND: &str = "watch.mend.log_append";
pub const LIFT_STOP: &str = "watch.mend.lift_stop";
pub const EFFECTS: &[&str] = &[OBSERVE, LOG_APPEND, LIFT_STOP];
/// The least time between two ticks.
pub const CADENCE_MS: u64 = 120_000;
/// The topic of the scoped stops, overload holds and capacity pauses.
pub const STOPS_TOPIC: &str = "stop/#";

/// The store's `mend-watch --times` answer, as the decider declares the read.
pub const MEND_WATCH: &str = "mend-watch";
/// The history of the bead the cursor names, as the decider declares the read.
pub const HISTORY: &str = "history";
/// Stands for no bead in the history read while no stop's bead is being read.
const NO_BEAD: &str = "none";

pub const OBSERVE_DEADLINE_MS: u64 = 15_000;
pub const ACT_DEADLINE_MS: u64 = 5_000;
/// More mends of one bead than this in a day is a loop.
pub const MAX_MENDS_PER_DAY: u64 = 2;

/// The `--times` lines of the store's `mend-watch` answer, as epoch seconds.
pub const NEXT_DEADLINE: &str = "MEND-WATCH NEXT-DEADLINE ";
pub const NEXT_AGE_OUT: &str = "MEND-WATCH NEXT-AGE-OUT ";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Overdue {
    pub batch: String,
    pub pass: u64,
    pub suite: String,
    pub deadline: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stop {
    pub repo: String,
    pub bead: String,
    pub state: String,
    pub since: u64,
    /// Whether the bead entered `state` since the stop was set, or why that could not be read.
    pub reached: Result<bool, String>,
}

/// A scoped stop with a bead condition as the observe read it from the files: its condition, and
/// why the condition cannot be read when it cannot. Whether the bead reached its state is not
/// the observe's to say.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Standing {
    pub repo: String,
    pub bead: String,
    pub state: String,
    pub since: u64,
    pub unreadable: Option<String>,
}

/// What the observe answers: each scoped stop with a bead condition.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Standings {
    pub stops: Vec<Standing>,
}

/// One turn's view: the store's breaches and times, and the stops.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub now: u64,
    /// The earliest future deadline of a MENDING row, epoch seconds.
    pub next_deadline: Option<u64>,
    /// When a bead over the daily cap sheds its oldest counted mend, epoch seconds.
    pub next_age_out: Option<u64>,
    pub overdue: Vec<Overdue>,
    /// (bead, mends in the last 24 h).
    pub mends: Vec<(String, u64)>,
    pub stops: Vec<Stop>,
}

/// The stops of a turn as they are read: those still to read the history of, and those read.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pass {
    pub standing: Vec<Standing>,
    pub read: Vec<Stop>,
}

/// `seen := keys of this snapshot`, so a breach that clears and returns is announced again. The
/// pass and the cursor are the turn's own and are not kept.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub seeded: bool,
    pub seen: BTreeSet<String>,
    pub pass: Option<Pass>,
    /// The bead whose history the next turn is given.
    pub cursor: String,
}

impl Default for Carry {
    fn default() -> Self {
        Carry {
            seeded: false,
            seen: BTreeSet::new(),
            pass: None,
            cursor: NO_BEAD.to_string(),
        }
    }
}

/// One breach of the mender bounds: its `seen` key and its log line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Breach {
    pub key: String,
    pub line: String,
}

pub fn overdue_breach(o: &Overdue, now: u64) -> Breach {
    let (batch, pass, suite) = (&o.batch, o.pass, &o.suite);
    Breach {
        key: format!("overdue:{batch}#{pass}#{suite}"),
        line: format!(
            "MEND-WATCH OVERDUE {batch}#{pass}#{suite} is MENDING {}s past its deadline; the sweep did not return it",
            now.saturating_sub(o.deadline)
        ),
    }
}

pub fn mends_breach(bead: &str, n: u64) -> Option<Breach> {
    (n > MAX_MENDS_PER_DAY).then(|| Breach {
        key: format!("mends:{bead}"),
        line: format!(
            "MEND-WATCH MENDS {bead} was mended {n} times in 24h (limit {MAX_MENDS_PER_DAY})"
        ),
    })
}

/// What the lift effect is handed: the stop's repo and when it was set, its idempotency.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lift {
    pub repo: String,
    pub since: u64,
}

/// Every breach and stop finding of `snap`, in the order they are logged, each as
/// `(seen key, line, lift)`.
fn findings(snap: &Snapshot) -> Vec<(String, String, Option<Lift>)> {
    let mut out: Vec<(String, String, Option<Lift>)> = snap
        .overdue
        .iter()
        .map(|o| overdue_breach(o, snap.now))
        .chain(snap.mends.iter().filter_map(|(b, n)| mends_breach(b, *n)))
        .map(|b| (b.key, b.line, None))
        .collect();
    for s in &snap.stops {
        match &s.reached {
            Ok(true) => out.push((
                format!("lift:{}:{}", s.repo, s.since),
                format!(
                    "pause-sweep: lifted the stop on {}: its bead condition was met",
                    s.repo
                ),
                Some(Lift {
                    repo: s.repo.clone(),
                    since: s.since,
                }),
            )),
            Ok(false) => {}
            Err(why) => out.push((
                format!("kept:{}:{}", s.repo, s.since),
                format!("pause-sweep: kept {}: {why}", s.repo),
                None,
            )),
        }
    }
    out
}

/// A line for each finding not in `seen`, a lift for every stop reached, and `seen :=` this
/// snapshot's keys.
pub fn decide(carry: &Carry, snap: &Snapshot, now_ms: u64) -> (Carry, Vec<Effect>) {
    let found = findings(snap);
    let mut acts = vec![];
    for (key, line, lift) in &found {
        if !carry.seen.contains(key) {
            acts.push(Effect::Request(Request {
                name: LOG_APPEND.into(),
                key: format!("watch.mend:{key}:{now_ms}"),
                input: line.clone(),
                deadline_ms: ACT_DEADLINE_MS,
            }));
        }
        if let Some(l) = lift {
            acts.push(Effect::Request(Request {
                name: LIFT_STOP.into(),
                key: format!("watch.mend:lift:{}:{}", l.repo, l.since),
                input: serde_json::to_string(l).unwrap_or_default(),
                deadline_ms: ACT_DEADLINE_MS,
            }));
        }
    }
    (
        Carry {
            seeded: true,
            seen: found.into_iter().map(|(k, _, _)| k).collect(),
            ..carry.clone()
        },
        acts,
    )
}

/// The `MEND-WATCH` lines the store's `mend-watch` verb printed, read back into rows: the verb
/// owns the SQL and the bounds, this only reverses its two formats.
pub fn parse_breaches(out: &str, now: u64) -> (Vec<Overdue>, Vec<(String, u64)>) {
    let (mut overdue, mut mends) = (vec![], vec![]);
    for line in out.lines() {
        if line.starts_with(NEXT_DEADLINE) || line.starts_with(NEXT_AGE_OUT) {
            continue;
        }
        if let Some(rest) = line.strip_prefix("MEND-WATCH OVERDUE ") {
            let Some((id, tail)) = rest.split_once(" is MENDING ") else {
                continue;
            };
            let late: u64 = tail
                .split('s')
                .next()
                .and_then(|n| n.parse().ok())
                .unwrap_or(0);
            let mut parts = id.splitn(3, '#');
            if let (Some(b), Some(p), Some(su)) = (parts.next(), parts.next(), parts.next()) {
                overdue.push(Overdue {
                    batch: b.into(),
                    pass: p.parse().unwrap_or(0),
                    suite: su.into(),
                    deadline: now.saturating_sub(late),
                });
            }
        } else if let Some(rest) = line.strip_prefix("MEND-WATCH MENDS ") {
            let Some((bead, tail)) = rest.split_once(" was mended ") else {
                continue;
            };
            mends.push((
                bead.into(),
                tail.split(' ')
                    .next()
                    .and_then(|n| n.parse().ok())
                    .unwrap_or(0),
            ));
        }
    }
    (overdue, mends)
}

fn time_of(out: &str, prefix: &str) -> Option<u64> {
    out.lines()
        .find_map(|l| l.strip_prefix(prefix))
        .and_then(|t| t.trim().parse().ok())
}

/// The turn's view from the store's answer and the observe's stops, at `now_ms`.
pub fn snapshot(out: &str, stops: Vec<Stop>, now_ms: u64) -> Snapshot {
    let now = now_ms / 1000;
    let (overdue, mends) = parse_breaches(out, now);
    Snapshot {
        now,
        next_deadline: time_of(out, NEXT_DEADLINE),
        next_age_out: time_of(out, NEXT_AGE_OUT),
        overdue,
        mends,
        stops,
    }
}

/// When the answer next changes with no write, in ms: the earlier of the two times it names.
pub fn next_time(snap: &Snapshot) -> Option<u64> {
    [snap.next_deadline, snap.next_age_out]
        .into_iter()
        .flatten()
        .min()
        .map(|s| s * 1000)
}

/// The turn's decision from the store's answer and the stops read.
fn judged(
    carry: &Carry,
    facts: Result<&Facts, &str>,
    stops: Vec<Stop>,
    now_ms: u64,
) -> Decision<Carry> {
    let kept = Carry {
        pass: None,
        cursor: NO_BEAD.to_string(),
        ..carry.clone()
    };
    let Some(out) = facts.ok().and_then(|f| f.read(MEND_WATCH).ok()) else {
        return Decision {
            effects: vec![],
            carry: kept,
            next_wake_ms: None,
        };
    };
    let snap = snapshot(out, stops, now_ms);
    let (next, effects) = decide(&kept, &snap, now_ms);
    Decision {
        effects,
        carry: next,
        next_wake_ms: next_time(&snap),
    }
}

/// The turn reading the next stop's history, or when none is left to read, judging: at once on the
/// facts in hand, else on a turn of its own, whose facts name no bead's history.
fn advance(
    carry: &Carry,
    mut pass: Pass,
    facts: Result<&Facts, &str>,
    now_ms: u64,
    judge_now: bool,
) -> Decision<Carry> {
    while let Some(first) = pass.standing.first() {
        let Some(why) = first.unreadable.clone() else {
            break;
        };
        let first = pass.standing.remove(0);
        pass.read.push(Stop {
            repo: first.repo,
            bead: first.bead,
            state: first.state,
            since: first.since,
            reached: Err(why),
        });
    }
    let cursor = match pass.standing.first() {
        None if judge_now => return judged(carry, facts, pass.read, now_ms),
        None => NO_BEAD.to_string(),
        Some(next) => next.bead.clone(),
    };
    Decision {
        effects: vec![Effect::CarryUnjournaled],
        carry: Carry {
            cursor,
            pass: Some(pass),
            ..carry.clone()
        },
        next_wake_ms: Some(now_ms),
    }
}

/// Whether the history the store printed shows the bead entering the stop's state since it was set.
fn entered(history: &str, state: &str, since: u64) -> Result<bool, String> {
    serde_json::from_str::<Vec<serde_json::Value>>(history)
        .map_err(|e| format!("cannot tell: history: {e}"))
        .map(|rows| entered_state(&rows, state, since))
}

/// Whether lifecycle `history` rows show the bead entering `state` at or after `since`.
pub fn entered_state(history: &[serde_json::Value], state: &str, since: u64) -> bool {
    let num = |v: Option<&serde_json::Value>| {
        v.and_then(|x| {
            x.as_u64()
                .or_else(|| x.as_str().and_then(|s| s.parse().ok()))
        })
    };
    history.iter().any(|r| {
        r.get("to_state").and_then(|v| v.as_str()) == Some(state)
            && num(r.get("applied")).unwrap_or(0) == 1
            && num(r.get("at")).is_some_and(|at| at >= since)
    })
}

pub struct Decide {
    asks: Vec<Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        Decide {
            asks: vec![
                Ask::read(
                    MEND_WATCH,
                    vec![Arg::text("mend-watch"), Arg::text("--times")],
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

impl Decide {
    /// One turn of reading: the history of the stop at the front of the pass.
    fn read(&self, input: &Input<'_, Carry, ()>, mut pass: Pass) -> Decision<Carry> {
        let carry = input.carried;
        if pass.standing.is_empty() {
            return judged(carry, input.facts, pass.read, input.now_ms);
        }
        let first = pass.standing.remove(0);
        let reached = input
            .facts
            .map_err(|why| format!("cannot tell: {why}"))
            .and_then(|f| f.read(HISTORY).map_err(|why| format!("cannot tell: {why}")))
            .and_then(|history| entered(history, &first.state, first.since));
        pass.read.push(Stop {
            repo: first.repo,
            bead: first.bead,
            state: first.state,
            since: first.since,
            reached,
        });
        advance(carry, pass, input.facts, input.now_ms, false)
    }
}

impl Decider for Decide {
    type State = Carry;
    type Config = ();

    const ROWS: &'static [Row] = &[Row::Field("seeded"), Row::Field("seen")];

    const TOPICS: &'static [&'static str] = &[STOPS_TOPIC];

    fn min_gap_ms(_: &()) -> u64 {
        CADENCE_MS
    }

    fn configure(_: &Values) -> Result<(), String> {
        Ok(())
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, Carry, ()>) -> Decision<Carry> {
        let carry = input.carried;
        let unchanged = || Decision {
            effects: vec![],
            carry: carry.clone(),
            next_wake_ms: None,
        };
        match input.event {
            Event::Woke => match &carry.pass {
                Some(pass) => self.read(input, pass.clone()),
                None => Decision {
                    effects: vec![Effect::Probe(Request {
                        name: OBSERVE.into(),
                        key: OBSERVE.into(),
                        input: String::new(),
                        deadline_ms: OBSERVE_DEADLINE_MS,
                    })],
                    ..unchanged()
                },
            },
            Event::Answered {
                asked,
                outcome: Outcome::Succeeded(body),
            } if asked.name == OBSERVE => match serde_json::from_str::<Standings>(body) {
                Ok(listed) => advance(
                    carry,
                    Pass {
                        standing: listed.stops,
                        read: vec![],
                    },
                    input.facts,
                    input.now_ms,
                    true,
                ),
                Err(_) => unchanged(),
            },
            Event::Answered { .. } | Event::Heard { .. } => unchanged(),
        }
    }
}

#[cfg(test)]
mod tests;
