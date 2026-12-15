//! The attempt machine's verbs on the control store. Each is addressed by the attempt id the store
//! allocated and answers JSON. A repeat of `start-attempt`, `run-attempt`, `cancel-attempt` and
//! `settle-attempt` answers the first outcome and writes nothing; a move that carries a fence
//! older than its slot's current attempt is refused (exit 3) and audited under its own attempt.

use lifecycle::attempt::{AttemptEvent, AttemptRefusal, AttemptState, FenceToken, Placement};
use lifecycle::bead::BeadState;
use serde_json::{json, Value};
use state_store::{Backend, Request};

use super::{cannot_tell, Call};
use crate::control::store::{AttemptMove, AttemptRecord, NewAttempt, Reserved, Store};
use crate::{flag, CANNOT_TELL, REFUSED};

pub const VERBS: &[&str] = &[
    "reserve-attempt",
    "show-attempt",
    "list-attempts",
    "claim-attempts",
    "start-attempt",
    "run-attempt",
    "bind-attempt",
    "cancel-attempt",
    "settle-attempt",
    "executor-attempt",
    "place-attempt",
    "await-attempt",
    "owed-attempt",
    "disown-attempt",
    "pend-attempt",
    "tip-attempt",
    "synced-attempt",
    "supersede-attempt",
    "release-attempt",
    "attempt-output",
    "attempt-audit",
];

const ACTOR: &str = "sentinel-call";

pub fn run<B: Backend>(store: &Store<B>, args: &[String], call: &Call) -> (i32, String) {
    let rest = &args[1..];
    match args.first().map(String::as_str) {
        Some("reserve-attempt") => reserve(store, rest, call),
        Some("show-attempt") => with_id(rest, "show-attempt", |id| show(store, id)),
        Some("list-attempts") => list(store),
        Some("claim-attempts") => claim_attempts(store, rest),
        Some("start-attempt") => with_id(rest, "start-attempt", |id| {
            moved(store, id, AttemptEvent::Started, None, call)
        }),
        Some("run-attempt") => with_id(rest, "run-attempt", |id| {
            moved(store, id, AttemptEvent::Running, None, call)
        }),
        Some("bind-attempt") => bind(store, rest, call),
        Some("cancel-attempt") => with_id(rest, "cancel-attempt", |id| {
            moved(store, id, AttemptEvent::Cancel, None, call)
        }),
        Some("settle-attempt") => settle(store, rest, call),
        Some("executor-attempt") => executor(store, rest, call),
        Some("place-attempt") => place(store, rest, call),
        Some("await-attempt") => await_confirmation(store, rest, call),
        Some("owed-attempt") => with_id(rest, "owed-attempt", |id| {
            moved(store, id, AttemptEvent::Owed, None, call)
        }),
        Some("disown-attempt") => with_id(rest, "disown-attempt", |id| {
            moved(store, id, AttemptEvent::Disown, None, call)
        }),
        Some("pend-attempt") => with_id(rest, "pend-attempt", |id| {
            moved(store, id, AttemptEvent::Pend, None, call)
        }),
        Some("synced-attempt") => with_id(rest, "synced-attempt", |id| {
            moved(store, id, AttemptEvent::Synced, None, call)
        }),
        Some("tip-attempt") => with_id(rest, "tip-attempt", |id| {
            match flag(rest, "--tip").filter(|t| !t.is_empty()) {
                Some(tip) => moved(store, id, AttemptEvent::Tip { tip }, None, call),
                None => usage("tip-attempt", "--tip is required"),
            }
        }),
        Some("supersede-attempt") => with_id(rest, "supersede-attempt", |id| {
            moved(store, id, AttemptEvent::Supersede, None, call)
        }),
        Some("release-attempt") => release(store, rest, call),
        Some("attempt-output") => output(store, rest, call),
        Some("attempt-audit") => with_id(rest, "attempt-audit", |id| audit(store, id)),
        other => (
            CANNOT_TELL,
            format!("{other:?} is not a control-store verb"),
        ),
    }
}

