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
pub const VERBS: &[&str] = &[
    "submit-observe",
    "submit-prepared",
    "submit-attempt",
    "reject-attempt",
];

pub fn run<B: Backend>(store: &Store<B>, args: &[String], call: &Call) -> (i32, String) {
    let rest = &args[1..];
    match args.first().map(String::as_str) {
        Some("submit-observe") => observe(store, rest),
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

/// `submit-observe <id>`: the row, fence and revisions a submit is prepared against.
fn observe<B: Backend>(store: &Store<B>, args: &[String]) -> (i32, String) {
    let Some(id) = args.first() else {
        return (CANNOT_TELL, "submit-observe: missing <id>".into());
    };
    match store.observe(id) {
        Ok(Some(o)) => (0, serde_json::to_string(&o).unwrap_or_default()),
        Ok(None) => (CANNOT_TELL, format!("work submit: no bead row for {id}")),
        Err(e) => unavailable(e),
    }
}

/// `submit-attempt <attempt>`: `{"answer": "applied"|"refused"|"rejected"|"not_applied", ...}`.
/// `submit-attempt <id> <attempt>`: the same record as one of the four submit outcomes.
fn attempt<B: Backend>(store: &Store<B>, args: &[String]) -> (i32, String) {
    let Some(attempt) = args.last() else {
        return (CANNOT_TELL, "submit-attempt: missing <attempt>".into());
    };
    if args.len() == 2 {
        let out = match store.settled(attempt) {
            Ok(Some(s)) => crate::work::submit_steps::outcome_of_settled(&s),
            Ok(None) => crate::work::submit_steps::Outcome::unavailable(format!(
                "no apply is recorded under attempt {attempt}; it never committed, so apply it again under the same attempt"
            )),
            Err(e) => crate::work::submit_steps::Outcome::unavailable(format!("unavailable: {e}")),
        };
        return out.verb_answer();
    }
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
    answer(store.reject_attempt(id, &attempt, &fence, &rejection, call.now, &req))
}

#[cfg(test)]
mod tests {
    use lifecycle::bead::{BeadEvent, BeadEventKind, BeadState, Stack};
    use runtime::ports::VirtualClock;
    use serde_json::{json, Value};
    use state_store::{Config, Contract, MemBackend, Ports, Request};

    use super::*;
    use crate::control::state::{self, Call};

    const TIP: &str = "0123456789abcdef0123456789abcdef01234567";

    fn store() -> Store<MemBackend> {
        let clock = VirtualClock::new(1_000_000);
        let c = Contract::open(
            MemBackend::new(),
            Ports::virtual_clock(&clock),
            Config {
                min_lock_ttl_ms: 1_000,
            },
        )
        .unwrap();
        Store::new(c, 1_000)
    }

    fn call(s: &Store<MemBackend>, request: &str, argv: &[&str]) -> (i32, Value) {
        let call = Call {
            now: 100,
            request,
            inputs: &crate::control::claimable::FIXED,
        };
        let args: Vec<String> = argv.iter().map(|a| a.to_string()).collect();
        let (code, out) = state::run(s, &args, &call);
        (
            code,
            serde_json::from_str(&out).unwrap_or(Value::String(out)),
        )
    }

    fn working(s: &Store<MemBackend>, id: &str) -> Fence {
        s.create(
            id,
            Some("harness"),
            None,
            100,
            &Request::new(&format!("c-{id}"), "t", "t"),
        )
        .unwrap();
        let claim = BeadEventKind::Claim {
            holder: "dwarf-1".into(),
            lease_until: 200,
            stack: Stack::new(),
            stack_depth: 0,
            stack_max_depth: 4,
            persona: None,
            directed: None,
            account: None,
            launch: None,
        };
        let ev = BeadEvent {
            expect: BeadState::Ready,
            version: 0,
            kind: claim,
            actor: "dwarf-1".into(),
            at: Some(101),
        };
        let (_, fence) = s
            .claim(id, &ev, &Request::new(&format!("claim-{id}"), "t", "t"))
            .unwrap();
        fence.unwrap()
    }

    #[test_id(t8b1emp)]
    #[test]
    fn the_verbs_answer_applied_refused_not_applied_and_rejected_with_their_exit_codes() {
        let s = store();
        let fence = working(&s, "sp-a");
        let (code, out) = call(&s, "r1", &["submit-attempt", "attempt-1"]);
        assert_eq!((code, out["answer"].as_str()), (0, Some("not_applied")));
        let observed = |token: Rev| {
            json!({
                "fence": token, "record_rev": s.record("sp-a").unwrap().unwrap().mod_rev,
                "stack_depth": 0, "kept": {},
            })
            .to_string()
        };
        let submit = |attempt: &str, token: Rev| {
            call(
                &s,
                &format!("r-{attempt}"),
                &[
                    "submit-prepared",
                    "sp-a",
                    "--attempt",
                    attempt,
                    "--tip",
                    TIP,
                    "--observed",
                    &observed(token),
                    "--actor",
                    "dwarf-1",
                ],
            )
        };
        let (code, out) = submit("attempt-1", Rev::new(1, 7));
        assert_eq!(
            (code, out["reason"]["moved"].as_str()),
            (REFUSED, Some("holder"))
        );
        let (code, out) = submit("attempt-2", fence.token);
        assert_eq!((code, out["answer"].as_str()), (0, Some("applied")));
        let (code, out) = call(&s, "r3", &["submit-attempt", "attempt-2"]);
        assert_eq!((code, out["receipt"]["tip"].as_str()), (0, Some(TIP)));
        let (code, out) = call(&s, "r4", &["submit-attempt", "attempt-1"]);
        assert_eq!((code, out["answer"].as_str()), (0, Some("refused")));

        let fence = working(&s, "sp-b");
        let token = format!("{}.{}", fence.token.main, fence.token.sub);
        let (code, _) = call(
            &s,
            "r5",
            &[
                "reject-attempt",
                "sp-b",
                "--attempt",
                "attempt-3",
                "--fence",
                &token,
                "--tip",
                TIP,
                "--check",
                "lint",
                "--message",
                "boom",
                "--actor",
                "dwarf-1",
            ],
        );
        assert_eq!(code, 0);
        let (_, row) = call(&s, "r6", &["show", "sp-b"]);
        assert_eq!(row["bead"]["state"], "REWORK");
    }
}
