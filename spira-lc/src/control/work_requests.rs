//! Recorded `work` requests: a verb that runs a program is written here by lc-serve and run by
//! the scheduler, so no program starts inside the service. `work-requests/<id>` holds the
//! request; `work-request-index/<state>/<id>` lists those a runner still owes, so a poll reads
//! the open ones and never the finished.

use lifecycle::attempt::{AttemptState, FenceToken};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use spira_config::{admission::RealProcs, session};
use state_store::{Backend, Compare, Object, Request, Result, Selector, Txn};

use super::store::Store;
use crate::control::keys;
use crate::{flag, CANNOT_TELL, REFUSED};

pub const VERB: &str = "work-request";

/// The most output bytes a finished request keeps: under the store's 65,535-byte column, with
/// room for the request's own fields. The tail is kept, because a failure is said last.
pub const OUTPUT_MAX: usize = 48 * 1024;

const TRUNCATED_NOTE: &str = "[output truncated: the last 49152 bytes follow]\n";
const ATTEMPTS: usize = 16;

/// The exit code of a request a restart cut off: the broker's code for a runner it ended.
const CUT_OFF: i32 = 124;

pub const QUEUED: &str = "queued";
pub const RUNNING: &str = "running";
pub const DONE: &str = "done";

/// What a finished submit ask's request settled, said in its own field: only `Applied` and
/// `Refused` answer the ask; `Undecided` covers every end that ran no judgement.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Answer {
    Applied,
    Refused,
    Undecided,
}

impl Answer {
    pub fn parse(s: &str) -> Option<Answer> {
        Some(match s {
            "applied" => Answer::Applied,
            "refused" => Answer::Refused,
            "undecided" => Answer::Undecided,
            _ => return None,
        })
    }
}

/// The submit ask a request was recorded for, and the claim fence of the ask's attempt.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskRef {
    pub attempt: String,
    pub ask: String,
    pub fence: FenceToken,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WorkRequest {
    pub id: String,
    pub bead: String,
    pub actor: String,
    pub argv: Vec<String>,
    pub stdin: Option<String>,
    /// How long the runner may take, in milliseconds: the verb's own bound.
    pub bound_ms: u64,
    /// How long its caller waits for the runner to start it, in milliseconds; 0 records no wait.
    #[serde(default)]
    pub wait_ms: u64,
    pub state: String,
    pub code: Option<i32>,
    pub output: String,
    pub truncated: bool,
    pub queued_at: i64,
    pub started_at: Option<i64>,
    pub finished_at: Option<i64>,
    /// The ask this request carries out; `None` for every other request.
    #[serde(default)]
    pub ask: Option<AskRef>,
    /// What a finished ask's request settled; `None` for a request that is not an ask's.
    #[serde(default)]
    pub answer: Option<Answer>,
    /// The processes running it, as `<name>@<pid>.<starttime>`.
    #[serde(default)]
    pub runners: Vec<String>,
    /// A restart cut it off and it was queued to run again.
    #[serde(default)]
    pub rerun: bool,
    /// The bead's claim when a submit was recorded.
    #[serde(default)]
    pub claim: Option<u64>,
}

impl WorkRequest {
    /// When its caller stops waiting for it to start, in epoch seconds; `None` when none is recorded.
    pub fn caller_gave_up_at(&self) -> Option<i64> {
        (self.wait_ms > 0).then(|| self.queued_at + (self.wait_ms / 1000) as i64)
    }

    /// Running with every recorded runner gone. A request that records none is never lost this way.
    pub fn lost(&self) -> bool {
        self.state == RUNNING
            && !self.runners.is_empty()
            && self
                .runners
                .iter()
                .all(|r| session::session_gone(r, &RealProcs))
    }

    fn is_submit(&self) -> bool {
        self.argv.get(2).is_some_and(|v| v == "submit")
    }
}

/// What `take` found.
#[derive(Debug, PartialEq)]
pub enum Take {
    Taken(Box<WorkRequest>),
    /// Not queued: another runner has it, or it is finished.
    NotQueued(String),
    /// Its caller had stopped waiting: finished, never run.
    Abandoned(Box<WorkRequest>),
    Absent,
}

/// `output` cut to [`OUTPUT_MAX`] bytes keeping its tail, and whether it was cut.
pub fn capped(output: &str) -> (String, bool) {
    if output.len() <= OUTPUT_MAX {
        return (output.to_string(), false);
    }
    let mut from = output.len() - OUTPUT_MAX;
    while !output.is_char_boundary(from) {
        from += 1;
    }
    (format!("{TRUNCATED_NOTE}{}", &output[from..]), true)
}

fn request(base: &str, part: &str, attempt: usize) -> Request {
    Request::new(
        &format!("{base}/work-request-{part}/{attempt}"),
        "spira-lc",
        "work-request",
    )
}

