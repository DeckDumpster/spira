//! The ask machine's verbs on the control store, answering as their dolt paths do:
//! `create-ask`, `show-ask`, `list-asks`, `close-ask`, `class-ask`, and the follow-through duty an answer is
//! owed, `list-ask-duties-owed` and `open-ask-duty`, and the note it owes its item,
//! `list-ask-notes-owed` and `settle-ask-note`. An ask's bead is the planning
//! plane's: closing the ask writes its state here, and the bead's status is written from it.

use lifecycle::ask::AskEventKind;
use serde_json::{json, Value};
use state_store::{Backend, Request};

use super::{cannot_tell, duties, number, text, Call};
use crate::control::store::{AskClass, AskClose, AskRecord, Classed, DutyRecord, Store};
use crate::cutover::is_row_key;
use crate::{flag, CANNOT_TELL, REFUSED};

/// The verbs this module answers.
pub const VERBS: &[&str] = &[
    "create-ask",
    "show-ask",
    "list-asks",
    "close-ask",
    "class-ask",
    "list-ask-duties-owed",
    "open-ask-duty",
    "list-ask-notes-owed",
    "settle-ask-note",
];

pub fn run<B: Backend>(store: &Store<B>, args: &[String], call: &Call) -> (i32, String) {
    let rest = &args[1..];
    match args.first().map(String::as_str) {
        Some("create-ask") => create(store, rest, call),
        Some("show-ask") => show(store, rest),
        Some("list-asks") => list(store, rest),
        Some("close-ask") => close(store, rest, call),
        Some("class-ask") => class(store, rest, call),
        Some("list-ask-duties-owed") => owed(store),
        Some("open-ask-duty") => open_duty(store, rest, call),
        Some("list-ask-notes-owed") => notes_owed(store),
        Some("settle-ask-note") => settle_note(store, rest, call),
        other => (
            CANNOT_TELL,
            format!("{other:?} is not a control-store verb"),
        ),
    }
}

/// `create-ask <id> [--work-bead W] [--subject S]`: an ask that exists already is left as it is.
fn create<B: Backend>(store: &Store<B>, args: &[String], call: &Call) -> (i32, String) {
    let prefix = match call.inputs.row_prefix() {
        Ok(p) => p,
        Err(e) => return (CANNOT_TELL, format!("cannot tell: create-ask: {e}")),
    };
    let Some(id) = args.first().filter(|i| is_row_key(&prefix, i)) else {
        return (
            CANNOT_TELL,
            "create-ask: missing or malformed <ask-id>".into(),
        );
    };
    let work = flag(args, "--work-bead").filter(|w| !w.is_empty());
    if work.as_deref().is_some_and(|w| !is_row_key(&prefix, w)) {
        return (
            CANNOT_TELL,
            "create-ask: --work-bead is not a bead id".into(),
        );
    }
    let subject = flag(args, "--subject").filter(|s| !s.is_empty());
    let req = Request::new(call.request, "create-ask", "lc.create-ask");
    match store.create_ask(id, work.as_deref(), subject.as_deref(), call.now, &req) {
        Ok(()) => (0, String::new()),
        Err(e) => cannot_tell(e),
    }
}

fn view(a: &AskRecord) -> Value {
    let row = &a.row;
    json!({
        "ask_id": row.ask_id,
        "state": row.state.as_str(),
        "subject": a.subject,
        "work_bead": row.work_bead,
        "closed_by": row.closed_by,
        "quote": row.quote,
        "channel": row.channel,
        "version": row.version,
        "class": a.class,
    })
}

/// `show-ask <id>`: the ask, or exit 1 with `{}`.
fn show<B: Backend>(store: &Store<B>, args: &[String]) -> (i32, String) {
    let Some(id) = args.first() else {
        return (CANNOT_TELL, "show-ask: missing <ask-id>".into());
    };
    match store.ask(id) {
        Ok(Some(a)) => (0, view(&a).to_string()),
        Ok(None) => (1, "{}".into()),
        Err(e) => cannot_tell(e),
    }
}

