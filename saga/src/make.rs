//! Entries written by hand, for the tests of whatever reads a saga.

use crate::{
    Body, Busy, Declares, Entry, Kind, Outcome, Speaker, Spent, Told, Told2Agent, Why, VERSION,
};

fn line(body: Body) -> String {
    Entry::new(0, body).line()
}

pub fn opened() -> String {
    line(Body::SessionOpened {
        version: VERSION,
        tool: "stand-in".into(),
        model: Told::Not,
        session: Told::Full("s1".into()),
        declares: Declares::default(),
    })
}

pub fn said(text: &str) -> String {
    line(Body::Message {
        speaker: Speaker::Agent,
        sort: Default::default(),
        text: text.into(),
    })
}

pub fn busy() -> String {
    line(Body::StillWorking {
        busy: Busy::Model,
        moved: true,
        request: Told::Not,
        context_tokens: Told::Not,
    })
}

pub fn call(id: &str, name: &str, input: serde_json::Value) -> String {
    let kind = match name {
        "Edit" | "Write" | "NotebookEdit" => Kind::Edit,
        "Bash" => Kind::Execute,
        "Read" => Kind::Read,
        _ => Kind::Other,
    };
    let background = input["run_in_background"] == true;
    line(Body::CallStarted {
        id: id.into(),
        kind,
        name: name.into(),
        input,
        background: Told::Full(background),
        speaker: Speaker::Agent,
    })
}

pub fn ended(id: &str, output: &str) -> String {
    line(Body::CallEnded {
        id: id.into(),
        outcome: Outcome::Done,
        exit: Told::Not,
        output: Told::Full(output.into()),
    })
}

pub fn from_spira(kind: Told2Agent, text: &str) -> String {
    line(Body::FromSpira {
        kind,
        text: text.into(),
    })
}

/// A turn the tool reported ending, having spent nothing it told of.
pub fn turn_end(outcome: Outcome, why: Why, detail: &str) -> String {
    line(Body::TurnEnded {
        outcome,
        why,
        label: Told::Full("success".into()),
        detail: Told::Full(detail.into()),
        spent: Some(Spent::default()),
    })
}

/// The account's refusal, announced before any turn's end.
pub fn account_refused(resets_at: Option<i64>) -> String {
    line(Body::TurnEnded {
        outcome: Outcome::Refused,
        why: Why::AccountRefused {
            resets_at: Told::of(resets_at),
        },
        label: Told::Not,
        detail: Told::Not,
        spent: None,
    })
}