fn decode(key: &str, v: &Object) -> Result<WorkRequest> {
    serde_json::from_value(v.data.clone())
        .map_err(|e| state_store::Error::Backend(format!("{key}: {e}")))
}

fn encode(r: &WorkRequest) -> Object {
    Object::new(serde_json::to_value(r).unwrap_or(Value::Null))
}

/// What a caller asks to have run: the request before the store allocates its id.
pub struct NewRequest<'a> {
    pub bead: &'a str,
    pub actor: &'a str,
    pub argv: &'a [String],
    pub stdin: Option<&'a str>,
    pub bound_ms: u64,
    pub wait_ms: u64,
    pub ask: Option<AskRef>,
}

/// What recording a submit ask's request found.
#[derive(Debug, PartialEq, Eq)]
pub enum Put {
    Recorded(String),
    /// The ask's request was no longer the one the caller read: this one is.
    Raced(String),
}

impl<B: Backend> Store<B> {
    /// Records a request as queued at `at` and returns the id the store allocated for it.
    pub fn put_work_request(&self, new: &NewRequest, at: i64, base: &str) -> Result<String> {
        match self.put_request(new, None, at, base)? {
            Put::Recorded(id) | Put::Raced(id) => Ok(id),
        }
    }

    /// The id of the request recorded for ask `ask` of `attempt`, if any.
    pub fn ask_request_id(&self, attempt: &str, ask: &str) -> Result<Option<String>> {
        Ok(self
            .contract()
            .get(&keys::work_request_ask(attempt, ask))?
            .and_then(|i| i.value.data["id"].as_str().map(str::to_string)))
    }

    /// Records the request of a submit ask, and only when the ask still names `expected` (the
    /// request the caller read, none for a first send): the two writes are one transaction.
    pub fn put_ask_request(
        &self,
        new: &NewRequest,
        expected: Option<&str>,
        at: i64,
        base: &str,
    ) -> Result<Put> {
        self.put_request(new, Some(expected), at, base)
    }

    fn put_request(
        &self,
        new: &NewRequest,
        guard: Option<Option<&str>>,
        at: i64,
        base: &str,
    ) -> Result<Put> {
        for attempt in 0..ATTEMPTS {
            let ask_key = new
                .ask
                .as_ref()
                .map(|a| keys::work_request_ask(&a.attempt, &a.ask));
            let ask_item = match &ask_key {
                Some(k) => self.contract().get(k)?,
                None => None,
            };
            if let Some(expected) = guard {
                let held = ask_item.as_ref().and_then(|i| i.value.data["id"].as_str());
                if held != expected {
                    return Ok(Put::Raced(held.unwrap_or_default().to_string()));
                }
            }
            let seq = self.contract().get(keys::WORK_REQUEST_SEQ)?;
            let n = seq
                .as_ref()
                .and_then(|i| i.value.data["n"].as_u64())
                .unwrap_or(0)
                + 1;
            let id = format!("wr-{n}");
            let mut rec = WorkRequest {
                id: id.clone(),
                bead: new.bead.into(),
                actor: new.actor.into(),
                argv: new.argv.to_vec(),
                stdin: new.stdin.map(str::to_string),
                bound_ms: new.bound_ms,
                wait_ms: new.wait_ms,
                state: QUEUED.into(),
                code: None,
                output: String::new(),
                truncated: false,
                queued_at: at,
                started_at: None,
                finished_at: None,
                ask: new.ask.clone(),
                answer: None,
                runners: Vec::new(),
                rerun: false,
                claim: None,
            };
            if rec.is_submit() {
                rec.claim = self.claim_rev(new.bead)?;
            }
            let mut t = Txn::new()
                .when(Compare::ModRev(
                    keys::WORK_REQUEST_SEQ.into(),
                    seq.map(|i| i.mod_rev),
                ))
                .put(
                    keys::WORK_REQUEST_SEQ,
                    Object::new(serde_json::json!({ "n": n })),
                )
                .put(&keys::work_request(&id), encode(&rec))
                .put(
                    &keys::work_request_latest(new.bead),
                    Object::new(serde_json::json!({ "id": id })),
                )
                .put(
                    &format!("{}{id}", keys::work_request_index(QUEUED)),
                    Object::new(Value::Null),
                );
            if let Some(k) = &ask_key {
                t = t
                    .when(Compare::ModRev(
                        k.clone(),
                        ask_item.as_ref().map(|i| i.mod_rev),
                    ))
                    .put(k, Object::new(serde_json::json!({ "id": id })));
            }
            if self
                .contract()
                .txn(&t, &request(base, "put", attempt))?
                .succeeded
            {
                return Ok(Put::Recorded(id));
            }
        }
        Err(state_store::Error::Backend(format!(
            "{}: lost {ATTEMPTS} races in a row",
            keys::WORK_REQUEST_SEQ
        )))
    }

