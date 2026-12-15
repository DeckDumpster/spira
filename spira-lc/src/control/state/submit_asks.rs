//! A session's `work submit`, kept on its attempt as an ask and sent to the scheduler once.
//! The ask holds the request as the session made it; its recorded request is found by the ask's
//! identity, so a resend after a restart or past any ledger finds it and records nothing.

use lifecycle::attempt::{AskState, AttemptEvent, AttemptRow, FenceToken};
use serde_json::{json, Value};
use state_store::Backend;

use super::attempts::{moved_record, no_attempt, usage};
use super::{cannot_tell, Call};
use crate::control::store::Store;
use crate::control::work_requests::{Answer, AskRef, NewRequest, Put, DONE};
use crate::{flag, REFUSED};

pub const VERBS: &[&str] = &["ask-attempt", "send-ask"];

/// What a send found or did, with the typed answer the caller reads instead of any text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sent {
    pub ask: String,
    pub state: AskState,
    /// The `wr-<n>` the ask's request holds.
    pub receipt: Option<String>,
    /// The request's answer, or the immediate one when nothing was recorded; `None` while the
    /// request is queued or running.
    pub answer: Option<Answer>,
    pub text: String,
}

impl Sent {
    pub fn json(&self) -> Value {
        json!({
            "ask": self.ask,
            "state": match self.state {
                AskState::Unapplied => "unapplied",
                AskState::Applied => "applied",
                AskState::Refused => "refused",
            },
            "receipt": self.receipt,
            "answer": self.answer,
            "text": self.text,
        })
    }
}

pub fn run<B: Backend>(store: &Store<B>, args: &[String], call: &Call) -> (i32, String) {
    let rest = &args[1..];
    let Some(id) = rest.first().filter(|a| !a.starts_with("--")) else {
        return usage(&args[0], "missing <attempt-id>");
    };
    match args[0].as_str() {
        "ask-attempt" => {
            let Some(argv) = flag(rest, "--argv-json")
                .and_then(|j| serde_json::from_str::<Vec<String>>(&j).ok())
                .filter(|a| a.len() >= 3)
            else {
                return usage(
                    "ask-attempt",
                    "--argv-json is the request's argv, `work <item> submit ...`",
                );
            };
            let tip = flag(&argv, "--tip");
            let (code, out) = moved_record(store, id, AttemptEvent::Ask { argv, tip }, call);
            if code != 0 {
                return (code, out);
            }
            let mut v: Value = serde_json::from_str(&out).unwrap_or(Value::Null);
            v["ask"] = asked(store, id).into();
            (0, v.to_string())
        }
        _ => match send(store, id, &|| crate::work::unrunnable("submit"), call) {
            Ok(sent) => (0, sent.json().to_string()),
            Err(refusal) => refusal,
        },
    }
}

fn asked<B: Backend>(store: &Store<B>, id: &str) -> Option<String> {
    let rec = store.attempt(id).ok().flatten()?;
    rec.row.asks.last().map(|a| a.id.clone())
}