pub fn fence_of(text: &str) -> Option<FenceToken> {
    let (main, sub) = text.split_once('.')?;
    Some(FenceToken {
        main: main.parse().ok()?,
        sub: sub.parse().ok()?,
    })
}

pub fn fence_text(f: FenceToken) -> String {
    format!("{}.{}", f.main, f.sub)
}

pub(super) fn view(a: &AttemptRecord) -> Value {
    let row = &a.row;
    json!({
        "attempt_id": row.attempt_id,
        "rune": row.rune,
        "worker": row.worker,
        "slot": row.slot,
        "bead": row.bead,
        "fence": row.fence.map(fence_text),
        "state": row.state.as_str(),
        "outcome": row.outcome,
        "executor": row.executor,
        "owed": row.owed,
        "synced": row.synced,
        "tip": row.tip,
        "asks": row.asks,
        "ask_unapplied": row.unapplied_ask().is_some(),
        "placement": row.placement,
        "awaiting_since": if row.state.is_terminal() { None } else { row.awaiting_since },
        "awaiting_why": if row.state.is_terminal() { None } else { row.awaiting_why.clone() },
        "reserved_at": a.reserved_at,
        "settled_at": a.settled_at,
    })
}

pub(super) fn usage(verb: &str, why: &str) -> (i32, String) {
    (CANNOT_TELL, format!("{verb}: {why}"))
}

fn with_id(args: &[String], verb: &str, then: impl FnOnce(&str) -> (i32, String)) -> (i32, String) {
    match args.first().filter(|a| !a.starts_with("--")) {
        Some(id) => then(id),
        None => usage(verb, "missing <attempt-id>"),
    }
}

pub(super) fn no_attempt(id: &str) -> (i32, String) {
    (1, format!("no attempt {id}"))
}

fn request(call: &Call) -> Request {
    Request::new(call.request, ACTOR, "lc.attempt")
}

fn reserve<B: Backend>(store: &Store<B>, args: &[String], call: &Call) -> (i32, String) {
    let verb = "reserve-attempt";
    let (Some(rune), Some(worker), Some(slot)) = (
        flag(args, "--rune").filter(|r| !r.is_empty()),
        flag(args, "--worker").filter(|r| !r.is_empty()),
        flag(args, "--slot").filter(|r| !r.is_empty()),
    ) else {
        return usage(verb, "--rune, --worker and --slot are required");
    };
    let succeeds = flag(args, "--succeeds");
    let new = NewAttempt {
        rune: &rune,
        worker: &worker,
        slot: &slot,
        succeeds: succeeds.as_deref(),
    };
    match store.reserve_attempt(&new, call.now, &request(call)) {
        Ok(Reserved::Reserved(a)) => (0, view(&a).to_string()),
        Ok(Reserved::Occupied { by, awaiting: true }) => (
            REFUSED,
            format!(
                "refused: {verb}: slot {slot} is held by {by}, whose executor has not confirmed its invocation ended; only `spira-lc release-attempt {by} --by <who> --why <text>` frees it{}",
                if succeeds.is_some() { "" } else { " (--succeeds does not)" }
            ),
        ),
        Ok(Reserved::Occupied { by, .. }) => (
            REFUSED,
            format!("refused: {verb}: slot {slot} is held by {by}; name it with --succeeds to take it over"),
        ),
        Err(e) => cannot_tell(e),
    }
}

fn show<B: Backend>(store: &Store<B>, id: &str) -> (i32, String) {
    match store.attempt(id) {
        Ok(Some(a)) => {
            let mut v = view(&a);
            match store.allocation(&a.row.slot) {
                Ok(slot) => v["holds_slot"] = (slot.attempt.as_deref() == Some(id)).into(),
                Err(e) => return cannot_tell(e),
            }
            (0, v.to_string())
        }
        Ok(None) => no_attempt(id),
        Err(e) => cannot_tell(e),
    }
}

