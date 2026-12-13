//! The duty machine's verbs on the control store: `create-duty`, `show-duty`, `list-duties`,
//! `change-duty`, `close-duty`, and the two marks the scheduler sets, `mark-duty`; `duty-deadlines` reads the open duties by deadline. Every answer is JSON with real numbers and booleans; a
//! deadline is epoch seconds, which the `duty` tool reads from an RFC 3339 instant.

use lifecycle::duty::{Condition, DutyEventKind, DutyState};
use lifecycle::Refusal;
use serde_json::{json, Value};
use state_store::{Backend, Request};

use super::{cannot_tell, Call};
use crate::control::store::{DutyFilter, DutyMove, DutyRecord, NewDuty, Store};
use crate::{flag, CANNOT_TELL, REFUSED};

/// The verbs this module answers.
pub const VERBS: &[&str] = &[
    "create-duty",
    "show-duty",
    "list-duties",
    "change-duty",
    "close-duty",
    "mark-duty",
    "duty-deadlines",
];

/// The most duties one `list-duties` answers, and what it answers with no `--limit`.
pub const LIST_MAX: usize = 500;
pub const LIST_DEFAULT: usize = 100;

pub fn run<B: Backend>(store: &Store<B>, args: &[String], call: &Call) -> (i32, String) {
    let rest = &args[1..];
    match args.first().map(String::as_str) {
        Some("create-duty") => create(store, rest, call),
        Some("show-duty") => show(store, rest),
        Some("list-duties") => list(store, rest),
        Some("change-duty") => change(store, rest, call),
        Some("close-duty") => close(store, rest, call),
        Some("mark-duty") => mark(store, rest, call),
        Some("duty-deadlines") => deadlines(store, rest),
        other => (
            CANNOT_TELL,
            format!("{other:?} is not a control-store verb"),
        ),
    }
}

pub(super) fn view(d: &DutyRecord) -> Value {
    let row = &d.row;
    json!({
        "duty_id": row.duty_id,
        "owner": row.owner,
        "item": row.item,
        "condition": row.condition.as_ref().map(Condition::spec),
        "deadline": row.deadline,
        "text": row.text,
        "state": row.state.as_str(),
        "overdue": row.overdue,
        "closed_with": row.closed_with,
        "opened_at": d.opened_at,
        "closed_at": d.closed_at,
        "version": row.version,
    })
}

fn usage(verb: &str, why: &str) -> (i32, String) {
    (CANNOT_TELL, format!("{verb}: {why}"))
}

fn id_of(args: &[String], verb: &str) -> Result<String, (i32, String)> {
    args.first()
        .filter(|a| !a.starts_with("--"))
        .cloned()
        .ok_or_else(|| usage(verb, "missing <duty-id>"))
}

fn instant(args: &[String], verb: &str) -> Result<Option<i64>, (i32, String)> {
    flag(args, "--deadline")
        .map(|d| {
            d.parse::<i64>()
                .map_err(|_| usage(verb, "--deadline is epoch seconds"))
        })
        .transpose()
}

fn no_duty(id: &str) -> (i32, String) {
    (1, format!("no duty {id}"))
}

fn condition(
    args: &[String],
    item: Option<&str>,
    verb: &str,
) -> Result<Option<Condition>, (i32, String)> {
    flag(args, "--when")
        .map(|w| Condition::parse(&w, item).map_err(|e| usage(verb, &e)))
        .transpose()
}