/// `list-asks [--bare] [--ids a,...] [--state S]` (OPEN by default, `ALL` for every state and the
/// default with `--ids`, which reads those asks by id), oldest first. An ask's title is its
/// bead's, a planning field this plane does not keep; `--bare` leaves it unjoined.
fn list<B: Backend>(store: &Store<B>, args: &[String]) -> (i32, String) {
    let ids = super::csv(flag(args, "--ids"));
    let default = if ids.is_some() { "ALL" } else { "OPEN" };
    let state = flag(args, "--state").unwrap_or_else(|| default.into());
    let read = match &ids {
        Some(ids) => store.asks_named(ids).map(|mut asks| {
            asks.retain(|a| state == "ALL" || a.row.state.as_str() == state);
            asks
        }),
        None if state == "ALL" => store.asks(),
        None => {
            lifecycle::ask::AskState::from_str(&state).map_or(Ok(Vec::new()), |s| store.asks_in(s))
        }
    };
    let mut asks = match read {
        Ok(a) => a,
        Err(e) => return cannot_tell(e),
    };
    asks.sort_by(|a, b| (a.opened_at, &a.row.ask_id).cmp(&(b.opened_at, &b.row.ask_id)));
    let rows: Vec<Value> = asks
        .iter()
        .map(|a| {
            let row = &a.row;
            json!({
                "ask_id": row.ask_id,
                "state": row.state.as_str(),
                "work_bead": row.work_bead,
                "closed_by": row.closed_by,
                "quote": row.quote,
                "channel": row.channel,
                "version": number(Some(row.version as i64)),
                "opened_at": number(Some(a.opened_at)),
                "closed_at": number(a.closed_at),
                "class": a.class,
                "title": text(None),
            })
        })
        .collect();
    (
        0,
        serde_json::to_string_pretty(&Value::Array(rows)).unwrap_or_default(),
    )
}

/// `close-ask <id> --exit answered|default|withdrawn --quote Q --actor A [--channel C]
/// [--message-id M]`. A closed ask is refused. The composed verb also takes `--account T`, said
/// on the decision bead's close and kept off this record.
fn close<B: Backend>(store: &Store<B>, args: &[String], call: &Call) -> (i32, String) {
    let Some(id) = args.first() else {
        return (CANNOT_TELL, "close-ask: missing <ask-id>".into());
    };
    let (Some(exit), Some(actor)) = (flag(args, "--exit"), flag(args, "--actor")) else {
        return (
            CANNOT_TELL,
            "close-ask: --exit and --actor are required".into(),
        );
    };
    let quote = flag(args, "--quote").unwrap_or_default();
    let kind = match exit.as_str() {
        "answered" => AskEventKind::Answer {
            quote,
            channel: flag(args, "--channel").unwrap_or_default(),
        },
        "default" => AskEventKind::TakeDefault { quote },
        "withdrawn" => AskEventKind::Withdraw { quote },
        other => {
            return (
                CANNOT_TELL,
                format!("close-ask: --exit is answered, default or withdrawn, not {other:?}"),
            )
        }
    };
    let answered = matches!(kind, AskEventKind::Answer { .. });
    if matches!(&kind, AskEventKind::Answer { channel, .. } if channel.is_empty()) {
        return (
            CANNOT_TELL,
            "close-ask: an answer names its --channel (pane, mail, chat)".into(),
        );
    }
    let message_id = flag(args, "--message-id")
        .filter(|m| !m.is_empty())
        .unwrap_or_else(|| id.clone());
    let req = Request::new(call.request, &actor, "lc.close-ask");
    match store.close_ask(id, kind, &actor, &message_id, call.now, &req) {
        Ok(AskClose::Closed) => {
            // The ask is answered whatever happens here; a duty not opened stays owed.
            if answered {
                if let Err(e) = open_owed(store, id, call) {
                    eprintln!("spira-lc close-ask: {id} is answered; its follow-through duty is still owed: {e}");
                }
            }
            (0, String::new())
        }
        Ok(AskClose::NoAsk) => (
            1,
            format!("close-ask: {id} is no ask; a mail-only ask is closed with resolve {id} \"<reason>\""),
        ),
        Ok(AskClose::Refused(r)) => (REFUSED, format!("refused: {:?}", Some(r))),
        Ok(AskClose::LostRace) => (REFUSED, "refused: lost the race to another writer".into()),
        Err(e) => cannot_tell(e),
    }
}

