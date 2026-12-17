//! The duty machine: a thing an agent owes, with a deadline and optionally a condition. A duty
//! is WAITING or DUE until `done` or `withdraw` closes it with the words that did. DUE and the
//! `overdue` mark are set by whoever evaluates the condition and the clock; this machine keeps
//! them and returns a duty to WAITING when its condition changes and clears the mark when its
//! deadline moves. A duty owed to the operator is changed or closed only with his words.

use crate::bead::BeadState;
use crate::{Outcome, Refusal, Version};

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub enum DutyState {
    Waiting,
    Due,
    Done,
    Withdrawn,
}

impl DutyState {
    pub fn is_terminal(self) -> bool {
        matches!(self, DutyState::Done | DutyState::Withdrawn)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            DutyState::Waiting => "WAITING",
            DutyState::Due => "DUE",
            DutyState::Done => "DONE",
            DutyState::Withdrawn => "WITHDRAWN",
        }
    }

    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        Some(match s {
            "WAITING" => DutyState::Waiting,
            "DUE" => DutyState::Due,
            "DONE" => DutyState::Done,
            "WITHDRAWN" => DutyState::Withdrawn,
            _ => return None,
        })
    }
}

/// The closed list of condition names.
pub const CONDITIONS: [&str; 7] = [
    "item-state",
    "item-live",
    "round-finished",
    "fleet-idle",
    "release-active",
    "items-landed",
    "ask-answered",
];

/// One condition name from [`CONDITIONS`] with the argument it takes, if any.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Condition {
    pub name: String,
    pub arg: Option<String>,
}

impl Condition {
    /// `<name>[=<arg>]` for a duty on `item`; the refusal names what is missing or not allowed.
    pub fn parse(spec: &str, item: Option<&str>) -> Result<Condition, String> {
        let (name, arg) = match spec.split_once('=') {
            Some((n, a)) => (n, Some(a.to_string())),
            None => (spec, None),
        };
        let list = || CONDITIONS.join(", ");
        if !CONDITIONS.contains(&name) {
            return Err(format!(
                "--when {name:?} is not a condition; the conditions are {}",
                list()
            ));
        }
        let needs_item = matches!(name, "item-state" | "item-live");
        let names_its_rows = matches!(name, "items-landed" | "ask-answered");
        let takes_arg =
            names_its_rows || matches!(name, "item-state" | "round-finished" | "release-active");
        if needs_item && item.is_none() {
            return Err(format!("--when {name} needs --item <id>"));
        }
        if names_its_rows && item.is_some() {
            return Err(format!(
                "--when {name} takes no --item; a duty already on an item: withdraw it and add it again without one"
            ));
        }
        let needs_argument = || {
            format!(
                "--when {name} needs its argument: --when {name}=<{}>",
                arg_name(name)
            )
        };
        match (takes_arg, arg.as_deref()) {
            (true, None | Some("")) => Err(needs_argument()),
            (true, Some(a)) if name == "items-landed" && !a.split(',').all(is_id) => {
                Err(needs_argument())
            }
            (true, Some(a)) if name == "ask-answered" && !is_id(a) => Err(needs_argument()),
            (false, Some(_)) => Err(format!("--when {name} takes no argument")),
            (true, Some(a)) if name == "item-state" && BeadState::from_str(a).is_none() => {
                Err(format!("--when item-state={a} is not a bead state"))
            }
            _ => Ok(Condition {
                name: name.to_string(),
                arg,
            }),
        }
    }

    pub fn spec(&self) -> String {
        match &self.arg {
            Some(a) => format!("{}={a}", self.name),
            None => self.name.clone(),
        }
    }
}

/// One element of an id list: a separator or a space in it would name a row that never moves.
fn is_id(s: &str) -> bool {
    !s.is_empty() && !s.contains(|c: char| c == ',' || c.is_whitespace())
}

fn arg_name(name: &str) -> &'static str {
    match name {
        "item-state" => "STATE",
        "round-finished" => "repo",
        "items-landed" => "id,id,...",
        "ask-answered" => "ask-id",
        _ => "release",
    }
}

/// What the operator said in chat, and what was done about it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ChatAnswer {
    /// His words, verbatim.
    pub words: String,
    pub account: String,
    /// Epoch seconds.
    pub at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DutyRow {
    pub duty_id: String,
    pub owner: String,
    pub item: Option<String>,
    pub condition: Option<Condition>,
    /// Epoch seconds.
    pub deadline: i64,
    pub text: String,
    pub state: DutyState,
    pub overdue: bool,
    /// What was done, or why it was withdrawn.
    pub closed_with: Option<String>,
    pub version: Version,
    /// Once set, nothing clears it.
    #[serde(default)]
    pub owed_to_operator: bool,
    /// His words and the account, one for each change or close they allowed.
    #[serde(default)]
    pub chat_answers: Vec<ChatAnswer>,
}