/// The attempts not yet terminal: what reconciliation walks.
fn list<B: Backend>(store: &Store<B>) -> (i32, String) {
    match store.open_attempts() {
        Ok(found) => {
            let mut views = Vec::new();
            for a in &found {
                let mut v = view(a);
                match claim_passed(store, &a.row) {
                    Ok(p) => v["claim_passed"] = p.into(),
                    Err(e) => return cannot_tell(e),
                }
                views.push(v);
            }
            (0, json!({ "attempts": views }).to_string())
        }
        Err(e) => cannot_tell(e),
    }
}

/// A later claim than the attempt's own holds its item: the item belongs to a successor now.
fn claim_passed<B: Backend>(
    store: &Store<B>,
    row: &lifecycle::attempt::AttemptRow,
) -> state_store::Result<bool> {
    let (Some(bead), Some(fence)) = (row.bead.as_deref(), row.fence) else {
        return Ok(false);
    };
    Ok(store.claim_rev(bead)?.is_some_and(|c| c > fence.main))
}

/// `claim-attempts <bead-id>`: the non-terminal attempts bound to the claim now holding the bead;
/// none for a bead nobody holds. An attempt of an earlier claim is not one of them.
fn claim_attempts<B: Backend>(store: &Store<B>, args: &[String]) -> (i32, String) {
    let Some(bead) = args.first().filter(|a| !a.starts_with("--")) else {
        return usage("claim-attempts", "missing <bead-id>");
    };
    let read = || -> Result<Vec<Value>, String> {
        let e = |e: state_store::Error| e.to_string();
        let mut bound = store.open_attempts().map_err(e)?;
        bound.retain(|a| a.row.bead.as_deref() == Some(bead));
        let working = store
            .record(bead)
            .map_err(e)?
            .is_some_and(|r| r.value.row.state == BeadState::Working);
        if bound.is_empty() || !working {
            return Ok(Vec::new());
        }
        let claim = store.claim_rev(bead).map_err(e)?.ok_or_else(|| {
            format!("no claim lock or claim history names the fence {bead} is held under")
        })?;
        bound.retain(|a| a.row.fence.is_some_and(|f| f.main == claim));
        Ok(bound.iter().map(view).collect())
    };
    match read() {
        Ok(found) => (0, json!({ "attempts": found }).to_string()),
        Err(e) => cannot_tell(e),
    }
}

fn moved<B: Backend>(
    store: &Store<B>,
    id: &str,
    ev: AttemptEvent,
    fence: Option<FenceToken>,
    call: &Call,
) -> (i32, String) {
    match store.attempt_event(id, &ev, fence, call.now, &request(call)) {
        Ok(AttemptMove::Moved { record, repeat }) => {
            let mut v = view(&record);
            v["repeat"] = Value::Bool(repeat);
            (0, v.to_string())
        }
        Ok(AttemptMove::NoAttempt) => no_attempt(id),
        Ok(AttemptMove::Refused(r)) => (REFUSED, refusal(id, ev.name(), &r)),
        Err(e) => cannot_tell(e),
    }
}

/// [`moved`] for a caller that wants the move's answer and refusal as `(code, text)`.
pub(super) fn moved_record<B: Backend>(
    store: &Store<B>,
    id: &str,
    ev: AttemptEvent,
    call: &Call,
) -> (i32, String) {
    moved(store, id, ev, None, call)
}