fn create<B: Backend>(store: &Store<B>, args: &[String], call: &Call) -> (i32, String) {
    let verb = "create-duty";
    let (Some(text), Some(owner)) = (
        flag(args, "--text").filter(|t| !t.trim().is_empty()),
        flag(args, "--owner").filter(|o| !o.trim().is_empty()),
    ) else {
        return usage(verb, "--text and --owner are required");
    };
    let deadline = match instant(args, verb) {
        Ok(Some(d)) => d,
        Ok(None) => {
            return usage(
                verb,
                "--deadline is required: a duty with no deadline is refused",
            )
        }
        Err(e) => return e,
    };
    let item = flag(args, "--item").filter(|i| !i.is_empty());
    let condition = match condition(args, item.as_deref(), verb) {
        Ok(c) => c,
        Err(e) => return e,
    };
    let req = Request::new(call.request, &owner, "lc.create-duty");
    match store.create_duty(
        &NewDuty {
            owner: &owner,
            item: item.as_deref(),
            condition,
            deadline,
            text: &text,
        },
        call.now,
        &req,
    ) {
        Ok(d) => (0, view(&d).to_string()),
        Err(e) => cannot_tell(e),
    }
}

fn show<B: Backend>(store: &Store<B>, args: &[String]) -> (i32, String) {
    let id = match id_of(args, "show-duty") {
        Ok(i) => i,
        Err(e) => return e,
    };
    match store.duty(&id) {
        Ok(Some(d)) => (0, view(&d).to_string()),
        Ok(None) => no_duty(&id),
        Err(e) => cannot_tell(e),
    }
}

/// `list-duties [--owner O] [--item I] [--state S] [--condition C] [--overdue] [--limit N] [--after ID]`: the
/// open duties without `--state`, in id order; `next` is the `--after` of the following page.
fn list<B: Backend>(store: &Store<B>, args: &[String]) -> (i32, String) {
    let verb = "list-duties";
    let state = match flag(args, "--state") {
        None => None,
        Some(s) => match DutyState::from_str(&s) {
            Some(s) => Some(s),
            None => {
                return usage(
                    verb,
                    &format!("--state is WAITING, DUE, DONE or WITHDRAWN, not {s:?}"),
                )
            }
        },
    };
    let limit = match flag(args, "--limit").map(|l| l.parse::<usize>()) {
        None => LIST_DEFAULT,
        Some(Ok(n)) if (1..=LIST_MAX).contains(&n) => n,
        Some(_) => return usage(verb, &format!("--limit is 1 to {LIST_MAX}")),
    };
    let (owner, item, condition) = (
        flag(args, "--owner"),
        flag(args, "--item"),
        flag(args, "--condition"),
    );
    let filter = DutyFilter {
        owner: owner.as_deref(),
        item: item.as_deref(),
        state,
        overdue: args.iter().any(|a| a == "--overdue"),
        condition: condition.as_deref(),
    };
    match store.duties_page(&filter, flag(args, "--after").as_deref(), limit + 1) {
        Ok(mut found) => {
            let more = found.len() > limit;
            found.truncate(limit);
            let next = more
                .then(|| found.last().map(|d| d.row.duty_id.clone()))
                .flatten();
            (
                0,
                json!({ "duties": found.iter().map(view).collect::<Vec<_>>(), "next": next })
                    .to_string(),
            )
        }
        Err(e) => cannot_tell(e),
    }
}

fn moved(id: &str, verb: &str, out: state_store::Result<DutyMove>) -> (i32, String) {
    match out {
        Ok(DutyMove::Moved(d)) => (0, view(&d).to_string()),
        Ok(DutyMove::NoDuty) => no_duty(id),
        Ok(DutyMove::Refused(Refusal::Terminal { state })) => (REFUSED, format!("refused: {verb}: duty {id} is {state}; `duty add` records a new one")),
        Ok(DutyMove::Refused(Refusal::IllegalTransition { state, event })) => (REFUSED, format!("refused: {verb}: duty {id} is {state}: {event}; give words, or something to change")),
        Ok(DutyMove::Refused(r)) => (REFUSED, format!("refused: {verb}: duty {id} moved under the call ({r:?}); run it again")),
        Err(e) => cannot_tell(e),
    }
}