impl DutyRow {
    pub fn open(
        duty_id: impl Into<String>,
        owner: impl Into<String>,
        item: Option<String>,
        condition: Option<Condition>,
        deadline: i64,
        text: impl Into<String>,
    ) -> Self {
        DutyRow {
            duty_id: duty_id.into(),
            owner: owner.into(),
            item,
            condition,
            deadline,
            text: text.into(),
            state: DutyState::Waiting,
            overdue: false,
            closed_with: None,
            version: 0,
            owed_to_operator: false,
            chat_answers: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub enum DutyEventKind {
    /// Each field given is replaced; a duty with a new condition is WAITING again, one with a new deadline is no longer overdue.
    Change {
        deadline: Option<i64>,
        condition: Option<Condition>,
        text: Option<String>,
    },
    /// The duty's condition holds: WAITING becomes DUE.
    Due,
    /// The deadline passed with the duty still open: the mark is set once and kept until the deadline moves.
    Overdue,
    Done {
        did: String,
    },
    Withdraw {
        reason: String,
    },
    /// Marks the duty owed to the operator.
    Owe,
}

impl DutyEventKind {
    fn name(&self) -> &'static str {
        match self {
            DutyEventKind::Change { .. } => "Change",
            DutyEventKind::Due => "Due",
            DutyEventKind::Overdue => "Overdue",
            DutyEventKind::Done { .. } => "Done",
            DutyEventKind::Withdraw { .. } => "Withdraw",
            DutyEventKind::Owe => "Owe",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DutyEvent {
    pub expect: DutyState,
    pub version: Version,
    pub kind: DutyEventKind,
    /// His words from chat, which a change or close of an owed duty takes.
    pub answer: Option<ChatAnswer>,
}

pub fn apply(row: &DutyRow, ev: &DutyEvent) -> Outcome<DutyRow> {
    if ev.expect != row.state {
        return Outcome::refuse(
            row.clone(),
            Refusal::ExpectMismatch {
                expected: ev.expect.as_str().into(),
                actual: row.state.as_str().into(),
            },
        );
    }
    if ev.version != row.version {
        return Outcome::refuse(
            row.clone(),
            Refusal::StaleVersion {
                given: ev.version,
                current: row.version,
            },
        );
    }
    if row.state.is_terminal() {
        return Outcome::refuse(
            row.clone(),
            Refusal::Terminal {
                state: row.state.as_str().into(),
            },
        );
    }
    let illegal = |what: &str| {
        Outcome::refuse(
            row.clone(),
            Refusal::IllegalTransition {
                state: row.state.as_str().into(),
                event: format!("{} {what}", ev.kind.name()),
            },
        )
    };
    match &ev.kind {
        DutyEventKind::Change {
            deadline,
            condition,
            text,
        } => {
            if deadline.is_none() && condition.is_none() && text.is_none() {
                return illegal("with nothing to change");
            }
            if text.as_deref().is_some_and(|t| t.trim().is_empty()) {
                return illegal("to empty text");
            }
        }
        DutyEventKind::Done { did: words } | DutyEventKind::Withdraw { reason: words }
            if words.trim().is_empty() =>
        {
            return illegal("without words");
        }
        _ => {}
    }
    let mut next = row.clone();
    match &ev.kind {
        DutyEventKind::Due if row.state != DutyState::Waiting => {
            return illegal("on a duty that is not waiting")
        }
        DutyEventKind::Due => next.state = DutyState::Due,
        DutyEventKind::Overdue if row.overdue => return illegal("on a duty already overdue"),
        DutyEventKind::Overdue => next.overdue = true,
        DutyEventKind::Owe => next.owed_to_operator = true,
        DutyEventKind::Change {
            deadline,
            condition,
            text,
        } => {
            if let Some(refused) = his_words(row, ev, &mut next) {
                return refused;
            }
            if let Some(d) = deadline {
                next.deadline = *d;
                next.overdue = false;
            }
            if let Some(c) = condition {
                next.condition = Some(c.clone());
                next.state = DutyState::Waiting;
            }
            if let Some(t) = text {
                next.text = t.clone();
            }
        }
        DutyEventKind::Done { did: words } | DutyEventKind::Withdraw { reason: words } => {
            if let Some(refused) = his_words(row, ev, &mut next) {
                return refused;
            }
            next.state = if matches!(ev.kind, DutyEventKind::Done { .. }) {
                DutyState::Done
            } else {
                DutyState::Withdrawn
            };
            next.closed_with = Some(words.clone());
        }
    }
    next.version = row.version + 1;
    Outcome::applied(next)
}

/// Records his words on `next`; refuses an owed duty that was handed none.
fn his_words(row: &DutyRow, ev: &DutyEvent, next: &mut DutyRow) -> Option<Outcome<DutyRow>> {
    let given = ev
        .answer
        .as_ref()
        .filter(|a| !a.words.trim().is_empty() && !a.account.trim().is_empty());
    match given {
        Some(a) => next.chat_answers.push(a.clone()),
        None if row.owed_to_operator => {
            return Some(Outcome::refuse(row.clone(), Refusal::HisWordsNeeded))
        }
        None => {}
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row() -> DutyRow {
        DutyRow::open("du-1", "concierge", Some("sp-a".into()), None, 100, "reply")
    }

    fn ev(row: &DutyRow, kind: DutyEventKind) -> DutyEvent {
        DutyEvent {
            expect: row.state,
            version: row.version,
            kind,
            answer: None,
        }
    }

    fn owed() -> DutyRow {
        let mut r = row();
        r.owed_to_operator = true;
        r.deadline = 500;
        r
    }

    fn told(row: &DutyRow, kind: DutyEventKind) -> DutyEvent {
        DutyEvent {
            answer: Some(ChatAnswer {
                words: "yes, do that".into(),
                account: "did it".into(),
                at: 1_000,
            }),
            ..ev(row, kind)
        }
    }

    fn change(deadline: Option<i64>, text: Option<&str>, when: Option<&str>) -> DutyEventKind {
        DutyEventKind::Change {
            deadline,
            condition: when.map(|w| Condition::parse(w, Some("sp-a")).unwrap()),
            text: text.map(String::from),
        }
    }

    #[test_id(tj3acsg)]
    #[test]
    fn an_owed_duty_is_moved_and_closed_only_with_his_words_and_keeps_them() {
        let mut due = owed();
        due.overdue = true;
        for kind in [
            change(Some(400), None, None),
            change(Some(501), None, None),
            change(None, Some("other"), None),
            change(None, None, Some("item-live")),
            DutyEventKind::Done { did: "x".into() },
            DutyEventKind::Withdraw {
                reason: "moot".into(),
            },
        ] {
            let bare = apply(&due, &ev(&due, kind.clone()));
            assert_eq!(bare.refusal, Some(Refusal::HisWordsNeeded), "{kind:?}");
            assert_eq!(bare.row, due);
            let mut wordless = told(&due, kind.clone());
            wordless.answer.as_mut().unwrap().words = " ".into();
            assert!(!apply(&due, &wordless).applied, "{kind:?}");
            let o = apply(&due, &told(&due, kind.clone()));
            assert!(o.applied, "{kind:?}");
            assert_eq!(o.row.chat_answers, [told(&due, kind).answer.unwrap()]);
        }
        let marked = apply(&row(), &ev(&row(), DutyEventKind::Owe)).row;
        assert!(marked.owed_to_operator);
        let moved = apply(&marked, &told(&marked, change(Some(1), None, None))).row;
        assert!(moved.owed_to_operator, "the mark is never cleared");
    }

    #[test_id(txlx9va)]
    #[test]
    fn a_changed_condition_returns_a_due_duty_to_waiting_and_a_changed_deadline_clears_overdue() {
        let mut due = row();
        due.state = DutyState::Due;
        due.overdue = true;
        let c = Condition::parse("item-live", Some("sp-a")).unwrap();
        let o = apply(
            &due,
            &ev(
                &due,
                DutyEventKind::Change {
                    deadline: None,
                    condition: Some(c),
                    text: None,
                },
            ),
        );
        assert_eq!((o.row.state, o.row.overdue), (DutyState::Waiting, true));
        let o = apply(
            &due,
            &ev(
                &due,
                DutyEventKind::Change {
                    deadline: Some(200),
                    condition: None,
                    text: None,
                },
            ),
        );
        assert_eq!(
            (o.row.state, o.row.overdue, o.row.deadline),
            (DutyState::Due, false, 200)
        );
    }

    #[test_id(tvcefo5)]
    #[test]
    fn due_moves_only_a_waiting_duty_and_overdue_marks_an_open_duty_once() {
        let waiting = row();
        let due = apply(&waiting, &ev(&waiting, DutyEventKind::Due)).row;
        assert_eq!(due.state, DutyState::Due);
        assert!(
            !apply(&due, &ev(&due, DutyEventKind::Due)).applied,
            "a DUE duty is not made DUE again"
        );
        let late = apply(&due, &ev(&due, DutyEventKind::Overdue)).row;
        assert_eq!((late.state, late.overdue), (DutyState::Due, true));
        assert!(
            !apply(&late, &ev(&late, DutyEventKind::Overdue)).applied,
            "overdue is marked once"
        );
        let late_waiting = apply(&waiting, &ev(&waiting, DutyEventKind::Overdue)).row;
        assert_eq!(
            (late_waiting.state, late_waiting.overdue),
            (DutyState::Waiting, true)
        );
        let closed = apply(
            &waiting,
            &ev(&waiting, DutyEventKind::Done { did: "x".into() }),
        )
        .row;
        assert!(!apply(&closed, &ev(&closed, DutyEventKind::Overdue)).applied);
        assert!(!apply(&closed, &ev(&closed, DutyEventKind::Due)).applied);
    }

    #[test_id(tkfkvjx)]
    #[test]
    fn a_closed_duty_refuses_every_exit_and_is_unchanged() {
        let closed = apply(
            &row(),
            &ev(&row(), DutyEventKind::Done { did: "sent".into() }),
        )
        .row;
        assert_eq!(
            (closed.state, closed.closed_with.as_deref()),
            (DutyState::Done, Some("sent"))
        );
        for kind in [
            DutyEventKind::Withdraw {
                reason: "moot".into(),
            },
            DutyEventKind::Change {
                deadline: Some(1),
                condition: None,
                text: None,
            },
        ] {
            let o = apply(&closed, &ev(&closed, kind));
            assert_eq!(
                o.refusal,
                Some(Refusal::Terminal {
                    state: "DONE".into()
                })
            );
            assert_eq!(o.row, closed);
        }
    }

    #[test_id(tw0si4l)]
    #[test]
    fn an_exit_without_words_and_a_change_of_nothing_are_refused() {
        assert!(
            !apply(
                &row(),
                &ev(&row(), DutyEventKind::Withdraw { reason: " ".into() })
            )
            .applied
        );
        assert!(
            !apply(
                &row(),
                &ev(
                    &row(),
                    DutyEventKind::Change {
                        deadline: None,
                        condition: None,
                        text: None
                    }
                )
            )
            .applied
        );
    }

    #[test_id(t2ku7le)]
    #[test]
    fn a_condition_takes_the_argument_and_item_its_name_requires() {
        assert_eq!(
            Condition::parse("fleet-idle", None).unwrap().spec(),
            "fleet-idle"
        );
        assert_eq!(
            Condition::parse("item-state=LANDED", Some("sp-a"))
                .unwrap()
                .spec(),
            "item-state=LANDED"
        );
        assert!(Condition::parse("item-state=LANDED", None).is_err());
        assert!(Condition::parse("item-live", None).is_err());
        assert!(Condition::parse("round-finished", None).is_err());
        assert!(Condition::parse("release-active=", None).is_err());
        assert!(Condition::parse("fleet-idle=x", None).is_err());
        assert!(Condition::parse("item-state=NOPE", Some("sp-a")).is_err());
        let e = Condition::parse("when-ever", None).unwrap_err();
        assert!(CONDITIONS.iter().all(|c| e.contains(c)), "{e}");
    }

    #[test_id(tlvvalb)]
    #[test]
    fn a_condition_on_listed_items_or_an_ask_needs_its_ids_and_takes_no_item() {
        for spec in [
            "items-landed=sp-a,sp-b",
            "items-landed=sp-a",
            "ask-answered=sp-q",
        ] {
            assert_eq!(Condition::parse(spec, None).unwrap().spec(), spec);
            let e = Condition::parse(spec, Some("sp-x")).unwrap_err();
            assert!(e.contains("takes no --item"), "{e}");
        }
        for (spec, takes) in [
            ("items-landed", "items-landed=<id,id,...>"),
            ("items-landed=", "items-landed=<id,id,...>"),
            ("items-landed=sp-a,,sp-b", "items-landed=<id,id,...>"),
            ("items-landed=sp-a,", "items-landed=<id,id,...>"),
            ("items-landed=sp-a, sp-b", "items-landed=<id,id,...>"),
            ("ask-answered", "ask-answered=<ask-id>"),
            ("ask-answered=", "ask-answered=<ask-id>"),
            ("ask-answered=sp-q,sp-r", "ask-answered=<ask-id>"),
        ] {
            let e = Condition::parse(spec, None).unwrap_err();
            assert!(e.contains(takes), "{spec}: {e}");
        }
    }

    #[test_id(t9yqv68)]
    #[test]
    fn states_round_trip_their_names() {
        for s in [
            DutyState::Waiting,
            DutyState::Due,
            DutyState::Done,
            DutyState::Withdrawn,
        ] {
            assert_eq!(DutyState::from_str(s.as_str()), Some(s));
        }
    }
}
