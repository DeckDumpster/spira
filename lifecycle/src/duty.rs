//! The duty machine: a thing an agent owes, with a deadline and optionally a condition. A duty
//! is WAITING or DUE until `done` or `withdraw` closes it with the words that did. DUE and the
//! `overdue` mark are set by whoever evaluates the condition and the clock; this machine keeps
//! them and returns a duty to WAITING when its condition changes and clears the mark when its
//! deadline moves. On a duty owed to the operator, what would loosen it is only asked for: it
//! is applied by his own reply to the request.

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

/// The comment author that is the operator; every agent posts under a name of its own.
pub const OPERATOR_AUTHOR: &str = "reader";

/// What a request asks the operator to allow.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Asked {
    Change {
        deadline: Option<i64>,
        condition: Option<Condition>,
        text: Option<String>,
    },
    Done {
        did: String,
    },
    Withdraw {
        reason: String,
    },
}

/// Where a request stands in front of the operator.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MarginThread {
    pub collection: String,
    pub thread: String,
    pub url: String,
}

/// A comment as the reader returned it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Comment {
    pub id: String,
    pub author: String,
    pub body: String,
    pub created_at_ms: u64,
}

/// The operator's reply that answered a request: his comment's id, words and time.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Reply {
    pub comment: String,
    pub words: String,
    pub at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Answer {
    Pending,
    Granted(Reply),
    Declined(Reply),
    /// The duty closed some other way first.
    Lapsed,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GrantRequest {
    /// `<duty-id>.r<n>`.
    pub id: String,
    pub asked: Asked,
    pub why: String,
    pub by: String,
    /// Epoch seconds.
    pub at: i64,
    pub thread: MarginThread,
    pub answer: Answer,
}

impl GrantRequest {
    /// The duty a request id names.
    pub fn duty_of(request: &str) -> Option<&str> {
        request.rsplit_once(".r").map(|(duty, _)| duty)
    }

    /// Whether `c` can answer this request: his, and written after it was made.
    pub fn answerable_by(&self, c: &Comment) -> bool {
        c.author == OPERATOR_AUTHOR && c.created_at_ms > (self.at.max(0) as u64) * 1_000
    }
}

/// Whether his words grant: the first word is "yes" or "ok".
fn grants(words: &str) -> bool {
    words.split_whitespace().next().is_some_and(|w| {
        let w = w.trim_matches(|c: char| !c.is_alphanumeric());
        w.eq_ignore_ascii_case("yes") || w.eq_ignore_ascii_case("ok")
    })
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
    /// Set only when the duty is made: its done takes his grant too.
    #[serde(default)]
    pub done_on_grant: bool,
    #[serde(default)]
    pub requests: Vec<GrantRequest>,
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
            done_on_grant: false,
            requests: Vec::new(),
        }
    }

    pub fn pending(&self) -> Option<&GrantRequest> {
        self.requests.iter().find(|r| r.answer == Answer::Pending)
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
    /// A comment on a pending request's thread: his answer to it.
    Answer {
        request: String,
        comment: Comment,
    },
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
            DutyEventKind::Answer { .. } => "Answer",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DutyEvent {
    pub expect: DutyState,
    pub version: Version,
    pub kind: DutyEventKind,
    /// How to put the change to the operator, when it takes his grant.
    pub asking: Option<Asking>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asking {
    pub why: String,
    pub by: String,
    pub at: i64,
    pub thread: MarginThread,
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
        DutyEventKind::Done { did: words } | DutyEventKind::Withdraw { reason: words } => {
            if words.trim().is_empty() {
                return illegal("without words");
            }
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
        DutyEventKind::Answer { request, comment } => {
            let Some(i) = row
                .requests
                .iter()
                .position(|r| &r.id == request && r.answer == Answer::Pending)
            else {
                return illegal("to a request that is not pending");
            };
            if !row.requests[i].answerable_by(comment) {
                return illegal("by a comment that is not the operator's reply");
            }
            let reply = Reply {
                comment: comment.id.clone(),
                words: comment.body.clone(),
                at_ms: comment.created_at_ms,
            };
            if grants(&comment.body) {
                let asked = row.requests[i].asked.clone();
                next.requests[i].answer = Answer::Granted(reply);
                enact(&mut next, &asked);
            } else {
                next.requests[i].answer = Answer::Declined(reply);
            }
        }
        kind => {
            let Some(asked) = needs_grant(row, kind) else {
                if let Some(asked) = unchallenged(row, kind) {
                    enact(&mut next, &asked);
                }
                next.version = row.version + 1;
                return Outcome::applied(next);
            };
            if let Some(p) = row.pending() {
                return Outcome::refuse(
                    row.clone(),
                    Refusal::RequestPending {
                        request: p.id.clone(),
                    },
                );
            }
            let Some(a) = ev.asking.as_ref().filter(|a| !a.why.trim().is_empty()) else {
                return Outcome::refuse(row.clone(), Refusal::GrantNeeded);
            };
            next.requests.push(GrantRequest {
                id: format!("{}.r{}", row.duty_id, row.requests.len() + 1),
                asked,
                why: a.why.clone(),
                by: a.by.clone(),
                at: a.at,
                thread: a.thread.clone(),
                answer: Answer::Pending,
            });
        }
    }
    next.version = row.version + 1;
    Outcome::applied(next)
}

/// The request `kind` amounts to when an owed duty will not take it on the session's word: a
/// later deadline, another condition or text, a withdrawal, and done where he asked for that.
fn needs_grant(row: &DutyRow, kind: &DutyEventKind) -> Option<Asked> {
    if !row.owed_to_operator {
        return None;
    }
    match kind {
        DutyEventKind::Change {
            deadline,
            condition,
            text,
        } => {
            let condition = condition
                .clone()
                .filter(|c| row.condition.as_ref() != Some(c));
            let text = text.clone().filter(|t| *t != row.text);
            (deadline.is_some_and(|d| d > row.deadline) || condition.is_some() || text.is_some())
                .then_some(Asked::Change {
                    deadline: *deadline,
                    condition,
                    text,
                })
        }
        DutyEventKind::Withdraw { reason } => Some(Asked::Withdraw {
            reason: reason.clone(),
        }),
        DutyEventKind::Done { did } if row.done_on_grant => Some(Asked::Done { did: did.clone() }),
        _ => None,
    }
}

/// What `kind` changes when it takes no grant. An owed duty's condition and text repeated as
/// they are change nothing, so a repeat cannot return a DUE duty to WAITING.
fn unchallenged(row: &DutyRow, kind: &DutyEventKind) -> Option<Asked> {
    Some(match kind {
        DutyEventKind::Change {
            deadline,
            condition,
            text,
        } => Asked::Change {
            deadline: *deadline,
            condition: condition.clone().filter(|_| !row.owed_to_operator),
            text: text.clone(),
        },
        DutyEventKind::Done { did } => Asked::Done { did: did.clone() },
        DutyEventKind::Withdraw { reason } => Asked::Withdraw {
            reason: reason.clone(),
        },
        _ => return None,
    })
}

fn enact(row: &mut DutyRow, asked: &Asked) {
    let (state, words) = match asked {
        Asked::Change {
            deadline,
            condition,
            text,
        } => {
            if let Some(d) = deadline {
                row.deadline = *d;
                row.overdue = false;
            }
            if let Some(c) = condition {
                row.condition = Some(c.clone());
                row.state = DutyState::Waiting;
            }
            if let Some(t) = text {
                row.text = t.clone();
            }
            return;
        }
        Asked::Done { did } => (DutyState::Done, did),
        Asked::Withdraw { reason } => (DutyState::Withdrawn, reason),
    };
    row.state = state;
    row.closed_with = Some(words.clone());
    for r in &mut row.requests {
        if r.answer == Answer::Pending {
            r.answer = Answer::Lapsed;
        }
    }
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
            asking: None,
        }
    }

    const MADE: i64 = 1_000;

    fn owed() -> DutyRow {
        let mut r = row();
        r.owed_to_operator = true;
        r.deadline = 500;
        r
    }

    fn asking(row: &DutyRow, kind: DutyEventKind) -> DutyEvent {
        DutyEvent {
            asking: Some(Asking {
                why: "blocked".into(),
                by: row.owner.clone(),
                at: MADE,
                thread: MarginThread {
                    collection: "col".into(),
                    thread: "th".into(),
                    url: "u".into(),
                },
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

    fn reply(author: &str, body: &str, at_ms: u64) -> Comment {
        Comment {
            id: "c1".into(),
            author: author.into(),
            body: body.into(),
            created_at_ms: at_ms,
        }
    }

    fn answer(row: &DutyRow, c: Comment) -> Outcome<DutyRow> {
        let request = row.requests[0].id.clone();
        apply(
            row,
            &ev(
                row,
                DutyEventKind::Answer {
                    request,
                    comment: c,
                },
            ),
        )
    }

    #[test_id(tj3acsg)]
    #[test]
    fn an_owed_duty_takes_nothing_that_loosens_it_on_the_sessions_word() {
        let loosening = [
            change(Some(501), None, None),
            change(None, Some("other"), None),
            change(None, None, Some("item-live")),
            DutyEventKind::Withdraw {
                reason: "moot".into(),
            },
        ];
        let mut due = owed();
        due.overdue = true;
        for kind in loosening {
            let bare = apply(&due, &ev(&due, kind.clone()));
            assert_eq!(bare.refusal, Some(Refusal::GrantNeeded), "{kind:?}");
            assert_eq!(bare.row, due);
            let o = apply(&due, &asking(&due, kind.clone()));
            assert!(o.applied, "{kind:?}");
            let request = o.row.pending().expect("a pending request");
            assert_eq!(
                (request.id.as_str(), request.why.as_str()),
                ("du-1.r1", "blocked")
            );
            let mut same = o.row.clone();
            same.requests.clear();
            same.version = due.version;
            assert_eq!(same, due, "{kind:?} changed the duty");
            let second = apply(&o.row, &asking(&o.row, kind));
            assert_eq!(
                second.refusal,
                Some(Refusal::RequestPending {
                    request: "du-1.r1".into()
                })
            );
        }
    }

    #[test_id(tl9tf0y)]
    #[test]
    fn an_owed_duty_is_still_done_and_brought_earlier_on_the_sessions_word() {
        let due = owed();
        let earlier = apply(&due, &ev(&due, change(Some(400), None, None))).row;
        assert_eq!((earlier.deadline, earlier.pending()), (400, None));
        let done = apply(&due, &ev(&due, DutyEventKind::Done { did: "x".into() })).row;
        assert_eq!((done.state, done.pending()), (DutyState::Done, None));
    }

    #[test_id(tdugxdt)]
    #[test]
    fn a_duty_done_only_on_grant_records_a_request_for_done() {
        let mut due = owed();
        due.done_on_grant = true;
        let kind = DutyEventKind::Done { did: "x".into() };
        let o = apply(&due, &asking(&due, kind));
        assert_eq!(
            (o.row.state, o.row.closed_with.as_deref()),
            (DutyState::Waiting, None)
        );
        let granted = answer(&o.row, reply(OPERATOR_AUTHOR, "ok", 2_000_000)).row;
        assert_eq!(
            (granted.state, granted.closed_with.as_deref()),
            (DutyState::Done, Some("x"))
        );
    }

    #[test_id(tq7j6up)]
    #[test]
    fn only_his_own_later_reply_answers_a_request_and_only_yes_or_ok_grants_it() {
        let due = owed();
        let asked = apply(&due, &asking(&due, change(Some(900), None, None))).row;
        for c in [
            reply("concierge", "yes", 2_000_000),
            reply(OPERATOR_AUTHOR, "yes", MADE as u64 * 1_000),
        ] {
            let o = answer(&asked, c.clone());
            assert!(!o.applied, "{c:?}");
            assert_eq!(o.row, asked);
        }
        for words in ["yes, move it", "OK", "Ok.", "**yes**"] {
            let o = answer(&asked, reply(OPERATOR_AUTHOR, words, 2_000_000)).row;
            assert_eq!((o.deadline, o.pending()), (900, None), "{words}");
        }
        for words in ["no, keep it", "okay", "not yet", "yesterday"] {
            let o = answer(&asked, reply(OPERATOR_AUTHOR, words, 2_000_000)).row;
            assert_eq!(o.deadline, 500, "{words}");
            assert!(
                matches!(&o.requests[0].answer, Answer::Declined(r) if r.words == words),
                "{words}: {:?}",
                o.requests[0].answer
            );
            let again = answer(&o, reply(OPERATOR_AUTHOR, "yes", 3_000_000));
            assert!(!again.applied, "a request is answered once");
        }
    }

    #[test_id(tbg2b3a)]
    #[test]
    fn a_request_lapses_when_its_duty_is_done_and_the_mark_is_never_cleared() {
        let due = owed();
        let asked = apply(&due, &asking(&due, change(Some(900), None, None))).row;
        let done = apply(&asked, &ev(&asked, DutyEventKind::Done { did: "x".into() })).row;
        assert_eq!(
            (done.pending(), &done.requests[0].answer),
            (None, &Answer::Lapsed)
        );
        let marked = apply(&row(), &ev(&row(), DutyEventKind::Owe)).row;
        assert!(marked.owed_to_operator);
        for kind in [change(Some(1), None, None), DutyEventKind::Owe] {
            assert!(apply(&marked, &ev(&marked, kind)).row.owed_to_operator);
        }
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