    pub fn work_request(&self, id: &str) -> Result<Option<WorkRequest>> {
        let key = keys::work_request(id);
        self.contract()
            .get(&key)?
            .map(|i| decode(&key, &i.value))
            .transpose()
    }

    /// The newest request recorded for `bead`.
    pub fn latest_work_request(&self, bead: &str) -> Result<Option<WorkRequest>> {
        let id = self
            .contract()
            .get(&keys::work_request_latest(bead))?
            .and_then(|i| i.value.data["id"].as_str().map(str::to_string));
        match id {
            Some(id) => self.work_request(&id),
            None => Ok(None),
        }
    }

    /// The requests in `state` (`queued` or `running`), oldest first.
    pub fn work_requests_in(&self, state: &str) -> Result<Vec<WorkRequest>> {
        let prefix = keys::work_request_index(state);
        let (items, _) = self
            .contract()
            .list(&[prefix.as_str()], &Selector::Everything)?;
        let mut out = Vec::new();
        for item in items {
            let Some(id) = item.key.strip_prefix(&prefix) else {
                continue;
            };
            if let Some(r) = self.work_request(id)? {
                out.push(r);
            }
        }
        out.sort_by_key(|r| {
            (
                r.queued_at,
                r.id.trim_start_matches("wr-").parse::<u64>().unwrap_or(0),
            )
        });
        Ok(out)
    }

    /// Moves a queued request to running; refused when it is not queued. One whose caller's wait
    /// has ended at `at` is finished abandoned instead and never starts.
    pub fn take_work_request(&self, id: &str, at: i64, base: &str) -> Result<Take> {
        self.take_as(id, None, at, base)
    }

    fn take_as(&self, id: &str, runner: Option<&str>, at: i64, base: &str) -> Result<Take> {
        let taken = self.move_work_request(id, base, "take", |r| {
            if r.state != QUEUED {
                return Err(r.state.clone());
            }
            if let Some(gave_up) = r.caller_gave_up_at().filter(|t| at >= *t) {
                r.state = DONE.into();
                r.code = Some(REFUSED);
                r.output = format!(
                    "refused: the caller stopped waiting at {}; the request was recorded at {} and never started, so it was not run",
                    spira_store::lc_call::utc_stamp(gave_up),
                    spira_store::lc_call::utc_stamp(r.queued_at),
                );
                r.finished_at = Some(at);
                r.answer = r.ask.as_ref().map(|_| Answer::Undecided);
                return Ok(());
            }
            r.state = RUNNING.into();
            r.started_at = Some(at);
            r.runners = runner.map(str::to_string).into_iter().collect();
            Ok(())
        })?;
        Ok(match taken {
            Take::Taken(r) if r.state == DONE => Take::Abandoned(r),
            other => other,
        })
    }

    /// Adds `runner` to those running a request; refused when it is not running.
    fn adopt_work_request(&self, id: &str, runner: &str, base: &str) -> Result<Take> {
        self.move_work_request(id, base, "adopt", |r| {
            if r.state != RUNNING {
                return Err(r.state.clone());
            }
            r.runners.push(runner.to_string());
            Ok(())
        })
    }

    /// A running request whose runners are gone: a submit is queued to run once more, anything
    /// else is finished saying it was cut off. A finished or live request is left as it is.
    pub fn cut_work_request(&self, id: &str, at: i64, base: &str) -> Result<Take> {
        let claim = match self.work_request(id)? {
            Some(r) if r.is_submit() => self.claim_rev(&r.bead)?,
            _ => None,
        };
        self.move_work_request(id, base, "cut", move |r| {
            if !r.lost() {
                return Err(r.state.clone());
            }
            r.runners.clear();
            // An ask's request is fenced when it is next taken.
            let taken_over = r.ask.is_none() && r.claim != claim;
            if r.is_submit() && !r.rerun && !taken_over {
                r.state = QUEUED.into();
                r.rerun = true;
                // It already started, so it runs however long its caller waits.
                r.wait_ms = 0;
                return Ok(());
            }
            let verb = r.argv.get(2).map_or("", String::as_str);
            let why = if taken_over {
                "a later claim now holds the item, so it was not run again"
            } else if r.rerun {
                "it had already been run again once, so it was not run a third time"
            } else {
                "it was not run again"
            };
            r.output = format!(
                "cut off: a restart ended the runner of {} (`work {verb}`) before it recorded an answer; {why}. Part of its effect may have happened. Before you repeat it, read `work show` for the item's state and notes, and for a filing `work search` for the item it would have filed.",
                r.id
            );
            r.state = DONE.into();
            r.code = Some(CUT_OFF);
            r.finished_at = Some(at);
            r.answer = r.ask.as_ref().map(|_| Answer::Undecided);
            Ok(())
        })
    }

