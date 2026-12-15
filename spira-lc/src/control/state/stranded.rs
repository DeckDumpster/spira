//! A completed result an attempt owes after its claim lease lapsed: the claim taken again for
//! the original attempt, the submit asked anew, and, when that cannot settle, the stranded
//! outcome that keeps the evidence, frees the slot and leaves the operator a retry or a discard.

use lifecycle::attempt::{AskState, AttemptEvent, AttemptState};
use lifecycle::bead::{BeadEvent, BeadEventKind, BeadState, HoldKind};
use serde_json::json;
use state_store::{Backend, Request};

use super::attempts::{fence_text, moved_record, no_attempt, usage};
use super::submit_asks::submitted_under;
use super::{cannot_tell, Call};
use crate::control::store::{Outcome, Relocked, Store};
use crate::control::work_requests::NewRequest;
use crate::{flag, REFUSED};

pub const VERBS: &[&str] = &[
    "relock-attempt",
    "reask-attempt",
    "strand-attempt",
    "retry-result",
    "discard-result",
];

const STRANDED: &str = "stranded: ";
const ACTOR: &str = "sentinel-call";

pub fn run<B: Backend>(store: &Store<B>, args: &[String], call: &Call) -> (i32, String) {
    let verb = args[0].as_str();
    let rest = &args[1..];
    let Some(id) = rest.first().filter(|a| !a.starts_with("--")) else {
        return usage(verb, "missing <attempt-id>");
    };
    match verb {
        "relock-attempt" => relock(store, id, call),
        "reask-attempt" => reask(store, id, call),
        "strand-attempt" => match flag(rest, "--why").filter(|w| !w.is_empty()) {
            Some(why) => strand(store, id, &why, call),
            None => usage(verb, "--why is required"),
        },
        "retry-result" => retry(store, id, rest, call),
        _ => discard(store, id, rest, call),
    }
}

/// The tip the attempt recorded, or else the one its latest ask names.
fn tip_of(row: &lifecycle::attempt::AttemptRow) -> Option<String> {
    row.tip
        .clone()
        .or_else(|| row.asks.last().and_then(|a| a.tip.clone()))
}

fn refused(verb: &str, why: String) -> (i32, String) {
    (REFUSED, format!("refused: {verb}: {why}"))
}

fn request(call: &Call, part: &str) -> Request {
    Request::new(&format!("{}/{part}", call.request), ACTOR, "lc.attempt")
}

/// An attempt that owes its result pending, as the store holds it; `Err` is the answer.
fn pending<B: Backend>(
    store: &Store<B>,
    verb: &str,
    id: &str,
) -> Result<lifecycle::attempt::AttemptRow, (i32, String)> {
    let rec = store
        .attempt(id)
        .map_err(cannot_tell)?
        .ok_or_else(|| no_attempt(id))?;
    let row = rec.row;
    if row.state != AttemptState::Pending || !row.owed {
        return Err(refused(
            verb,
            format!(
                "attempt {id} is {} and {}, not a pending attempt owing a result",
                row.state.as_str(),
                if row.owed { "owes one" } else { "owes none" }
            ),
        ));
    }
    Ok(row)
}

/// Whether a later claim than the attempt's own holds its item.
fn superseded<B: Backend>(
    store: &Store<B>,
    row: &lifecycle::attempt::AttemptRow,
) -> state_store::Result<bool> {
    let (Some(bead), Some(fence)) = (row.bead.as_deref(), row.fence) else {
        return Ok(false);
    };
    Ok(store.claim_rev(bead)?.is_some_and(|c| c > fence.main))
}