fn refusal(id: &str, verb: &str, r: &AttemptRefusal) -> String {
    match r {
        AttemptRefusal::NoAsk { ask } => {
            format!("refused: {verb}: attempt {id} holds no {ask}")
        }
        AttemptRefusal::AskAnswered { ask, state } => format!(
            "refused: {verb}: {ask} of attempt {id} was already answered {state:?}; an answer is never reversed"
        ),
        AttemptRefusal::StaleFence { given, held_by } => format!(
            "refused: {verb}: attempt {id} carries fence {} but its slot is held by {}; recorded under {id}",
            given.map_or("none".into(), fence_text),
            held_by.as_deref().unwrap_or("no one")
        ),
        AttemptRefusal::NotAwaiting { state } => format!(
            "refused: {verb}: attempt {id} is {state}, not awaiting its executor's confirmation; only an attempt a reconciliation pass left unconfirmed is released"
        ),
        AttemptRefusal::NotOwable { state } => format!(
            "refused: {verb}: attempt {id} is {state}; a cancelled attempt is owed no result"
        ),
        AttemptRefusal::NotPendable => format!(
            "refused: {verb}: attempt {id} owes no completed result or its sync already settled; nothing is pending"
        ),
        AttemptRefusal::TipBound { held } => format!(
            "refused: {verb}: attempt {id} already records tip {held}; a different tip is never recorded"
        ),
        AttemptRefusal::NoExecutor => format!(
            "refused: {verb}: attempt {id} records no executor, so none is awaited"
        ),
        AttemptRefusal::ExecutorBound { held } => format!(
            "refused: {verb}: attempt {id} already records executor {held}"
        ),
        AttemptRefusal::PlacementBound { held } => format!(
            "refused: {verb}: attempt {id} already holds placement {}/{}/{}",
            held.allocation, held.engine, held.model
        ),
        r => format!("refused: {verb}: attempt {id}: {r:?}"),
    }
}

/// The session's applied claim names its attempt: binds `attempt` to the claim's fence. Says why
/// when it does not; the claim stands either way.
pub fn bind_claim<B: Backend>(
    store: &Store<B>,
    attempt: &str,
    bead: &str,
    fence: &state_store::Fence,
    call: &Call,
) -> Option<String> {
    let token = FenceToken {
        main: fence.token.main,
        sub: fence.token.sub,
    };
    let ev = AttemptEvent::Claimed {
        bead: bead.into(),
        fence: token,
    };
    let req = Request::new(&format!("{}/bind", call.request), ACTOR, "lc.attempt");
    match store.attempt_event(attempt, &ev, Some(token), call.now, &req) {
        Ok(AttemptMove::Moved { .. }) => None,
        Ok(AttemptMove::NoAttempt) => Some(format!(
            "attempt {attempt} not bound: {}",
            no_attempt(attempt).1
        )),
        Ok(AttemptMove::Refused(r)) => Some(format!(
            "attempt {attempt} not bound: {}",
            refusal(attempt, "Claimed", &r)
        )),
        Err(e) => Some(format!("attempt {attempt} not bound: {e}")),
    }
}

/// `bind-attempt <id> --bead B --fence MAIN.SUB`: the session's claim names the attempt.
fn bind<B: Backend>(store: &Store<B>, args: &[String], call: &Call) -> (i32, String) {
    with_id(args, "bind-attempt", |id| {
        let (Some(bead), Some(fence)) = (
            flag(args, "--bead"),
            flag(args, "--fence").and_then(|f| fence_of(&f)),
        ) else {
            return usage("bind-attempt", "--bead and --fence MAIN.SUB are required");
        };
        moved(
            store,
            id,
            AttemptEvent::Claimed { bead, fence },
            Some(fence),
            call,
        )
    })
}

/// `settle-attempt <id> --to COMPLETED|FAILED|CANCELLED --why W [--fence F]`: the executor
/// confirmed the invocation ended.
fn settle<B: Backend>(store: &Store<B>, args: &[String], call: &Call) -> (i32, String) {
    with_id(args, "settle-attempt", |id| {
        let to = flag(args, "--to").and_then(|t| AttemptState::from_str(&t));
        let (Some(to), Some(why)) = (to, flag(args, "--why").filter(|w| !w.is_empty())) else {
            return usage(
                "settle-attempt",
                "--to COMPLETED|FAILED|CANCELLED and --why are required",
            );
        };
        let fence = flag(args, "--fence").and_then(|f| fence_of(&f));
        moved(store, id, AttemptEvent::Settle { to, why }, fence, call)
    })
}

/// `executor-attempt <id> --executor NAME`: the session on this attempt runs on executor NAME.
fn executor<B: Backend>(store: &Store<B>, args: &[String], call: &Call) -> (i32, String) {
    with_id(args, "executor-attempt", |id| {
        let Some(name) = flag(args, "--executor").filter(|n| !n.is_empty()) else {
            return usage("executor-attempt", "--executor is required");
        };
        moved(store, id, AttemptEvent::Executor { name }, None, call)
    })
}