    /// Records the exit code and output of a request that has not finished. A finished request is
    /// left as it is and reported as not queued.
    pub fn finish_work_request(
        &self,
        id: &str,
        code: i32,
        output: &str,
        at: i64,
        base: &str,
    ) -> Result<Take> {
        self.finish_work_request_as(id, code, output, None, at, base)
    }

    /// [`finish_work_request`](Self::finish_work_request), saying what a submit ask's request
    /// settled in its typed field. An ask's request finished with no answer reads undecided.
    pub fn finish_work_request_as(
        &self,
        id: &str,
        code: i32,
        output: &str,
        answer: Option<Answer>,
        at: i64,
        base: &str,
    ) -> Result<Take> {
        let (output, truncated) = capped(output);
        self.move_work_request(id, base, "finish", move |r| {
            if r.state == DONE {
                return Err(DONE.into());
            }
            r.state = DONE.into();
            r.code = Some(code);
            r.output = output.clone();
            r.truncated = truncated;
            r.finished_at = Some(at);
            r.answer = r.ask.as_ref().map(|_| answer.unwrap_or(Answer::Undecided));
            Ok(())
        })
    }

    fn move_work_request(
        &self,
        id: &str,
        base: &str,
        part: &str,
        change: impl Fn(&mut WorkRequest) -> std::result::Result<(), String>,
    ) -> Result<Take> {
        let key = keys::work_request(id);
        for attempt in 0..ATTEMPTS {
            let Some(item) = self.contract().get(&key)? else {
                return Ok(Take::Absent);
            };
            let mut rec = decode(&key, &item.value)?;
            let from = rec.state.clone();
            if let Err(state) = change(&mut rec) {
                return Ok(Take::NotQueued(state));
            }
            let index = |state: &str| format!("{}{id}", keys::work_request_index(state));
            let mut t = Txn::new()
                .when(Compare::ModRev(key.clone(), Some(item.mod_rev)))
                .put(&key, encode(&rec));
            if rec.state != from {
                t = t.delete(&index(&from));
                if rec.state != DONE {
                    t = t.put(&index(&rec.state), Object::new(Value::Null));
                }
            }
            if self
                .contract()
                .txn(&t, &request(base, part, attempt))?
                .succeeded
            {
                return Ok(Take::Taken(Box::new(rec)));
            }
        }
        Err(state_store::Error::Backend(format!(
            "{key}: {part} lost {ATTEMPTS} races in a row"
        )))
    }
}

/// A submit ask's request in `state` whose claim a later one has taken over is finished refused
/// as stale, and the caller told, so the scheduler never starts or goes on with it. `None` when the request may be taken.
fn stale_fence<B: Backend>(
    store: &Store<B>,
    id: &str,
    state: &str,
    base: &str,
    now: i64,
) -> Option<(i32, String)> {
    let request = store.work_request(id).ok().flatten()?;
    let ask = request.ask.as_ref().filter(|_| request.state == state)?;
    let claimed = store.claim_rev(&request.bead).ok().flatten()?;
    let ended = store
        .attempt(&ask.attempt)
        .ok()
        .flatten()
        .map(|a| a.row.state)
        .filter(|s| {
            matches!(
                s,
                AttemptState::Cancelling | AttemptState::Cancelled | AttemptState::Superseded
            )
        });
    let why = match ended {
        Some(state) => format!(
            "refused: stale: {} belongs to attempt {} which is {state:?}; the submit changed nothing",
            ask.ask, ask.attempt
        ),
        None if claimed > ask.fence.main => format!(
            "refused: stale: {} was asked under claim fence {}.{}, and a later claim ({claimed}) now holds {}; the submit changed nothing",
            ask.ask, ask.fence.main, ask.fence.sub, request.bead
        ),
        None => return None,
    };
    let finished =
        store.finish_work_request_as(id, REFUSED, &why, Some(Answer::Refused), now, base);
    Some(match finished {
        Ok(_) => (REFUSED, why),
        Err(e) => (CANNOT_TELL, format!("cannot tell: {VERB} {id}: {e}")),
    })
}

/// The record, with `lost` added while its runners are gone and nothing has dealt with it.
fn view(r: &WorkRequest) -> Value {
    let mut v = serde_json::to_value(r).unwrap_or(Value::Null);
    if r.lost() {
        v["lost"] = true.into();
    }
    v
}

fn shown(r: &WorkRequest) -> String {
    view(r).to_string()
}

