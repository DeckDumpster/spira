//! The prepared-submit verbs on the control store: `submit-prepared`, `submit-attempt` and
//! `reject-attempt`. Applied answers 0 and a refusal exits `REFUSED`, both with the answer as
//! JSON; a store that cannot be reached exits `CANNOT_TELL` with `unavailable`, which no moved
//! observation ever does.

use lifecycle::bead::Rejection;
use state_store::{Backend, Fence, Request, Rev};

use super::{answer, Call};
use crate::control::keys;
use crate::control::store::{Observed, Prepared, Settled, Store};
use crate::{flag, CANNOT_TELL, REFUSED};

/// The verbs this module answers.
pub const VERBS: &[&str] = &["submit-prepared", "submit-attempt", "reject-attempt"];

pub fn run<B: Backend>(store: &Store<B>, args: &[String], call: &Call) -> (i32, String) {
    let rest = &args[1..];
    match args.first().map(String::as_str) {
        Some("submit-prepared") => submit(store, rest, call),
        Some("submit-attempt") => attempt(store, rest),
        Some("reject-attempt") => reject(store, rest, call),
        other => (
            CANNOT_TELL,
            format!("{other:?} is not a control-store verb"),
        ),
    }
}

fn unavailable(e: impl std::fmt::Display) -> (i32, String) {
    (CANNOT_TELL, format!("unavailable: {e}"))
}

fn settled(s: &Settled) -> (i32, String) {
    let code = match s {
        Settled::Refused { .. } => REFUSED,
        Settled::Applied { .. } | Settled::Rejected { .. } => 0,
    };
    (code, serde_json::to_string(s).unwrap_or_default())
}

fn rev(text: &str) -> Option<Rev> {
    let (main, sub) = text.split_once('.')?;
    Some(Rev::new(main.parse().ok()?, sub.parse().ok()?))
}

/// `submit-prepared <id> --attempt A --tip T --observed <json> --actor A`.
fn submit<B: Backend>(store: &Store<B>, args: &[String], call: &Call) -> (i32, String) {
    let (Some(id), Some(attempt), Some(tip), Some(observed), Some(actor)) = (
        args.first(),
        flag(args, "--attempt"),
        flag(args, "--tip"),
        flag(args, "--observed"),
        flag(args, "--actor"),
    ) else {
        return (
            CANNOT_TELL,
            "submit-prepared: <id>, --attempt, --tip, --observed and --actor are all required"
                .into(),
        );
    };
    let observed: Observed = match serde_json::from_str(&observed) {
        Ok(o) => o,
        Err(e) => {
            return (
                CANNOT_TELL,
                format!("submit-prepared: --observed did not parse: {e}"),
            )
        }
    };
    let p = Prepared {
        attempt,
        tip,
        observed,
    };
    let req = Request::new(call.request, &actor, "lc.submit-prepared");
    match store.submit_prepared(id, &p, &actor, call.now, &req) {
        Ok(s) => settled(&s),
        Err(e) => unavailable(e),
    }
}

/// `submit-attempt <attempt>`: `{"answer": "applied"|"refused"|"rejected"|"not_applied", ...}`.
fn attempt<B: Backend>(store: &Store<B>, args: &[String]) -> (i32, String) {
    let Some(attempt) = args.first() else {
        return (CANNOT_TELL, "submit-attempt: missing <attempt>".into());
    };
    match store.settled(attempt) {
        Ok(Some(s)) => (0, serde_json::to_string(&s).unwrap_or_default()),
        Ok(None) => (0, r#"{"answer":"not_applied"}"#.into()),
        Err(e) => unavailable(e),
    }
}

/// `reject-attempt <id> --attempt A --fence MAIN.SUB --tip T --check C [--message M]
/// [--output-ref R] --actor A`.
fn reject<B: Backend>(store: &Store<B>, args: &[String], call: &Call) -> (i32, String) {
    let (Some(id), Some(attempt), Some(token), Some(tip), Some(check), Some(actor)) = (
        args.first(),
        flag(args, "--attempt"),
        flag(args, "--fence").and_then(|f| rev(&f)),
        flag(args, "--tip"),
        flag(args, "--check"),
        flag(args, "--actor"),
    ) else {
        return (
            CANNOT_TELL,
            "reject-attempt: <id>, --attempt, --fence MAIN.SUB, --tip, --check and --actor are all required"
                .into(),
        );
    };
    let rejection = Rejection {
        tip,
        check,
        message: flag(args, "--message"),
        output_ref: flag(args, "--output-ref"),
    };
    let fence = Fence {
        resource: keys::claim_resource(id),
        token,
    };
    let req = Request::new(call.request, &actor, "lc.reject-attempt");
    answer(store.reject_attempt(id, &attempt, &fence, &rejection, &actor, call.now, &req))
}