/// `place-attempt <id> --allocation A --engine E --model M`: the adapter's report of where it placed the session.
fn place<B: Backend>(store: &Store<B>, args: &[String], call: &Call) -> (i32, String) {
    with_id(args, "place-attempt", |id| {
        let field = |name: &str| flag(args, name).filter(|v| !v.is_empty());
        let (Some(allocation), Some(engine), Some(model)) =
            (field("--allocation"), field("--engine"), field("--model"))
        else {
            let missing = ["--allocation", "--engine", "--model"]
                .into_iter()
                .filter(|n| field(n).is_none())
                .collect::<Vec<_>>()
                .join(", ");
            return (
                REFUSED,
                format!("refused: place-attempt: {missing} must be given and non-empty"),
            );
        };
        let placement = Placement {
            allocation,
            engine,
            model,
        };
        moved(store, id, AttemptEvent::Placement(placement), None, call)
    })
}

/// `await-attempt <id> --why W`: a pass left the attempt unsettled for want of the adapter's word.
fn await_confirmation<B: Backend>(store: &Store<B>, args: &[String], call: &Call) -> (i32, String) {
    with_id(args, "await-attempt", |id| {
        let Some(why) = flag(args, "--why").filter(|w| !w.is_empty()) else {
            return usage("await-attempt", "--why is required");
        };
        let ev = AttemptEvent::Await { at: call.now, why };
        moved(store, id, ev, None, call)
    })
}

/// `release-attempt <id> --by WHO --why W`: the operator's release of an attempt whose executor
/// never confirmed; the audit names WHO as the actor.
fn release<B: Backend>(store: &Store<B>, args: &[String], call: &Call) -> (i32, String) {
    with_id(args, "release-attempt", |id| {
        let (Some(by), Some(why)) = (
            flag(args, "--by").filter(|b| !b.is_empty()),
            flag(args, "--why").filter(|w| !w.is_empty()),
        ) else {
            return (
                REFUSED,
                "refused: release-attempt: --by and --why are required: a release names who and why"
                    .into(),
            );
        };
        let req = Request::new(call.request, &by, "lc.attempt");
        let ev = AttemptEvent::Release { by, why };
        match store.attempt_event(id, &ev, None, call.now, &req) {
            Ok(AttemptMove::Moved { record, repeat }) => {
                let mut v = view(&record);
                v["repeat"] = Value::Bool(repeat);
                (0, v.to_string())
            }
            Ok(AttemptMove::NoAttempt) => no_attempt(id),
            Ok(AttemptMove::Refused(r)) => (REFUSED, refusal(id, ev.name(), &r)),
            Err(e) => cannot_tell(e),
        }
    })
}

/// `attempt-output <id> --text T [--fence F]`: kept under the attempt that said it.
fn output<B: Backend>(store: &Store<B>, args: &[String], call: &Call) -> (i32, String) {
    with_id(args, "attempt-output", |id| {
        let Some(text) = flag(args, "--text") else {
            return usage("attempt-output", "--text is required");
        };
        let fence = flag(args, "--fence").and_then(|f| fence_of(&f));
        match store.record_attempt_output(id, fence, &text, call.now, &request(call)) {
            Ok(Some(o)) if o.stale => (
                REFUSED,
                format!("refused: attempt-output: attempt {id}'s fence is older than its slot's current attempt; kept under {id} as stale"),
            ),
            Ok(Some(o)) => (0, json!({ "attempt_id": id, "n": o.n }).to_string()),
            Ok(None) => no_attempt(id),
            Err(e) => cannot_tell(e),
        }
    })
}

fn audit<B: Backend>(store: &Store<B>, id: &str) -> (i32, String) {
    match store.attempt_audit(id) {
        Ok(lines) => match serde_json::to_value(&lines) {
            Ok(v) => (0, json!({ "audit": v }).to_string()),
            Err(e) => cannot_tell(e),
        },
        Err(e) => cannot_tell(e),
    }
}