fn relock<B: Backend>(store: &Store<B>, id: &str, call: &Call) -> (i32, String) {
    let verb = "relock-attempt";
    let row = match pending(store, verb, id) {
        Ok(row) => row,
        Err(answer) => return answer,
    };
    let Some(bead) = row.bead.clone() else {
        return refused(verb, format!("attempt {id} holds no claim"));
    };
    match superseded(store, &row) {
        Ok(true) => return refused(verb, format!("a later claim holds {bead}")),
        Ok(false) => {}
        Err(e) => return cannot_tell(e),
    }
    match store.relock_claim(&bead, &request(call, "relock")) {
        Ok(Relocked::Taken(f)) => (
            0,
            json!({"relocked": true, "fence": format!("{}.{}", f.token.main, f.token.sub)})
                .to_string(),
        ),
        Ok(Relocked::Live) => (0, json!({"relocked": false}).to_string()),
        Ok(Relocked::NotWorking(_))
            if row.fence.is_some_and(|fence| {
                submitted_under(store, &bead, fence, tip_of(&row).as_deref()).unwrap_or(false)
            }) =>
        {
            (0, json!({"relocked": false}).to_string())
        }
        Ok(Relocked::NotWorking(s)) => refused(
            verb,
            format!(
                "{bead} is {}, not WORKING, so there is no claim to take again",
                s.as_str()
            ),
        ),
        Ok(Relocked::NoClaim) => {
            refused(verb, format!("{bead} has no applied claim to take again"))
        }
        Ok(Relocked::Lost) => cannot_tell(format!(
            "the claim of {bead} was not taken again; a pass tries again"
        )),
        Err(e) => cannot_tell(e),
    }
}

/// A new ask for the tip the attempt's latest, refused ask named.
fn reask<B: Backend>(store: &Store<B>, id: &str, call: &Call) -> (i32, String) {
    let verb = "reask-attempt";
    let row = match pending(store, verb, id) {
        Ok(row) => row,
        Err(answer) => return answer,
    };
    let Some(last) = row.asks.last().filter(|a| a.state == AskState::Refused) else {
        return refused(verb, format!("attempt {id}'s latest ask is not refused"));
    };
    let ev = AttemptEvent::Ask {
        argv: last.argv.clone(),
        tip: last.tip.clone(),
    };
    moved_record(store, id, ev, call)
}