/// Sends the attempt's latest ask. `held` is why the scheduler would not run a request now.
pub fn send<B: Backend>(
    store: &Store<B>,
    id: &str,
    held: &dyn Fn() -> Option<String>,
    call: &Call,
) -> Result<Sent, (i32, String)> {
    let rec = store
        .attempt(id)
        .map_err(cannot_tell)?
        .ok_or_else(|| no_attempt(id))?;
    let row: &AttemptRow = &rec.row;
    let Some(ask) = row.asks.last().cloned() else {
        return Err((
            REFUSED,
            format!("refused: send-ask: attempt {id} holds no ask"),
        ));
    };
    let sent = |state, receipt: Option<String>, answer, text: String| Sent {
        ask: ask.id.clone(),
        state,
        receipt,
        answer,
        text,
    };
    match ask.state {
        AskState::Applied => {
            return Ok(sent(
                AskState::Applied,
                ask.receipt,
                Some(Answer::Applied),
                String::new(),
            ))
        }
        AskState::Refused => {
            return Ok(sent(
                AskState::Refused,
                ask.receipt,
                Some(Answer::Refused),
                String::new(),
            ))
        }
        AskState::Unapplied => {}
    }
    let (Some(bead), Some(fence)) = (row.bead.clone(), row.fence) else {
        return Err((
            REFUSED,
            format!("refused: send-ask: attempt {id} holds no claim, so its submit has no fence"),
        ));
    };
    let fresh = || crate::control::served::call_request_id();
    let write = |ev: AttemptEvent| {
        let request = fresh();
        let c = Call {
            now: call.now,
            request: &request,
            inputs: call.inputs,
        };
        moved_record(store, id, ev, &c)
    };
    let settle = |applied: bool, text: String, receipt: Option<String>| {
        let (code, out) = write(AttemptEvent::Answer {
            ask: ask.id.clone(),
            applied,
        });
        if code != 0 {
            return Err((code, out));
        }
        let (state, answer) = if applied {
            (AskState::Applied, Answer::Applied)
        } else {
            (AskState::Refused, Answer::Refused)
        };
        Ok(sent(state, receipt, Some(answer), text))
    };
    let expected = store.ask_request_id(id, &ask.id).map_err(cannot_tell)?;
    let mut receipt = ask.receipt.clone();
    if let Some(rid) = &expected {
        match store.work_request(rid).map_err(cannot_tell)? {
            Some(req) if req.state != DONE => {
                return Ok(receipted(
                    &write,
                    &sent,
                    &ask.id,
                    rid,
                    ask.receipt.as_deref(),
                ))
            }
            Some(req) if req.answer == Some(Answer::Applied) => {
                return settle(true, req.output, Some(rid.clone()))
            }
            Some(req) if req.answer == Some(Answer::Refused) => {
                return settle(false, req.output, Some(rid.clone()))
            }
            _ => {}
        }
        receipt = Some(rid.clone());
        if submitted_under(store, &bead, fence, ask.tip.as_deref()).map_err(cannot_tell)? {
            return settle(true, String::new(), receipt);
        }
    }
    if let Some(text) = held() {
        return Ok(sent(
            AskState::Unapplied,
            receipt,
            Some(Answer::Undecided),
            text,
        ));
    }
    let split = crate::work::split_reserved(&ask.argv[3..]);
    let mut argv: Vec<String> = ask.argv[..3].to_vec();
    argv.extend(split.args.iter().cloned());
    let request = fresh();
    let put = store
        .put_ask_request(
            &NewRequest {
                bead: &bead,
                actor: split.actor.as_deref().unwrap_or(""),
                argv: &argv,
                stdin: split.stdin.as_deref(),
                bound_ms: crate::work::exec_bound_ms("submit"),
                wait_ms: spira_store::lc_call::start_wait().as_millis() as u64,
                ask: Some(AskRef {
                    attempt: id.to_string(),
                    ask: ask.id.clone(),
                    fence,
                }),
            },
            expected.as_deref(),
            call.now,
            &request,
        )
        .map_err(cannot_tell)?;
    let (Put::Recorded(rid) | Put::Raced(rid)) = put;
    Ok(receipted(&write, &sent, &ask.id, &rid, None))
}

fn receipted(
    write: &dyn Fn(AttemptEvent) -> (i32, String),
    sent: &dyn Fn(AskState, Option<String>, Option<Answer>, String) -> Sent,
    ask: &str,
    request: &str,
    known: Option<&str>,
) -> Sent {
    if known != Some(request) {
        let _ = write(AttemptEvent::Receipt {
            ask: ask.to_string(),
            receipt: request.to_string(),
        });
    }
    sent(
        AskState::Unapplied,
        Some(request.to_string()),
        None,
        crate::work::queued_answer(request),
    )
}

/// An applied Submit of `tip` made under the claim `fence` names, read from the item's history.
pub(super) fn submitted_under<B: Backend>(
    store: &Store<B>,
    bead: &str,
    fence: FenceToken,
    tip: Option<&str>,
) -> state_store::Result<bool> {
    let Some(tip) = tip else { return Ok(false) };
    let changes = store.history(bead, Some("bead"))?;
    let next_claim = changes
        .iter()
        .filter(|c| c.audit.applied && c.audit.event == "Claim" && c.rev > fence.main)
        .map(|c| c.rev)
        .min();
    Ok(changes.iter().any(|c| {
        c.audit.applied
            && c.audit.event == "Submit"
            && c.rev > fence.main
            && next_claim.is_none_or(|n| c.rev < n)
            && [&c.audit.evidence["Submit"]["tip"], &c.audit.evidence["tip"]]
                .iter()
                .any(|t| t.as_str() == Some(tip))
    }))
}