fn change<B: Backend>(store: &Store<B>, args: &[String], call: &Call) -> (i32, String) {
    let verb = "change-duty";
    let id = match id_of(args, verb) {
        Ok(i) => i,
        Err(e) => return e,
    };
    let deadline = match instant(args, verb) {
        Ok(d) => d,
        Err(e) => return e,
    };
    let current = match store.duty(&id) {
        Ok(Some(d)) => d,
        Ok(None) => return no_duty(&id),
        Err(e) => return cannot_tell(e),
    };
    let condition = match condition(args, current.row.item.as_deref(), verb) {
        Ok(c) => c,
        Err(e) => return e,
    };
    let text = flag(args, "--text");
    if deadline.is_none() && condition.is_none() && text.is_none() {
        return usage(verb, "name what changes: --by, --when or --text");
    }
    let req = Request::new(call.request, &current.row.owner, "lc.change-duty");
    moved(
        &id,
        verb,
        store.duty_event(
            &id,
            DutyEventKind::Change {
                deadline,
                condition,
                text,
            },
            call.now,
            &req,
        ),
    )
}

fn close<B: Backend>(store: &Store<B>, args: &[String], call: &Call) -> (i32, String) {
    let verb = "close-duty";
    let id = match id_of(args, verb) {
        Ok(i) => i,
        Err(e) => return e,
    };
    let (Some(exit), Some(words)) = (
        flag(args, "--exit"),
        flag(args, "--text").filter(|t| !t.trim().is_empty()),
    ) else {
        return usage(verb, "--exit done|withdrawn and --text are required");
    };
    let kind = match exit.as_str() {
        "done" => DutyEventKind::Done { did: words },
        "withdrawn" => DutyEventKind::Withdraw { reason: words },
        other => return usage(verb, &format!("--exit is done or withdrawn, not {other:?}")),
    };
    let req = Request::new(call.request, "duty", "lc.close-duty");
    moved(&id, verb, store.duty_event(&id, kind, call.now, &req))
}

/// `mark-duty ID --as due|overdue`: the scheduler's two marks, DUE when the condition holds and
/// the overdue mark when the deadline has passed.
fn mark<B: Backend>(store: &Store<B>, args: &[String], call: &Call) -> (i32, String) {
    let verb = "mark-duty";
    let id = match id_of(args, verb) {
        Ok(i) => i,
        Err(e) => return e,
    };
    let kind = match flag(args, "--as").as_deref() {
        Some("due") => DutyEventKind::Due,
        Some("overdue") => DutyEventKind::Overdue,
        other => return usage(verb, &format!("--as is due or overdue, not {other:?}")),
    };
    let req = Request::new(call.request, "duty", "lc.mark-duty");
    match store.duty_event(&id, kind, call.now, &req) {
        Ok(DutyMove::Refused(Refusal::IllegalTransition { state, event })) => (
            REFUSED,
            format!("refused: {verb}: duty {id} is {state}: {event}"),
        ),
        out => moved(&id, verb, out),
    }
}

/// `duty-deadlines [--through EPOCH] [--limit N]`: the open duties not yet overdue, soonest deadline first.
fn deadlines<B: Backend>(store: &Store<B>, args: &[String]) -> (i32, String) {
    let verb = "duty-deadlines";
    let through = match flag(args, "--through").map(|t| t.parse::<i64>()) {
        None => None,
        Some(Ok(t)) => Some(t),
        Some(Err(_)) => return usage(verb, "--through is epoch seconds"),
    };
    let limit = match flag(args, "--limit").map(|l| l.parse::<usize>()) {
        None => LIST_DEFAULT,
        Some(Ok(n)) if (1..=LIST_MAX).contains(&n) => n,
        Some(_) => return usage(verb, &format!("--limit is 1 to {LIST_MAX}")),
    };
    match store.duties_by_deadline(through, limit) {
        Ok(found) => (
            0,
            json!({ "duties": found.iter().map(view).collect::<Vec<_>>() }).to_string(),
        ),
        Err(e) => cannot_tell(e),
    }
}