/// `work-request put|take|adopt|cut|fence|finish|show|latest|list`: JSON on every path; exit 2 ("cannot tell") with the
/// reason, 3 for a take or finish the request's state refuses.
pub fn run<B: Backend>(store: &Store<B>, args: &[String], base: &str, now: i64) -> (i32, String) {
    let cannot = |e: String| (CANNOT_TELL, format!("cannot tell: {VERB}: {e}"));
    let rest = &args[1..];
    let id = || {
        rest.get(1)
            .filter(|a| !a.starts_with("--"))
            .cloned()
            .ok_or_else(|| "missing <id>".to_string())
    };
    match rest.first().map(String::as_str) {
        Some("put") => {
            let (Some(bead), Some(actor), Some(argv)) = (
                flag(rest, "--bead"),
                flag(rest, "--actor"),
                flag(rest, "--argv-json"),
            ) else {
                return cannot("put needs --bead, --actor and --argv-json".into());
            };
            let Ok(argv) = serde_json::from_str::<Vec<String>>(&argv) else {
                return cannot("--argv-json is not a JSON array of strings".into());
            };
            let bound_ms = flag(rest, "--bound-ms")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            let wait_ms = flag(rest, "--wait-ms")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            match store.put_work_request(
                &NewRequest {
                    bead: &bead,
                    actor: &actor,
                    argv: &argv,
                    stdin: flag(rest, "--stdin").as_deref(),
                    bound_ms,
                    wait_ms,
                    ask: None,
                },
                now,
                base,
            ) {
                Ok(id) => (0, serde_json::json!({ "id": id }).to_string()),
                Err(e) => cannot(e.to_string()),
            }
        }
        Some("take") => {
            let id = match id() {
                Ok(i) => i,
                Err(e) => return cannot(e),
            };
            if let Some(stale) = stale_fence(store, &id, QUEUED, base, now) {
                return stale;
            }
            match store.take_as(&id, flag(rest, "--runner").as_deref(), now, base) {
                Ok(Take::Taken(r)) => (0, shown(&r)),
                Ok(Take::Abandoned(r)) => (REFUSED, r.output),
                Ok(Take::NotQueued(state)) => (
                    REFUSED,
                    format!("refused: {VERB} {id} is {state}, not queued"),
                ),
                Ok(Take::Absent) => (REFUSED, format!("refused: {VERB} {id}: no such request")),
                Err(e) => cannot(e.to_string()),
            }
        }
        Some(part @ ("adopt" | "cut")) => {
            let id = match id() {
                Ok(i) => i,
                Err(e) => return cannot(e),
            };
            let done = if part == "cut" {
                store.cut_work_request(&id, now, base)
            } else if let Some(runner) = flag(rest, "--runner") {
                store.adopt_work_request(&id, &runner, base)
            } else {
                return cannot("adopt needs --runner".into());
            };
            match done {
                Ok(Take::Taken(r)) => (0, shown(&r)),
                Ok(Take::NotQueued(state)) => (
                    REFUSED,
                    format!("refused: {VERB} {part} {id}: it is {state}, left as it is"),
                ),
                Ok(Take::Abandoned(r)) => (REFUSED, r.output),
                Ok(Take::Absent) => (REFUSED, format!("refused: {VERB} {id}: no such request")),
                Err(e) => cannot(e.to_string()),
            }
        }
        Some("latest") => {
            let bead = match id() {
                Ok(i) => i,
                Err(e) => return cannot(e),
            };
            match store.latest_work_request(&bead) {
                Ok(r) => (0, r.map_or(Value::Null, |r| view(&r)).to_string()),
                Err(e) => cannot(e.to_string()),
            }
        }
        Some("fence") => {
            let id = match id() {
                Ok(i) => i,
                Err(e) => return cannot(e),
            };
            stale_fence(store, &id, RUNNING, base, now)
                .unwrap_or((0, format!("{VERB} {id}: its claim fence holds")))
        }
        Some("finish") => {
            let id = match id() {
                Ok(i) => i,
                Err(e) => return cannot(e),
            };
            let Some(code) = flag(rest, "--code").and_then(|c| c.parse::<i32>().ok()) else {
                return cannot("finish needs --code N".into());
            };
            match store.finish_work_request_as(
                &id,
                code,
                &flag(rest, "--stdin").unwrap_or_default(),
                flag(rest, "--answer").and_then(|a| Answer::parse(&a)),
                now,
                base,
            ) {
                Ok(Take::Taken(r)) => (0, shown(&r)),
                Ok(Take::NotQueued(state)) => {
                    (REFUSED, format!("refused: {VERB} {id} is already {state}"))
                }
                Ok(Take::Abandoned(r)) => (REFUSED, r.output),
                Ok(Take::Absent) => (REFUSED, format!("refused: {VERB} {id}: no such request")),
                Err(e) => cannot(e.to_string()),
            }
        }
        Some("show") => {
            let id = match id() {
                Ok(i) => i,
                Err(e) => return cannot(e),
            };
            match store.work_request(&id) {
                Ok(Some(r)) => (0, shown(&r)),
                Ok(None) => (REFUSED, format!("refused: {VERB} {id}: no such request")),
                Err(e) => cannot(e.to_string()),
            }
        }
        Some("list") => match flag(rest, "--state").as_deref() {
            Some(s @ (QUEUED | RUNNING)) => match store.work_requests_in(s) {
                Ok(rs) => (0, Value::from_iter(rs.iter().map(view)).to_string()),
                Err(e) => cannot(e.to_string()),
            },
            _ => cannot("list needs --state queued|running".into()),
        },
        other => cannot(format!(
            "{other:?} is not put, take, adopt, cut, fence, finish, show, latest or list"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use runtime::ports::VirtualClock;
    use state_store::{Config, Contract, MemBackend, Ports};

    fn store() -> Store<MemBackend> {
        let c = Contract::open(
            MemBackend::new(),
            Ports::virtual_clock(&VirtualClock::new(1_000)),
            Config {
                min_lock_ttl_ms: 1_000,
            },
        )
        .unwrap();
        Store::new(c, 1_000)
    }

    fn put(s: &Store<MemBackend>, tag: &str) -> String {
        s.put_work_request(
            &NewRequest {
                bead: "sp-a",
                actor: "builder",
                argv: &["work".into(), "sp-a".into(), "submit".into()],
                stdin: Some("body"),
                bound_ms: 300_000,
                wait_ms: 0,
                ask: None,
            },
            10,
            tag,
        )
        .unwrap()
    }

    fn put_waiting(s: &Store<MemBackend>, wait_ms: u64) -> String {
        s.put_work_request(
            &NewRequest {
                bead: "sp-a",
                actor: "builder",
                argv: &["work".into(), "sp-a".into(), "submit".into()],
                stdin: None,
                bound_ms: 300_000,
                wait_ms,
                ask: None,
            },
            10,
            "w1",
        )
        .unwrap()
    }

    #[test_id(ttpsms5)]
    #[test]
    fn a_request_whose_caller_stopped_waiting_is_finished_abandoned_and_never_taken() {
        let s = store();
        let id = put_waiting(&s, 5_000);
        let Take::Abandoned(r) = s.take_work_request(&id, 15, "t1").unwrap() else {
            panic!("a request past its caller's wait must not be taken");
        };
        assert_eq!(
            (r.state.as_str(), r.code, r.started_at),
            (DONE, Some(REFUSED), None)
        );
        assert!(
            r.output
                .contains("caller stopped waiting at 1970-01-01T00:00:15Z"),
            "{}",
            r.output
        );
        assert!(s.work_requests_in(QUEUED).unwrap().is_empty());
        assert!(s.work_requests_in(RUNNING).unwrap().is_empty());
        assert_eq!(s.work_request(&id).unwrap().unwrap().state, DONE);
    }

    fn put_ask(s: &Store<MemBackend>, wait_ms: u64) -> String {
        let ask = AskRef {
            attempt: "at-1".into(),
            ask: "ask-1".into(),
            fence: FenceToken { main: 4, sub: 0 },
        };
        let new = NewRequest {
            bead: "sp-a",
            actor: "builder",
            argv: &["work".into(), "sp-a".into(), "submit".into()],
            stdin: None,
            bound_ms: 300_000,
            wait_ms,
            ask: Some(ask),
        };
        match s.put_ask_request(&new, None, 10, "a1").unwrap() {
            Put::Recorded(id) => id,
            Put::Raced(id) => panic!("raced for {id}"),
        }
    }

    #[test_id(tf07zgy)]
    #[test]
    fn an_ask_names_one_request_and_a_second_put_that_read_none_is_told_which() {
        let s = store();
        let id = put_ask(&s, 5_000);
        assert_eq!(s.ask_request_id("at-1", "ask-1").unwrap(), Some(id.clone()));
        let new = NewRequest {
            bead: "sp-a",
            actor: "builder",
            argv: &[],
            stdin: None,
            bound_ms: 1,
            wait_ms: 0,
            ask: Some(AskRef {
                attempt: "at-1".into(),
                ask: "ask-1".into(),
                fence: FenceToken { main: 4, sub: 0 },
            }),
        };
        assert_eq!(
            s.put_ask_request(&new, None, 11, "a2").unwrap(),
            Put::Raced(id.clone())
        );
        assert_eq!(s.work_requests_in(QUEUED).unwrap().len(), 1);
        let Put::Recorded(next) = s.put_ask_request(&new, Some(&id), 12, "a3").unwrap() else {
            panic!("a resend that read the request it replaces is recorded");
        };
        assert_eq!(s.ask_request_id("at-1", "ask-1").unwrap(), Some(next));
    }

    #[test_id(tj7v5og)]
    #[test]
    fn an_ask_whose_caller_stopped_waiting_finishes_undecided_never_refused() {
        let s = store();
        let id = put_ask(&s, 5_000);
        let Take::Abandoned(r) = s.take_work_request(&id, 15, "t1").unwrap() else {
            panic!("a request past its caller's wait must not be taken");
        };
        assert_eq!((r.code, r.answer), (Some(REFUSED), Some(Answer::Undecided)));
        let plain = put_waiting(&s, 5_000);
        let Take::Abandoned(p) = s.take_work_request(&plain, 15, "t2").unwrap() else {
            panic!("abandoned");
        };
        assert_eq!(
            p.answer, None,
            "a request that is no ask's carries no answer"
        );
    }

    #[test_id(t7zfznw)]
    #[test]
    fn the_take_verb_answers_exit_3_with_the_reason_for_an_abandoned_request() {
        let s = store();
        let id = put_waiting(&s, 5_000);
        let args: Vec<String> = ["work-request", "take", &id].map(String::from).into();
        let (code, said) = run(&s, &args, "t1", 15);
        assert_eq!(code, REFUSED);
        assert!(
            said.starts_with("refused: the caller stopped waiting at"),
            "{said}"
        );
        assert_eq!(s.work_request(&id).unwrap().unwrap().started_at, None);
    }

    #[test_id(tl74l28)]
    #[test]
    fn a_request_taken_before_its_caller_stopped_waiting_runs_and_records_its_answer() {
        let s = store();
        let id = put_waiting(&s, 5_000);
        assert!(
            matches!(s.take_work_request(&id, 14, "t1").unwrap(), Take::Taken(r) if r.state == RUNNING)
        );
        let Take::Taken(r) = s.finish_work_request(&id, 0, "ok", 400, "f1").unwrap() else {
            panic!("a started request records its answer however late");
        };
        assert_eq!((r.code, r.output.as_str()), (Some(0), "ok"));
    }

    #[test_id(tjn7o0u)]
    #[test]
    fn the_store_allocates_each_request_the_next_id() {
        let s = store();
        assert_eq!(
            (put(&s, "r1"), put(&s, "r2")),
            ("wr-1".to_string(), "wr-2".to_string())
        );
    }

    #[test_id(tuh77dm)]
    #[test]
    fn a_request_is_queued_then_taken_once_then_finished_with_its_output() {
        let s = store();
        let id = put(&s, "r1");
        assert_eq!(s.work_requests_in(QUEUED).unwrap().len(), 1);
        assert!(
            matches!(s.take_work_request(&id, 11, "r2").unwrap(), Take::Taken(r) if r.state == RUNNING && r.started_at == Some(11))
        );
        assert_eq!(
            s.take_work_request(&id, 12, "r3").unwrap(),
            Take::NotQueued(RUNNING.into()),
            "a second runner is refused"
        );
        assert!(s.work_requests_in(QUEUED).unwrap().is_empty());
        assert_eq!(s.work_requests_in(RUNNING).unwrap().len(), 1);
        assert!(
            matches!(s.finish_work_request(&id, 3, "refused: x", 13, "r4").unwrap(), Take::Taken(r) if r.code == Some(3) && r.output == "refused: x")
        );
        assert!(s.work_requests_in(RUNNING).unwrap().is_empty());
        assert_eq!(
            s.finish_work_request(&id, 0, "again", 14, "r5").unwrap(),
            Take::NotQueued(DONE.into()),
            "a finished request keeps its first answer"
        );
        assert_eq!(s.work_request(&id).unwrap().unwrap().output, "refused: x");
    }

    #[test_id(t8rg8pj)]
    #[test]
    fn a_request_that_never_started_can_still_be_finished() {
        let s = store();
        let id = put(&s, "r1");
        assert!(matches!(
            s.finish_work_request(&id, 124, "killed", 20, "r2").unwrap(),
            Take::Taken(_)
        ));
        assert!(
            s.work_requests_in(QUEUED).unwrap().is_empty(),
            "finishing removes it from the queue"
        );
    }

    /// A session no process table holds: a pid past any the kernel gives out.
    const GONE: &str = "broker-exec@4000000000.1";

    fn running(s: &Store<MemBackend>, verb: &str, runner: &str) -> String {
        let argv = ["work", "sp-a", verb].map(String::from);
        let new = NewRequest {
            bead: "sp-a",
            actor: "builder",
            argv: &argv,
            stdin: None,
            bound_ms: 300_000,
            wait_ms: 5_000,
            ask: None,
        };
        let id = s.put_work_request(&new, 10, verb).unwrap();
        s.take_as(&id, Some(runner), 11, &format!("take-{id}"))
            .unwrap();
        id
    }

    #[test_id(tm2x7qd)]
    #[test]
    fn a_cut_off_filing_is_ended_at_once_saying_so_and_is_not_run_again() {
        let s = store();
        let id = running(&s, "file-followup", GONE);
        assert_eq!(view(&s.work_request(&id).unwrap().unwrap())["lost"], true);
        s.cut_work_request(&id, 12, "c1").unwrap();
        let r = s.latest_work_request("sp-a").unwrap().unwrap();
        assert_eq!(
            (r.id.as_str(), r.state.as_str(), r.code),
            (id.as_str(), DONE, Some(CUT_OFF))
        );
        for said in [
            "a restart ended the runner",
            "Part of its effect may have happened",
            "Before you repeat it, read `work show`",
        ] {
            assert!(r.output.contains(said), "{said}: {}", r.output);
        }
        assert!(s.work_requests_in(QUEUED).unwrap().is_empty());
        assert!(s.work_requests_in(RUNNING).unwrap().is_empty());
    }

    #[test_id(tb9k3nf)]
    #[test]
    fn a_cut_off_submit_is_queued_once_more_whatever_its_caller_waited_and_ended_the_next_time() {
        let s = store();
        let id = running(&s, "submit", GONE);
        s.cut_work_request(&id, 12, "c1").unwrap();
        let Take::Taken(again) = s.take_as(&id, Some(GONE), 9_000, "t2").unwrap() else {
            panic!("a request cut off is run again however late");
        };
        assert!(again.rerun && again.state == RUNNING);
        s.cut_work_request(&id, 9_001, "c2").unwrap();
        let r = s.work_request(&id).unwrap().unwrap();
        assert_eq!((r.state.as_str(), r.code), (DONE, Some(CUT_OFF)));
        assert!(
            r.output.contains("already been run again once"),
            "{}",
            r.output
        );
    }

    #[test_id(th6p1vc)]
    #[test]
    fn a_request_with_a_live_runner_is_neither_lost_nor_cut() {
        let s = store();
        let id = running(&s, "submit", &session::own_holder("broker-exec"));
        s.adopt_work_request(&id, GONE, "a1").unwrap();
        assert_eq!(
            view(&s.work_request(&id).unwrap().unwrap())["lost"],
            Value::Null
        );
        assert_eq!(
            s.cut_work_request(&id, 12, "c1").unwrap(),
            Take::NotQueued(RUNNING.into())
        );
        assert!(s.work_requests_in(QUEUED).unwrap().is_empty());
    }

    #[test_id(t99zc8n)]
    #[test]
    fn output_over_the_cap_keeps_its_tail_and_is_marked_truncated() {
        let long = format!("{}TAIL", "é".repeat(OUTPUT_MAX));
        let (kept, cut) = capped(&long);
        assert!(
            cut && kept.ends_with("TAIL") && kept.starts_with("[output truncated"),
            "{}",
            &kept[..60]
        );
        assert!(kept.len() <= OUTPUT_MAX + TRUNCATED_NOTE.len());
        assert_eq!(capped("short"), ("short".to_string(), false));
        let s = store();
        let id = put(&s, "r1");
        s.finish_work_request(&id, 0, &long, 20, "r2").unwrap();
        assert!(s.work_request(&id).unwrap().unwrap().truncated);
    }

    #[test_id(tva01gb)]
    #[test]
    fn the_verb_answers_each_sub_verb_and_refuses_what_the_state_forbids() {
        let s = store();
        let a = |v: &[&str]| {
            std::iter::once(VERB)
                .chain(v.iter().copied())
                .map(String::from)
                .collect::<Vec<_>>()
        };
        let (code, out) = run(
            &s,
            &a(&[
                "put",
                "--bead",
                "sp-a",
                "--actor",
                "builder",
                "--argv-json",
                "[\"work\",\"sp-a\",\"submit\"]",
                "--bound-ms",
                "9",
            ]),
            "q1",
            5,
        );
        assert_eq!((code, out.as_str()), (0, "{\"id\":\"wr-1\"}"));
        assert_eq!(run(&s, &a(&["list", "--state", "queued"]), "q2", 5).0, 0);
        assert_eq!(run(&s, &a(&["take", "wr-1"]), "q3", 6).0, 0);
        assert_eq!(run(&s, &a(&["take", "wr-1"]), "q4", 7).0, REFUSED);
        assert_eq!(
            run(
                &s,
                &a(&["finish", "wr-1", "--code", "0", "--stdin", "SUBMITTED"]),
                "q5",
                8
            )
            .0,
            0
        );
        let (code, out) = run(&s, &a(&["show", "wr-1"]), "q6", 9);
        let shown: WorkRequest = serde_json::from_str(&out).unwrap();
        assert_eq!(
            (
                code,
                shown.state.as_str(),
                shown.output.as_str(),
                shown.code
            ),
            (0, DONE, "SUBMITTED", Some(0))
        );
        assert_eq!(run(&s, &a(&["show", "wr-9"]), "q7", 9).0, REFUSED);
        assert_eq!(
            run(&s, &a(&["list", "--state", "done"]), "q8", 9).0,
            CANNOT_TELL
        );
    }
}