/// `class-ask <id> --class <json> --actor A`: how an answered ask's answer is classed, said
/// again as often as it is corrected.
fn class<B: Backend>(store: &Store<B>, args: &[String], call: &Call) -> (i32, String) {
    let (Some(id), Some(class), Some(actor)) =
        (args.first(), flag(args, "--class"), flag(args, "--actor"))
    else {
        return (
            CANNOT_TELL,
            "usage: class-ask <ask-id> --class <json> --actor A".into(),
        );
    };
    let class: AskClass = match serde_json::from_str(&class) {
        Ok(c) => c,
        Err(e) => return (CANNOT_TELL, format!("class-ask: --class: {e}")),
    };
    let headings = [
        class.law.is_some(),
        class.one_off.is_some(),
        class.missed.is_some(),
    ];
    if headings.iter().filter(|h| **h).count() != 1 {
        return (
            CANNOT_TELL,
            "class-ask: --class names one of law, one_off or missed".into(),
        );
    }
    let req = Request::new(call.request, &actor, "lc.class-ask");
    match store.class_ask(id, class, &req) {
        Ok(Classed::Done) => (0, String::new()),
        Ok(Classed::NoAsk) => (1, format!("class-ask: {id} is no ask")),
        Ok(Classed::NotAnswered(state)) => (
            REFUSED,
            format!(
                "refused: {id} reads {}; only an answer is classed",
                state.as_str()
            ),
        ),
        Ok(Classed::LostRace) => (REFUSED, "refused: lost the race to another writer".into()),
        Err(e) => cannot_tell(e),
    }
}

fn open_owed<B: Backend>(
    store: &Store<B>,
    ask: &str,
    call: &Call,
) -> Result<Option<DutyRecord>, String> {
    let within = call.inputs.ask_followthrough_s()?;
    let within = i64::try_from(within).map_err(|e| e.to_string())?;
    let req = Request::new(call.request, "duty", "lc.open-ask-duty");
    store
        .open_ask_duty(ask, within, call.now, &req)
        .map_err(|e| e.to_string())
}

/// `list-ask-duties-owed`: the answered asks whose follow-through duty is not yet open.
fn owed<B: Backend>(store: &Store<B>) -> (i32, String) {
    match store.ask_duties_owed() {
        Ok(ids) => (0, json!(ids).to_string()),
        Err(e) => cannot_tell(e),
    }
}

/// `list-ask-notes-owed`: the answered asks whose item does not yet hold the answer.
fn notes_owed<B: Backend>(store: &Store<B>) -> (i32, String) {
    match store.ask_notes_owed() {
        Ok(ids) => (0, json!(ids).to_string()),
        Err(e) => cannot_tell(e),
    }
}

/// `settle-ask-note <ask-id>`: said by `note-ask-answer` once the note is written.
fn settle_note<B: Backend>(store: &Store<B>, args: &[String], call: &Call) -> (i32, String) {
    let Some(id) = args.first() else {
        return (CANNOT_TELL, "settle-ask-note: missing <ask-id>".into());
    };
    let req = Request::new(call.request, "ask-note", "lc.settle-ask-note");
    match store.settle_ask_note(id, &req) {
        Ok(()) => (0, String::new()),
        Err(e) => cannot_tell(e),
    }
}

/// `open-ask-duty <ask-id>`: the duty it opened, or `{}` when the ask is owed none.
fn open_duty<B: Backend>(store: &Store<B>, args: &[String], call: &Call) -> (i32, String) {
    let Some(id) = args.first() else {
        return (CANNOT_TELL, "open-ask-duty: missing <ask-id>".into());
    };
    match open_owed(store, id, call) {
        Ok(Some(d)) => (0, duties::view(&d).to_string()),
        Ok(None) => (0, "{}".into()),
        Err(e) => cannot_tell(e),
    }
}