fn strand<B: Backend>(store: &Store<B>, id: &str, why: &str, call: &Call) -> (i32, String) {
    let verb = "strand-attempt";
    let row = match pending(store, verb, id) {
        Ok(row) => row,
        Err(answer) => return answer,
    };
    let asks = row
        .asks
        .iter()
        .map(|a| {
            format!(
                "{} {:?} {}",
                a.id,
                a.state,
                a.receipt.as_deref().unwrap_or("-")
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    let outcome = format!(
        "{STRANDED}tip {} was not applied: {why}; asks: [{asks}]; retry with `spira-lc retry-result {id}`, discard with `spira-lc discard-result {id}`",
        tip_of(&row).as_deref().unwrap_or("none recorded"),
    );
    moved_record(
        store,
        id,
        AttemptEvent::Settle {
            to: AttemptState::Failed,
            why: outcome,
        },
        call,
    )
}

/// The stranded attempt, and its item while that is still WORKING.
fn stranded<B: Backend>(
    store: &Store<B>,
    verb: &str,
    id: &str,
) -> Result<(lifecycle::attempt::AttemptRow, String), (i32, String)> {
    let rec = store
        .attempt(id)
        .map_err(cannot_tell)?
        .ok_or_else(|| no_attempt(id))?;
    let row = rec.row;
    if !row
        .outcome
        .as_deref()
        .is_some_and(|o| o.starts_with(STRANDED))
    {
        return Err(refused(verb, format!("attempt {id} did not end stranded")));
    }
    let Some(bead) = row.bead.clone() else {
        return Err(refused(verb, format!("attempt {id} holds no claim")));
    };
    let state = store
        .record(&bead)
        .map_err(cannot_tell)?
        .map(|r| r.value.row.state);
    if state != Some(BeadState::Working) {
        return Err(refused(
            verb,
            format!(
                "{bead} is {}, not WORKING; a stranded result only has an item to settle on while it is WORKING",
                state.map_or("absent", |s| s.as_str())
            ),
        ));
    }
    if superseded(store, &row).map_err(cannot_tell)? {
        return Err(refused(verb, format!("a later claim holds {bead}")));
    }
    Ok((row, bead))
}

fn unhold<B: Backend>(
    store: &Store<B>,
    bead: &str,
    actor: &str,
    call: &Call,
    part: &str,
) -> Result<(), (i32, String)> {
    let rec = store.record(bead).map_err(cannot_tell)?;
    let Some(rec) = rec else { return Ok(()) };
    if !rec.value.row.holds.contains(&HoldKind::ResultOwed) {
        return Ok(());
    }
    let ev = BeadEvent {
        expect: BeadState::Working,
        version: rec.value.row.version,
        kind: BeadEventKind::Unhold {
            kind: HoldKind::ResultOwed,
            break_glass: Default::default(),
        },
        actor: actor.into(),
        at: Some(call.now),
    };
    match store
        .apply(bead, &ev, &request(call, part))
        .map_err(cannot_tell)?
    {
        Outcome::Applied { .. } => Ok(()),
        other => Err(refused("unhold", format!("{bead}: {other:?}"))),
    }
}

fn retry<B: Backend>(store: &Store<B>, id: &str, rest: &[String], call: &Call) -> (i32, String) {
    let verb = "retry-result";
    let (row, bead) = match stranded(store, verb, id) {
        Ok(found) => found,
        Err(answer) => return answer,
    };
    let Some(tip) = tip_of(&row) else {
        return refused(verb, format!("attempt {id} recorded no tip to apply"));
    };
    let actor = flag(rest, "--by")
        .filter(|a| !a.is_empty())
        .unwrap_or_else(|| "operator".into());
    match store.relock_claim(&bead, &request(call, "relock")) {
        Ok(Relocked::Taken(_) | Relocked::Live) => {}
        Ok(other) => return refused(verb, format!("{bead}: {other:?}")),
        Err(e) => return cannot_tell(e),
    }
    if let Err(answer) = unhold(store, &bead, &actor, call, "unhold") {
        return answer;
    }
    let argv: Vec<String> = ["work", &bead, "submit", "--tip", &tip]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let put = store.put_work_request(
        &NewRequest {
            bead: &bead,
            actor: &actor,
            argv: &argv,
            stdin: None,
            bound_ms: crate::work::exec_bound_ms("submit"),
            wait_ms: 0,
            ask: None,
        },
        call.now,
        call.request,
    );
    match put {
        Ok(request) => (
            0,
            json!({"retried": id, "tip": tip, "request": request}).to_string(),
        ),
        Err(e) => cannot_tell(e),
    }
}

fn discard<B: Backend>(store: &Store<B>, id: &str, rest: &[String], call: &Call) -> (i32, String) {
    let verb = "discard-result";
    let (row, bead) = match stranded(store, verb, id) {
        Ok(found) => found,
        Err(answer) => return answer,
    };
    let actor = flag(rest, "--by")
        .filter(|a| !a.is_empty())
        .unwrap_or_else(|| "operator".into());
    if let Err(answer) = unhold(store, &bead, &actor, call, "unhold") {
        return answer;
    }
    let Some(held) = store.record(&bead).ok().flatten() else {
        return cannot_tell(format!("{bead} could not be read"));
    };
    let ev = BeadEvent {
        expect: BeadState::Working,
        version: held.value.row.version,
        kind: BeadEventKind::Release,
        actor: actor.clone(),
        at: Some(call.now),
    };
    match store.apply(&bead, &ev, &request(call, "release")) {
        Ok(Outcome::Applied { .. }) => (
            0,
            json!({"discarded": id, "tip": tip_of(&row), "bead": bead, "fence": row.fence.map(fence_text)}).to_string(),
        ),
        Ok(other) => refused(verb, format!("{bead} was not released: {other:?}")),
        Err(e) => cannot_tell(e),
    }
}
