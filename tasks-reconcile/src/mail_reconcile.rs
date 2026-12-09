//! # mail.answers — contract
//!
//! Family B of the scheduler consolidation, ported. The sections below are the contract page `wiki/projects/spira/designs/tasks/mail-reconcile.md`.
//!
//! ## Tick
//!
//! - Cadence **60 s** (unit: `OnBootSec=1min`, `OnUnitActiveSec=1min`, `AccuracySec=10s`,
//!   `Persistent=true` — which does nothing on a monotonic timer). First tick 60 s after boot.
//! - Also woken by `mail.arrived` (the S9 source replacing mail-deliver): a delivery observes
//!   the unread mail at once, leaving the cadence as it was. Replies are read only on the
//!   cadence, which is what [`MAX_ATTEMPTS`] counts.
//! - Single-flight on the cadence: a tick that lands while an observe is outstanding is dropped
//!   (the next tick repeats the whole pass anyway, `reconcile.rs:195`). A wake's observe is
//!   outside it.
//!
//! ## Observe
//!
//! `mail.answers.observe` returns:
//!
//! ```text
//! Snapshot { replies: Vec<Reply>, unread: BTreeMap<mailbox, BTreeMap<id, {from,subject,kind,at}>> }
//! Reply { key, in_reply_to, actor, para, body, orig: Option<Orig>, done: BTreeSet<String>, fails: BTreeMap<String,u32> }
//! Orig  { bead, kind, work_bead, subject }
//! ```
//!
//! - Replies: every message in `<SPIRA_MAIL>/*/{new,cur}` younger than `WINDOW_S` = 3 days
//!   (`reconcile.rs:24,210-214`) with an `In-Reply-To` and kind ≠ `revision` (`:217`), keyed
//!   by its own Message-ID or the filename stem (`:220-221`), skipping those whose ledger says
//!   `complete` (`:226`). The original is found by `find_message_by_id` (`:121`). The maildir
//!   is mail's own store, so reading it is asking the component that decides.
//! - `unread`: for each mailbox `SPIRA_MAIL_READERS` registers, and no other, every message
//!   `maildir::is_unread` calls unread, by its file name before `:2,`.
//! - `done`/`fails`: the per-message ledger under `<SPIRA_RUN>/mail-reconcile/<key>`
//!   (`main.rs:320`, `reconcile.rs:41-46`). Moves to the task's carried state is **not**
//!   proposed: the ledger is what makes a store outage converge, and it must survive a
//!   restart (Probe/Timer do not, `runtime/src/event.rs:290-292`). It stays a file the observe
//!   reads and the act appends.
//! - Bead state the decision needs (`bead_status` after a failed close, `reconcile.rs:148`) is
//!   read in the act, not the observe, because it is only needed on a failure path.
//! - Store verbs: none in observe. Today the pass forks nothing to observe.
//!
//! ## Decide
//!
//! `decide(&Snapshot) -> Vec<Act>` — the branch structure of `apply` (`reconcile.rs:119-193`)
//! lifted out of IO. Per reply, by original kind:
//!
//! | Original | Acts |
//! |---|---|
//! | has bead, kind not question/decision/suit | `note` the orig bead (`:139-141`) |
//! | has bead, tracked kind, no `close` mark | `close` the tracking bead (`:142-165`); on refusal (exit 3) `note` + `inbox` once (`:149-160`) |
//! | has work bead | `note` it if no orig bead (`:169-172`); `lift` (`spira-lc reply`) (`:173-177`) |
//! | bead of kind question/decision | `answer` (`spira-lc close-ask --exit answered`) (`:180-186`) |
//! | any step at `MAX_ATTEMPTS` = 30 fails | mark abandoned; one `abandoned-inbox` row (`:25,86-89,188-191`) |
//!
//! The replies carry no state in the scheduler (the ledger is the state). The one carry is
//! `published`, what is retained on `mail/<mailbox>/<id>`: a mailbox whose unread set differs
//! from it gets a `publish`, split to fit the journal. Publishes pending together run in no
//! order, so each carries its pass's sequence and a topic told a later one is left alone. A
//! failed or lost publish leaves its ids unknown (null), so the next pass sets or clears each
//! again. Fixtures: the eight tests at
//! `reconcile.rs:290-410` (close+lift+answer; second pass silent; duplicate Message-ID once;
//! store down then up; refused close → one note + one inbox row; routed question; notice;
//! empty body).
//!
//! ## Act
//!
//! | Effect | Class | Deadline | Idempotency key | Refuses |
//! |---|---|---|---|---|
//! | `mail.answers.note` | store | 15 s | `<msgid>/note-orig\|note-work\|refused-note` | empty bead id; writes through `bdq note` today (`bead.rs:339`) |
//! | `mail.answers.close` | store | 15 s | `<msgid>/close` | a typed `LcError::Refused` answers `<msgid>/close:refused` and is reported, not retried; notes every upstream dep of a question/decision (`bead.rs:352-366`) |
//! | `mail.answers.lift` | store | 15 s | `<msgid>/lift` | terminal work bead (no-op, `lc.rs:46-49`); exit 1/3 quiet (`lc.rs:56`) |
//! | `mail.answers.answer` | store | 15 s | `<msgid>/answer` | exit 1 (legacy ask, no row) and 3 (closed) quiet (`lc.rs:65-73`) |
//! | `mail.answers.inbox` | host | 10 s | `<msgid>/refused-inbox\|abandoned-inbox` | writes the concierge maildir (`reconcile.rs:108-116`) |
//! | `mail.publish` | host | 10 s | `mail/<mailbox>/<ms>/<hash>` | nothing; a broker out of reach is logged, and the values go out on reconnect |
//! | `mail.answers.mark` | host | 5 s | `<msgid>/<step>` (append-only line) | nothing; appends the ledger (`reconcile.rs:50-61`) |
//!
//! Deadline 15 s = `LC_TIMEOUT` (`spira-store/src/lc_call.rs:7`); bdq calls run under
//! `timeout 5` (`spira-config/src/bounded.rs:7`, `mail/src/bead.rs:77`). Every store act
//! marks its step on success, and `fail:<step>` on failure, so a re-offered effect is a no-op.
//!
//! ## Topics
//!
//! An inbox row reports one refused or abandoned step: an event on `watch/mail.answers/event`,
//! published on the row's first try.
//!
//! ## Silence
//!
//! The pass after a reply's last step (every step recorded, abandoned steps reported, or no
//! original) marks `complete` once; the passes after that are silent. An idle tick (no reply in
//! window without `complete`) emits only the observe probe. Today the
//! unit prints `reconcile: converged 0, pending 0, refused 0` every minute (`main.rs:321`) — that
//! line is dropped.
//!
//! ## Replaces
//!
//! - `spira-mail-reconcile-prod.{service,timer}` (`CPUQuota=25%`, `Nice=10`,
//!   `TimeoutStartSec=300`, `Environment=SPIRA_DB=…`). No watchd row.
//! - Children: none; `BdCli` (note, show, dep list) calls the content door;
//!   `timeout spira-lc close` via `spira_store::lifecycle_row::close`
//!   (`spira-store/src/lifecycle_row.rs:332-341`); `spira-lc state|reply|close-ask` via
//!   `LcCli` (`mail/src/lc.rs:23-31`).
//! - Pinned keys (`mail/src/env.rs:58-83`): `SPIRA_MAIL`, `SPIRA_DB`, `SPIRA_RUN`; unregistered
//!   env `SPIRA_BDQ_CONN_RETRIES` (default 2) joins `Settings::KEYS` (S10).
//!
//! ## Reverse
//!
//! Release rollback restores the unit and timer. Per task: `Observe` mode (S4) shadows every
//! act; the ledger is untouched in Observe, so the old unit, if restored, resumes exactly where
//! the task stopped.
//!

use std::collections::{BTreeMap, BTreeSet};

use runtime::event::{Command, EffectSpec, Event, EventKind, EventKindTag, Projection, StreamKey};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use spira_store::lc_call::LcError;

use task_kernel::answers::MAIL_ARRIVED as ARRIVED;
use task_kernel::answers::WATCH_PUBLISH;
use task_kernel::kit::{Act, Cadence, Cfg, Decision, Input, Spec};
use task_kernel::watch_topics::{self, Change};

pub const NAME: &str = "mail.answers";
pub const STREAM: &str = "task.mail.answers";
pub const TICK: EventKindTag = "mail.answers.tick";
pub const STATE: EventKindTag = "mail.answers.state";
/// A delivery, handed to this task's own stream.
pub const WOKE: EventKindTag = "mail.answers.woke";

pub const OBSERVE: &str = "mail.answers.observe";
pub const NOTE: &str = "mail.answers.note";
pub const CLOSE: &str = "mail.answers.close";
pub const LIFT: &str = "mail.answers.lift";
pub const ANSWER: &str = "mail.answers.answer";
pub const INBOX: &str = "mail.answers.inbox";
pub const MARK: &str = "mail.answers.mark";
pub const PUBLISH: &str = "mail.publish";
pub const EFFECTS: &[&str] = &[
    OBSERVE,
    NOTE,
    CLOSE,
    LIFT,
    ANSWER,
    INBOX,
    MARK,
    PUBLISH,
    WATCH_PUBLISH,
];

/// `MAX_ATTEMPTS`: a step failing this often is abandoned.
pub const MAX_ATTEMPTS: u32 = 30;

pub const CADENCE_KEY: &str = "SPIRA_RUNTIME_MAIL_ANSWERS_SECS";
pub const READERS_KEY: &str = "SPIRA_MAIL_READERS";
pub const KEYS: &[&str] = &[
    CADENCE_KEY,
    "SPIRA_MAIL",
    "SPIRA_DB",
    "SPIRA_RUN",
    "SPIRA_BDQ_CONN_RETRIES",
    READERS_KEY,
];

pub const SPEC: Spec = Spec {
    name: NAME,
    stream: STREAM,
    tick: TICK,
    state: STATE,
    probe: OBSERVE,
    probe_deadline_ms: 10_000,
    cadence_key: CADENCE_KEY,
    calendar: false,
    effects: EFFECTS,
    keys: KEYS,
    probe_input_key: None,
    jitter_key: None,
};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Orig {
    pub bead: String,
    pub kind: String,
    pub work_bead: String,
    pub subject: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Reply {
    pub key: String,
    pub in_reply_to: String,
    pub actor: String,
    pub para: String,
    pub body: String,
    pub orig: Option<Orig>,
    /// The ledger's done steps and failure counts for this message.
    pub done: BTreeSet<String>,
    pub fails: BTreeMap<String, u32>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Snapshot {
    pub replies: Vec<Reply>,
    pub unread: Mailboxes,
}

/// Mailbox → message id → the payload of its topic.
pub type Mailboxes = BTreeMap<String, BTreeMap<String, Value>>;

/// The input of the observe: whose mail is published, and what already is.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ObserveIn {
    /// A delivery's observe: the unread mail alone, no replies.
    pub mail_only: bool,
    pub readers: String,
    pub published: Mailboxes,
}

/// The per-reply step machine (T3); the ledger holds it, not the scheduler.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    #[default]
    Pending,
    Noted,
    Closed,
    Lifted,
    Answered,
    Complete,
    Refused,
    Abandoned,
}

/// `state × event → state` per reply. Recording `complete` twice is refused naming `complete`.
pub const TRANSITIONS: &[(Phase, &str, Phase)] = &[
    (Phase::Pending, "note", Phase::Noted),
    (Phase::Pending, "close", Phase::Closed),
    (Phase::Pending, "lift", Phase::Lifted),
    (Phase::Pending, "answer", Phase::Answered),
    (Phase::Noted, "complete", Phase::Complete),
    (Phase::Closed, "complete", Phase::Complete),
    (Phase::Lifted, "complete", Phase::Complete),
    (Phase::Answered, "complete", Phase::Complete),
    (Phase::Pending, "close:refused", Phase::Refused),
    (Phase::Refused, "complete", Phase::Complete),
    (Phase::Pending, "fails:max", Phase::Abandoned),
    (Phase::Abandoned, "complete", Phase::Complete),
    (Phase::Pending, "complete", Phase::Complete),
];

/// What is retained on the broker. The replies' state is the per-message ledger, not this.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    /// `<mailbox>/<id>` → the payload, one row a message so a backlog fits the store. A null
    /// payload is a publish not known to have landed.
    pub published: BTreeMap<String, Value>,
    /// The latest [`Change::seq`] asked: the time of its pass, never going back.
    pub seq: u64,
}

fn by_mailbox(published: &BTreeMap<String, Value>) -> Mailboxes {
    let mut out = Mailboxes::new();
    for (key, value) in published {
        if let Some((mailbox, id)) = key.split_once('/') {
            out.entry(mailbox.to_string())
                .or_default()
                .insert(id.to_string(), value.clone());
        }
    }
    out
}

fn flat(unread: &Mailboxes) -> BTreeMap<String, Value> {
    unread
        .iter()
        .flat_map(|(mailbox, ids)| {
            ids.iter()
                .map(move |(id, v)| (format!("{mailbox}/{id}"), v.clone()))
        })
        .collect()
}

pub struct MailReconcile {
    pub cadence: Cadence,
    pub cfg: Cfg,
}

/// One store or host act for one reply's step: the effect input of every act but the observe.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Job {
    pub key: String,
    /// The ledger line the act marks on success (`note-orig`, `close`, …), or for `mark` the line.
    pub step: String,
    pub bead: String,
    pub kind: String,
    pub work_bead: String,
    pub actor: String,
    pub para: String,
    pub body: String,
    pub subject: String,
    /// A note's text, or an inbox row's body.
    pub text: String,
    pub conn_retries: u32,
}

fn job(r: &Reply, step: &str, text: String, retries: u32) -> Job {
    let o = r.orig.clone().unwrap_or_default();
    Job {
        key: r.key.clone(),
        step: step.into(),
        bead: o.bead,
        kind: o.kind,
        work_bead: o.work_bead,
        actor: r.actor.clone(),
        para: r.para.clone(),
        body: r.body.clone(),
        subject: o.subject,
        text,
        conn_retries: retries,
    }
}

fn act(name: &str, j: &Job, deadline_ms: u64) -> Act {
    let key = if name == MARK {
        format!("{}/mark/{}", j.key, j.step)
    } else {
        format!("{}/{}", j.key, j.step)
    };
    Act {
        name: name.into(),
        key,
        input: serde_json::to_string(j).unwrap_or_default(),
        deadline_ms,
        probe: false,
    }
}

const STORE_MS: u64 = 15_000;
const INBOX_MS: u64 = 10_000;
const MARK_MS: u64 = 5_000;
const PUBLISH_MS: u64 = 10_000;

fn mail_prefix(mailbox: &str) -> String {
    format!("mail/{mailbox}")
}

/// The publishes of each mailbox whose unread mail differs from what is retained for it.
fn publication(published: &Mailboxes, unread: &Mailboxes, seq: u64, now_ms: u64) -> Vec<Act> {
    let none = BTreeMap::new();
    let mailboxes: BTreeSet<&String> = published.keys().chain(unread.keys()).collect();
    mailboxes
        .into_iter()
        .flat_map(|mailbox| {
            let (was, is) = (
                published.get(mailbox).unwrap_or(&none),
                unread.get(mailbox).unwrap_or(&none),
            );
            let change = Change::<Value> {
                prefix: mail_prefix(mailbox),
                set: is
                    .iter()
                    .filter(|(id, v)| was.get(*id) != Some(*v))
                    .map(|(id, v)| (id.clone(), v.clone()))
                    .collect(),
                clear: was
                    .keys()
                    .filter(|id| !is.contains_key(*id))
                    .cloned()
                    .collect(),
                seq,
                event: None,
            };
            if change.set.is_empty() && change.clear.is_empty() {
                return vec![];
            }
            watch_topics::split(change)
        })
        .map(|part| {
            let input = serde_json::to_string(&part).unwrap_or_default();
            Act {
                name: PUBLISH.into(),
                key: watch_topics::key(&part.prefix, &input, now_ms),
                input,
                deadline_ms: PUBLISH_MS,
                probe: false,
            }
        })
        .collect()
}

/// `carry` with everything the failed publish in `input` touched marked unknown.
fn unknown(carry: &Carry, input: &str) -> Carry {
    let mut next = carry.clone();
    let Ok(change) = serde_json::from_str::<Change<Value>>(input) else {
        return next;
    };
    let Some(mailbox) = change.prefix.strip_prefix("mail/") else {
        return next;
    };
    let ids = change.set.into_keys().chain(change.clear);
    next.published
        .extend(ids.map(|id| (format!("{mailbox}/{id}"), Value::Null)));
    next
}

/// A failed publish is handed what it asked, which is what has to be said again.
fn failure(request: &EffectSpec, body: &str) -> String {
    if request.name == PUBLISH {
        request.input.clone()
    } else {
        body.to_string()
    }
}

fn probe_input(cfg: &Cfg, carry: &Carry, mail_only: bool) -> String {
    let mut known = carry.published.clone();
    known.retain(|_, v| !v.is_null());
    let published = by_mailbox(&known);
    serde_json::to_string(&ObserveIn {
        mail_only,
        readers: cfg.get(READERS_KEY).cloned().unwrap_or_default(),
        published,
    })
    .unwrap_or_default()
}

/// The acts one reply still needs, by the branch structure of `mail::reconcile::apply`: each
/// step the ledger has not recorded, an abandoned step said once, nothing once all are done.
pub fn plan(r: &Reply, retries: u32) -> Vec<Act> {
    let Some(o) = &r.orig else { return vec![] };
    let mut acts = vec![];
    let mut abandoned: Vec<&str> = vec![];
    let mut want = |name: &'static str,
                    step: &'static str,
                    text: String,
                    deadline: u64,
                    acts: &mut Vec<Act>| {
        if r.done.contains(step) {
            return;
        }
        if r.fails.get(step).copied().unwrap_or(0) >= MAX_ATTEMPTS {
            abandoned.push(step);
            return;
        }
        acts.push(act(name, &job(r, step, text, retries), deadline));
    };
    let tracked = matches!(o.kind.as_str(), "question" | "decision" | "suit");
    let (actor, subject, para) = (&r.actor, &o.subject, &r.body);
    if !o.bead.is_empty() && !tracked {
        want(
            NOTE,
            "note-orig",
            format!("Reply from {actor} to \"{subject}\": {para}"),
            STORE_MS,
            &mut acts,
        );
    } else if !o.bead.is_empty() && !r.done.contains("close") {
        if r.done.contains("close:refused") {
            if r.done.contains("refused-note") && r.done.contains("refused-inbox") {
                acts.push(act(MARK, &job(r, "close", String::new(), retries), MARK_MS));
            }
            let bead = &o.bead;
            want(NOTE, "refused-note", format!("Answer from {actor} to \"{subject}\" (not applied as a close: the lifecycle refused it): {para}"), STORE_MS, &mut acts);
            let mut inbox = job(r, "refused-inbox", format!("{actor} replied to \"{subject}\" (thread bead {bead}); the lifecycle refused the close.\nThe answer is noted on {bead}:\n{para}"), retries);
            inbox.subject = format!("Mail reply to {bead} refused as a close");
            if !r.done.contains("refused-inbox") {
                acts.push(act(INBOX, &inbox, INBOX_MS));
            }
        } else {
            want(CLOSE, "close", String::new(), STORE_MS, &mut acts);
        }
    }
    if !o.work_bead.is_empty() {
        if o.bead.is_empty() {
            want(
                NOTE,
                "note-work",
                format!("Answer from {actor} to \"{subject}\": {para}"),
                STORE_MS,
                &mut acts,
            );
        }
        want(LIFT, "lift", String::new(), STORE_MS, &mut acts);
    }
    if !o.bead.is_empty() && matches!(o.kind.as_str(), "question" | "decision") {
        want(ANSWER, "answer", String::new(), STORE_MS, &mut acts);
    }
    if !abandoned.is_empty() && !r.done.contains("abandoned-inbox") {
        let mut j = job(r, "abandoned-inbox", format!("Reply {} to \"{subject}\": steps [{}] failed {MAX_ATTEMPTS} times and were abandoned; apply by hand.", r.key, abandoned.join(", ")), retries);
        j.subject = "Mail reply reconciliation gave up".into();
        acts.push(act(INBOX, &j, INBOX_MS));
    }
    acts
}

/// The report of each inbox row among `acts` whose write has not failed before: a retried row
/// is not reported again.
fn reports(r: &Reply, acts: &[Act], now_ms: u64) -> Vec<Act> {
    let rows = acts
        .iter()
        .filter(|a| a.name == INBOX)
        .filter_map(|a| serde_json::from_str::<Job>(&a.input).ok());
    rows.filter(|j| !r.fails.contains_key(&j.step))
        .map(|j| {
            let spec = watch_topics::report(NAME, &format!("{}: {}", j.subject, j.text), now_ms);
            Act::from(runtime::EffectSpec {
                key: format!("watch/{NAME}/{}/{}", j.key, j.step),
                ..spec
            })
        })
        .collect()
}

/// `key/step` from an act's answer: its success body, or the head of its failure.
fn key_step(body: &str) -> Option<(String, String, String)> {
    let (head, why) = body.split_once(": ").unwrap_or((body, ""));
    let (key, step) = head.rsplit_once('/')?;
    Some((key.to_string(), step.to_string(), why.to_string()))
}

/// The branch structure of `apply` lifted out of IO: an observed reply asks for the steps its
/// ledger lacks; a step's outcome is marked in the ledger (`<step>`, `fail:<step>`, or
/// `close:refused` for a lifecycle refusal). A reply already `complete` is refused.
pub fn decide(cfg: &Cfg, carry: &Carry, input: &Input<Snapshot>, now_ms: u64) -> Decision<Carry> {
    let retries = cfg
        .get("SPIRA_BDQ_CONN_RETRIES")
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(1);
    match input {
        Input::Fire => Ok((carry.clone(), vec![])),
        Input::Observed(s) => {
            let seq = now_ms.max(carry.seq + 1);
            let mut acts = publication(&by_mailbox(&carry.published), &s.unread, seq, now_ms);
            let mut next = carry.clone();
            next.published = flat(&s.unread);
            if !acts.is_empty() {
                next.seq = seq;
            }
            if cfg.get("SPIRA_DB").is_some_and(|d| d.is_empty()) {
                return Ok((next, acts));
            }
            if let Some(r) = s.replies.iter().find(|r| r.done.contains("complete")) {
                return Err(format!(
                    "{NAME}: reply {} is already in state complete; recording it again is refused",
                    r.key
                ));
            }
            acts.extend(s.replies.iter().flat_map(|r| {
                let mut acts = plan(r, retries);
                if acts.is_empty() {
                    return vec![act(
                        MARK,
                        &Job {
                            key: r.key.clone(),
                            step: "complete".into(),
                            conn_retries: retries,
                            ..Job::default()
                        },
                        MARK_MS,
                    )];
                }
                let told = reports(r, &acts, now_ms);
                acts.extend(told);
                acts
            }));
            Ok((next, acts))
        }
        Input::Outcome { effect, ok, body } if effect == PUBLISH => Ok((
            if *ok {
                carry.clone()
            } else {
                unknown(carry, body)
            },
            vec![],
        )),
        // A lost publish is one not known to have landed. A lost step marks nothing, so the next observe plans it again.
        Input::Lost(a) if a.name == PUBLISH => Ok((unknown(carry, &a.input), vec![])),
        Input::Lost(_) => Ok((carry.clone(), vec![])),
        Input::Outcome { effect, .. } if effect == MARK => Ok((carry.clone(), vec![])),
        Input::Outcome { effect, ok, body } if EFFECTS.contains(&effect.as_str()) => {
            let Some((key, step, _)) = key_step(body) else {
                return Ok((carry.clone(), vec![]));
            };
            let line = if *ok { step } else { format!("fail:{step}") };
            Ok((
                carry.clone(),
                vec![act(
                    MARK,
                    &Job {
                        key,
                        step: line,
                        conn_retries: retries,
                        ..Job::default()
                    },
                    MARK_MS,
                )],
            ))
        }
        Input::Outcome { effect, .. } => Err(format!(
            "{NAME}: in state pending no outcome of {effect} is expected"
        )),
        Input::Ran(r) => Err(format!(
            "{NAME}: in state pending no unit is expected, got {r:?}"
        )),
    }
}

/// The ledger directory under the run dir (`main.rs`'s `<SPIRA_RUN>/mail-reconcile`).
fn ledger(e: &impl crate::Host) -> std::path::PathBuf {
    e.run_dir().join("mail-reconcile")
}

/// The unread mail of each mailbox `readers` registers. `new/` is listed first, so a message
/// read as it moves to `cur/` is seen in one of the two.
fn unread(readers: &str, mail_root: &std::path::Path) -> Mailboxes {
    use mail::{maildir, message};
    mail::maildir::mailboxes(readers, mail_root)
        .into_iter()
        .map(|(mailbox, dir)| {
            let files = ["new", "cur"].iter().flat_map(|sub| maildir::sorted_entries(&dir.join(sub)));
            let messages = files.filter(|f| maildir::is_unread(f)).filter_map(|f| {
                let name = f.file_name()?.to_str()?;
                let id = name.split_once(":2,").map_or(name, |(id, _)| id).to_string();
                let text = String::from_utf8_lossy(&std::fs::read(&f).ok()?).into_owned();
                let header = |h: &str| message::header_ci_before_blank(&text, h);
                Some((id, json!({"from": header("from"), "subject": header("subject"), "kind": header("x-spira-kind"), "at": maildir::mtime_secs(&f)})))
            });
            (mailbox, messages.collect())
        })
        .collect()
}

/// The observe: the maildir and the ledger, read in-process. What `input` says was published
/// is handed to the publisher first, so a restarted process says it again.
pub fn observe(e: &(impl crate::Host + Needs), input: &str) -> Result<String, String> {
    let asked: ObserveIn =
        serde_json::from_str(input).map_err(|err| format!("{OBSERVE}: bad input: {err}"))?;
    for (mailbox, published) in asked.published {
        e.watch_track(&watch_topics::carried_under(
            &mail_prefix(&mailbox),
            published,
        ));
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let replies = if asked.mail_only {
        vec![]
    } else {
        mail::reconcile::pending(e.mail_root(), &ledger(e), now)
    };
    let snapshot = json!({ "replies": replies, "unread": unread(&asked.readers, e.mail_root()) });
    serde_json::to_string(&snapshot).map_err(|e| e.to_string())
}

/// Every act's runner, by `spec.name`: the mail library's own steps. Success answers
/// `key/step`; a failure is `key/step: why`, so the outcome marks the ledger.
pub fn run(e: &(impl crate::Host + Needs), spec: &runtime::EffectSpec) -> Result<String, String> {
    if spec.name == OBSERVE {
        return observe(e, &spec.input);
    }
    if spec.name == PUBLISH {
        return e.watch_publish(&spec.input);
    }
    let j: Job = serde_json::from_str(&spec.input).map_err(|e| e.to_string())?;
    let tag = format!("{}/{}", j.key, j.step);
    let bd = || -> Result<mail::bead::BdCli, String> {
        mail::bead::BdCli::configured(j.conn_retries.max(1))
    };
    let client = crate::lc(e);
    let lc = mail::lc::Routed {
        client: Ok(&client),
        unserved: &mail::lc::LcProgram,
    };
    let mut refused = false;
    let out = match spec.name.as_str() {
        MARK => {
            mail::reconcile::mark(&ledger(e), &j.key, &j.step);
            Ok(())
        }
        NOTE => bd().and_then(|bd| {
            mail::bead::note(
                &bd,
                if j.step == "note-work" {
                    &j.work_bead
                } else {
                    &j.bead
                },
                &j.text,
            )
        }),
        CLOSE => bd().and_then(|bd| {
            match mail::bead::sendmail_close_bead(&bd, true, &j.bead, &j.kind, &j.para, &j.body) {
                Ok(_) => Ok(()),
                Err(_)
                    if mail::bead::bead_status(&bd, true, &j.bead).as_deref() == Some("closed") =>
                {
                    Ok(())
                }
                Err(LcError::Refused(_)) => {
                    refused = true;
                    Ok(())
                }
                Err(e) => Err(e.to_string()),
            }
        }),
        LIFT => mail::lc::lift_ask(
            &lc,
            &j.work_bead,
            mail::lc::Lift::Reply { message_id: &j.key },
            &j.actor,
        )
        .map_or(Ok(()), Err),
        ANSWER => mail::lc::answer_ask(&lc, &j.bead, &j.para, &j.actor, "mail", &j.key)
            .map_or(Ok(()), Err),
        INBOX => mail::reconcile::inbox_row(e.mail_root(), &j.subject, &j.text),
        other => Err(format!("{NAME}: no runner for {other}")),
    };
    out.map(|_| {
        if refused {
            format!("{}/close:refused", j.key)
        } else {
            tag.clone()
        }
    })
    .map_err(|why| format!("{tag}: {why}"))
}

const ROW_PARTS: &[runtime::rows::Part] = &[
    runtime::rows::Part::Map {
        name: "published",
        drop: &[],
    },
    runtime::rows::Part::Field("seq"),
];

/// Every mailbox `new/` and `cur/` under `mail_root` that exists now, and the root itself, so a
/// mailbox made later wakes the row; the readers' directories are named too.
pub fn watched(mail_root: &std::path::Path, readers: &str) -> Vec<std::path::PathBuf> {
    let mut dirs: Vec<std::path::PathBuf> = std::fs::read_dir(mail_root)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    dirs.extend(
        mail::maildir::mailboxes(readers, mail_root)
            .into_iter()
            .map(|(_, dir)| dir),
    );
    dirs.sort();
    dirs.dedup();
    let mut out: Vec<std::path::PathBuf> = dirs
        .iter()
        .flat_map(|d| ["new", "cur"].map(|sub| d.join(sub)))
        .collect();
    out.insert(0, mail_root.to_path_buf());
    out
}

/// A step that failed or was lost is asked again a cadence later; the ledger counts the failures,
/// so [`MAX_ATTEMPTS`] of them are that many cadences.
fn due_on(cfg: &Cfg, _: &Carry, input: &Input<Snapshot>, now_ms: u64) -> Option<u64> {
    let cadence_ms = cfg.get(CADENCE_KEY)?.trim().parse::<u64>().ok()? * 1000;
    let step = |effect: &str| {
        EFFECTS.contains(&effect) && ![OBSERVE, MARK, PUBLISH, WATCH_PUBLISH].contains(&effect)
    };
    match input {
        Input::Outcome {
            effect, ok: false, ..
        } if step(effect) => Some(now_ms + cadence_ms),
        Input::Lost(a) if step(&a.name) => Some(now_ms + cadence_ms),
        _ => None,
    }
}

task_kernel::hosted!(
    MailReconcile,
    extra = {
        fn due_on(cfg: &Cfg, carry: &Carry, input: &Input<Snapshot>, now_ms: u64) -> Option<u64> {
            due_on(cfg, carry, input, now_ms)
        }

        const HEARS: &'static [EventKindTag] = &[ARRIVED, WOKE];

        fn heard(&self, view: &Projection, ev: &Event) -> Vec<Command> {
            let own = StreamKey(STREAM.into());
            if ev.kind.tag == ARRIVED {
                return vec![Command::EmitTo {
                    stream: own,
                    kind: EventKind::new(WOKE, ""),
                }];
            }
            if ev.stream != own {
                return vec![];
            }
            let carry = task_kernel::answers::carried::<Carry>(view, &own, STATE);
            vec![Command::Probe(EffectSpec::probe(
                OBSERVE,
                probe_input(&self.cfg, &carry, true),
                SPEC.probe_deadline_ms,
            ))]
        }

        fn probe_input(cfg: &Cfg, carry: &Carry) -> String {
            probe_input(cfg, carry, false)
        }
    },
    failure = failure
);

// ---- the task's row ----

/// What this task needs of the host beyond the group's `Host`.
pub trait Needs: 'static {
    fn mail_root(&self) -> &std::path::Path;
    fn watch_publish(&self, input: &str) -> Result<String, String>;
}

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: crate::Host + Needs> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::None,
        plane: runtime::Plane::Work,
        signal: &[],
        boot: MailReconcile::boot,
        cadence_ms: task_kernel::kit::cadence_ms::<MailReconcile, S>,
        files: files,
        units: |_| vec![],
        forge: &[],
        topics: &[],
        period: None,
        effects: EFFECTS,
        runners: &[
            (OBSERVE, |e, _, s| run(e, s)),
            (NOTE, |e, _, s| run(e, s)),
            (CLOSE, |e, _, s| run(e, s)),
            (LIFT, |e, _, s| run(e, s)),
            (ANSWER, |e, _, s| run(e, s)),
            (INBOX, |e, _, s| run(e, s)),
            (MARK, |e, _, s| run(e, s)),
            (PUBLISH, |e, _, s| run(e, s)),
        ],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: task_kernel::kit::build::<MailReconcile, S>,
    };
}

#[cfg(test)]
impl Needs for crate::tests::Nowhere {
    fn mail_root(&self) -> &std::path::Path {
        std::path::Path::new("")
    }
    fn watch_publish(&self, _: &str) -> Result<String, String> {
        unreachable!()
    }
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    ("mail.publish", runtime::pools::EffectClass::Host),
    ("mail.answers.answer", runtime::pools::EffectClass::Store),
    ("mail.answers.close", runtime::pools::EffectClass::Store),
    ("mail.answers.inbox", runtime::pools::EffectClass::Host),
    ("mail.answers.lift", runtime::pools::EffectClass::Store),
    ("mail.answers.mark", runtime::pools::EffectClass::Host),
    ("mail.answers.note", runtime::pools::EffectClass::Store),
    ("mail.answers.observe", runtime::pools::EffectClass::Store),
];

pub(crate) fn files(s: &impl task_kernel::Settings) -> Vec<std::path::PathBuf> {
    let config = s.task_config();
    watched(
        std::path::Path::new(config.get("SPIRA_MAIL").map_or("", String::as_str)),
        config.get(READERS_KEY).map_or("", String::as_str),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const NOW: u64 = 1_000_000;

    fn cfg(pairs: &[(&str, &str)]) -> Cfg {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn orig(bead: &str, kind: &str, work: &str) -> Option<Orig> {
        Some(Orig {
            bead: bead.into(),
            kind: kind.into(),
            work_bead: work.into(),
            subject: "Subj".into(),
        })
    }

    fn reply(o: Option<Orig>) -> Reply {
        Reply {
            key: "k".into(),
            actor: "ann".into(),
            body: "the answer".into(),
            orig: o,
            ..Reply::default()
        }
    }

    fn done(r: &mut Reply, steps: &[&str]) {
        r.done = steps.iter().map(|s| s.to_string()).collect();
    }

    fn names(acts: &[Act]) -> Vec<&str> {
        acts.iter().map(|a| a.name.as_str()).collect()
    }

    fn steps(acts: &[Act]) -> Vec<String> {
        acts.iter()
            .map(|a| serde_json::from_str::<Job>(&a.input).unwrap().step)
            .collect()
    }

    fn observed(replies: Vec<Reply>, unread: Mailboxes) -> Input<Snapshot> {
        Input::Observed(Snapshot { replies, unread })
    }

    fn boxes(mailbox: &str, ids: &[(&str, Value)]) -> Mailboxes {
        BTreeMap::from([(
            mailbox.to_string(),
            ids.iter()
                .map(|(i, v)| (i.to_string(), v.clone()))
                .collect(),
        )])
    }

    fn outcome(effect: &str, ok: bool, body: &str) -> Input<Snapshot> {
        Input::Outcome {
            effect: effect.into(),
            ok,
            body: body.into(),
        }
    }

    fn lost(name: &str, input: &str) -> Input<Snapshot> {
        Input::Lost(Act {
            name: name.into(),
            key: "k".into(),
            input: input.into(),
            deadline_ms: 1,
            probe: false,
        })
    }

    #[test_id(t9b0lz8)]
    #[test]
    fn a_reply_with_no_original_plans_nothing() {
        assert!(plan(&reply(None), 1).is_empty());
    }

    #[test_id(tpuylgj)]
    #[test]
    fn a_reply_to_mail_that_is_no_question_is_noted_on_its_bead_only() {
        let acts = plan(&reply(orig("b1", "note", "")), 3);
        assert_eq!(names(&acts), [NOTE]);
        assert_eq!(steps(&acts), ["note-orig"]);
        assert_eq!(acts[0].key, "k/note-orig");
        assert_eq!(acts[0].deadline_ms, STORE_MS);
        let j: Job = serde_json::from_str(&acts[0].input).unwrap();
        assert_eq!(j.conn_retries, 3);
        assert_eq!(j.text, "Reply from ann to \"Subj\": the answer");
    }

    #[test_id(t167exl)]
    #[test]
    fn a_reply_to_a_question_closes_the_bead_lifts_the_work_and_answers_in_that_order() {
        let acts = plan(&reply(orig("b1", "question", "w1")), 1);
        assert_eq!(names(&acts), [CLOSE, LIFT, ANSWER]);
        let acts = plan(&reply(orig("b1", "suit", "")), 1);
        assert_eq!(names(&acts), [CLOSE]);
    }

    #[test_id(t8p9eba)]
    #[test]
    fn a_reply_with_only_a_work_bead_is_noted_there_and_lifts_it() {
        let acts = plan(&reply(orig("", "question", "w1")), 1);
        assert_eq!(names(&acts), [NOTE, LIFT]);
        assert_eq!(steps(&acts), ["note-work", "lift"]);
    }

    #[test_id(t40s93p)]
    #[test]
    fn a_step_the_ledger_records_is_not_asked_again() {
        let mut r = reply(orig("b1", "question", "w1"));
        done(&mut r, &["close", "lift"]);
        assert_eq!(names(&plan(&r, 1)), [ANSWER]);
        done(&mut r, &["close", "lift", "answer"]);
        assert!(plan(&r, 1).is_empty());
    }

    #[test_id(ttgtubk)]
    #[test]
    fn a_refused_close_is_noted_and_told_to_the_inbox_then_marked_closed() {
        let mut r = reply(orig("b1", "suit", ""));
        done(&mut r, &["close:refused"]);
        let acts = plan(&r, 1);
        assert_eq!(names(&acts), [NOTE, INBOX]);
        assert_eq!(steps(&acts), ["refused-note", "refused-inbox"]);
        assert_eq!(acts[1].deadline_ms, INBOX_MS);
        let inbox: Job = serde_json::from_str(&acts[1].input).unwrap();
        assert_eq!(inbox.subject, "Mail reply to b1 refused as a close");
        done(&mut r, &["close:refused", "refused-note", "refused-inbox"]);
        let acts = plan(&r, 1);
        assert_eq!(names(&acts), [MARK]);
        assert_eq!(acts[0].key, "k/mark/close");
        assert_eq!(acts[0].deadline_ms, MARK_MS);
    }

    #[test_id(tq0gwqn)]
    #[test]
    fn a_step_that_failed_the_maximum_times_is_abandoned_and_said_once() {
        let mut r = reply(orig("b1", "note", ""));
        r.fails.insert("note-orig".into(), MAX_ATTEMPTS);
        let acts = plan(&r, 1);
        assert_eq!(names(&acts), [INBOX]);
        let j: Job = serde_json::from_str(&acts[0].input).unwrap();
        assert_eq!(j.step, "abandoned-inbox");
        assert_eq!(j.subject, "Mail reply reconciliation gave up");
        assert!(j.text.contains("steps [note-orig] failed 30 times"));
        r.fails.insert("note-orig".into(), MAX_ATTEMPTS - 1);
        assert_eq!(names(&plan(&r, 1)), [NOTE]);
        r.fails.insert("note-orig".into(), MAX_ATTEMPTS);
        done(&mut r, &["abandoned-inbox"]);
        assert!(plan(&r, 1).is_empty());
    }

    #[test_id(tn9pq7p)]
    #[test]
    fn an_observe_asks_for_the_steps_of_each_reply_with_the_configured_retries() {
        let (next, acts) = decide(
            &cfg(&[("SPIRA_BDQ_CONN_RETRIES", "4")]),
            &Carry::default(),
            &observed(vec![reply(orig("b1", "note", ""))], Mailboxes::new()),
            NOW,
        )
        .unwrap();
        assert_eq!(names(&acts), [NOTE]);
        let j: Job = serde_json::from_str(&acts[0].input).unwrap();
        assert_eq!(j.conn_retries, 4);
        assert_eq!(next, Carry::default());
    }

    #[test_id(tkedw0t)]
    #[test]
    fn a_reply_with_nothing_left_to_do_is_marked_complete() {
        let (_, acts) = decide(
            &cfg(&[]),
            &Carry::default(),
            &observed(vec![reply(None)], Mailboxes::new()),
            NOW,
        )
        .unwrap();
        assert_eq!(names(&acts), [MARK]);
        assert_eq!(steps(&acts), ["complete"]);
        assert_eq!(acts[0].key, "k/mark/complete");
    }

    #[test_id(tzunob1)]
    #[test]
    fn a_reply_already_complete_is_refused() {
        let mut r = reply(None);
        done(&mut r, &["complete"]);
        let err = decide(
            &cfg(&[]),
            &Carry::default(),
            &observed(vec![r], Mailboxes::new()),
            NOW,
        )
        .unwrap_err();
        assert!(
            err.contains("reply k is already in state complete"),
            "{err}"
        );
    }

    #[test_id(tcqignm)]
    #[test]
    fn an_inbox_row_is_reported_unless_the_write_failed_before() {
        let mut r = reply(orig("b1", "note", ""));
        r.fails.insert("note-orig".into(), MAX_ATTEMPTS);
        let (_, acts) = decide(
            &cfg(&[]),
            &Carry::default(),
            &observed(vec![r.clone()], Mailboxes::new()),
            NOW,
        )
        .unwrap();
        assert_eq!(acts.len(), 2);
        assert_eq!(acts[1].key, "watch/mail.answers/k/abandoned-inbox");
        r.fails.insert("abandoned-inbox".into(), 1);
        let (_, acts) = decide(
            &cfg(&[]),
            &Carry::default(),
            &observed(vec![r], Mailboxes::new()),
            NOW,
        )
        .unwrap();
        assert_eq!(names(&acts), [INBOX]);
    }

    #[test_id(tli1h1n)]
    #[test]
    fn unread_mail_that_is_not_retained_is_published_and_the_seq_moves_to_the_pass() {
        let unread = boxes("op", &[("m1", json!({"s": 1}))]);
        let (next, acts) =
            decide(&cfg(&[]), &Carry::default(), &observed(vec![], unread), NOW).unwrap();
        assert_eq!(names(&acts), [PUBLISH]);
        assert_eq!(acts[0].deadline_ms, PUBLISH_MS);
        let change: Change<Value> = serde_json::from_str(&acts[0].input).unwrap();
        assert_eq!(change.prefix, "mail/op");
        assert_eq!(change.set["m1"], json!({"s": 1}));
        assert_eq!(next.seq, NOW);
        assert_eq!(next.published["op/m1"], json!({"s": 1}));
    }

    #[test_id(t95lru1)]
    #[test]
    fn the_seq_never_goes_back_and_a_quiet_pass_leaves_it() {
        let c = Carry {
            seq: NOW + 10,
            ..Carry::default()
        };
        let unread = boxes("op", &[("m1", json!(1))]);
        let (next, _) = decide(&cfg(&[]), &c, &observed(vec![], unread.clone()), NOW).unwrap();
        assert_eq!(next.seq, NOW + 11);
        let (same, acts) = decide(&cfg(&[]), &next, &observed(vec![], unread), NOW + 50).unwrap();
        assert!(acts.is_empty());
        assert_eq!(same.seq, NOW + 11);
    }

    #[test_id(t9pft1x)]
    #[test]
    fn mail_read_since_is_cleared_from_the_topic() {
        let c = Carry {
            published: BTreeMap::from([("op/m1".to_string(), json!(1))]),
            seq: 1,
        };
        let (next, acts) = decide(&cfg(&[]), &c, &observed(vec![], Mailboxes::new()), NOW).unwrap();
        let change: Change<Value> = serde_json::from_str(&acts[0].input).unwrap();
        assert_eq!(change.clear, ["m1"]);
        assert!(next.published.is_empty());
    }

    #[test_id(tlchghz)]
    #[test]
    fn a_blank_store_path_publishes_mail_but_works_no_reply() {
        let unread = boxes("op", &[("m1", json!(1))]);
        let (_, acts) = decide(
            &cfg(&[("SPIRA_DB", "")]),
            &Carry::default(),
            &observed(vec![reply(orig("b", "note", ""))], unread),
            NOW,
        )
        .unwrap();
        assert_eq!(names(&acts), [PUBLISH]);
    }

    #[test_id(tdvfcwu)]
    #[test]
    fn a_publish_that_failed_leaves_what_it_touched_unknown_and_one_that_landed_changes_nothing() {
        let change = Change::<Value> {
            prefix: "mail/op".into(),
            set: BTreeMap::from([("m1".to_string(), json!(1))]),
            clear: vec!["m2".into()],
            seq: 1,
            event: None,
        };
        let body = serde_json::to_string(&change).unwrap();
        let (next, acts) = decide(
            &cfg(&[]),
            &Carry::default(),
            &outcome(PUBLISH, false, &body),
            NOW,
        )
        .unwrap();
        assert!(acts.is_empty());
        assert_eq!(next.published["op/m1"], Value::Null);
        assert_eq!(next.published["op/m2"], Value::Null);
        let c = Carry::default();
        assert_eq!(
            decide(&cfg(&[]), &c, &outcome(PUBLISH, true, &body), NOW).unwrap(),
            (c, vec![])
        );
    }

    #[test_id(tq4fjsq)]
    #[test]
    fn a_lost_publish_is_unknown_and_a_lost_step_marks_nothing() {
        let change = Change::<Value> {
            prefix: "mail/op".into(),
            set: BTreeMap::from([("m1".to_string(), json!(1))]),
            clear: vec![],
            seq: 1,
            event: None,
        };
        let input = serde_json::to_string(&change).unwrap();
        let (next, _) = decide(&cfg(&[]), &Carry::default(), &lost(PUBLISH, &input), NOW).unwrap();
        assert_eq!(next.published["op/m1"], Value::Null);
        let c = Carry::default();
        assert_eq!(
            decide(&cfg(&[]), &c, &lost(NOTE, "x"), NOW).unwrap(),
            (c, vec![])
        );
    }

    #[test_id(tv703ei)]
    #[test]
    fn a_publish_input_that_is_not_a_mail_change_marks_nothing_unknown() {
        let c = Carry::default();
        assert_eq!(unknown(&c, "junk"), c);
        let other = Change::<Value> {
            prefix: "other/op".into(),
            set: BTreeMap::from([("m1".to_string(), json!(1))]),
            clear: vec![],
            seq: 1,
            event: None,
        };
        assert_eq!(unknown(&c, &serde_json::to_string(&other).unwrap()), c);
    }

    #[test_id(th6i2cy)]
    #[test]
    fn a_step_that_succeeded_is_marked_in_the_ledger_and_one_that_failed_is_marked_failed() {
        let (_, acts) = decide(
            &cfg(&[]),
            &Carry::default(),
            &outcome(NOTE, true, "k/note-orig"),
            NOW,
        )
        .unwrap();
        assert_eq!(steps(&acts), ["note-orig"]);
        assert_eq!(acts[0].key, "k/mark/note-orig");
        let (_, acts) = decide(
            &cfg(&[]),
            &Carry::default(),
            &outcome(CLOSE, false, "k/close: lifecycle said no"),
            NOW,
        )
        .unwrap();
        assert_eq!(steps(&acts), ["fail:close"]);
    }

    #[test_id(tgxchqi)]
    #[test]
    fn an_answer_that_names_no_step_and_a_mark_outcome_change_nothing() {
        let c = Carry::default();
        for o in [outcome(NOTE, true, "nokey"), outcome(MARK, true, "k/x")] {
            assert_eq!(decide(&cfg(&[]), &c, &o, NOW).unwrap(), (c.clone(), vec![]));
        }
    }

    #[test_id(tzvrfmd)]
    #[test]
    fn a_foreign_outcome_and_a_unit_end_are_refused() {
        let err = decide(&cfg(&[]), &Carry::default(), &outcome("zzz", true, ""), NOW).unwrap_err();
        assert!(err.contains("no outcome of zzz is expected"), "{err}");
        let ran = Input::Ran(runtime::units::UnitRan {
            handle: runtime::units::UnitHandle::of(NAME, "leg").unwrap(),
            exit: runtime::units::Exit::Code(0),
            duration_ms: 1,
        });
        let err = decide(&cfg(&[]), &Carry::default(), &ran, NOW).unwrap_err();
        assert!(err.contains("no unit is expected"), "{err}");
    }

    #[test_id(tlyvrra)]
    #[test]
    fn a_fire_changes_nothing() {
        let c = Carry {
            seq: 3,
            ..Carry::default()
        };
        assert_eq!(
            decide(&cfg(&[]), &c, &Input::Fire, NOW).unwrap(),
            (c, vec![])
        );
    }

    #[test_id(tcpi4e3)]
    #[test]
    fn an_answer_names_its_key_step_and_reason() {
        assert_eq!(
            key_step("a/b/step: why: more"),
            Some(("a/b".into(), "step".into(), "why: more".into()))
        );
        assert_eq!(key_step("k/s"), Some(("k".into(), "s".into(), "".into())));
        assert_eq!(key_step("nokey"), None);
    }

    #[test_id(tgsil5h)]
    #[test]
    fn a_failed_publish_is_handed_what_it_asked_and_any_other_failure_its_body() {
        let publish = EffectSpec::probe(PUBLISH, "asked", 1);
        let note = EffectSpec::probe(NOTE, "asked", 1);
        assert_eq!(failure(&publish, "body"), "asked");
        assert_eq!(failure(&note, "body"), "body");
    }

    #[test_id(tvrtbjj)]
    #[test]
    fn the_observe_is_told_what_is_retained_without_the_unknown_and_who_reads() {
        let c = Carry {
            published: BTreeMap::from([
                ("op/m1".to_string(), json!(1)),
                ("op/m2".to_string(), Value::Null),
            ]),
            seq: 0,
        };
        let input: ObserveIn =
            serde_json::from_str(&probe_input(&cfg(&[(READERS_KEY, "ann")]), &c, true)).unwrap();
        assert!(input.mail_only);
        assert_eq!(input.readers, "ann");
        assert_eq!(input.published, boxes("op", &[("m1", json!(1))]));
        let input: ObserveIn = serde_json::from_str(&probe_input(&cfg(&[]), &c, false)).unwrap();
        assert!(!input.mail_only && input.readers.is_empty());
    }

    #[test_id(t5n1wov)]
    #[test]
    fn a_step_that_failed_or_was_lost_is_asked_again_a_cadence_later() {
        let c = cfg(&[(CADENCE_KEY, "20")]);
        let carry = Carry::default();
        for e in [NOTE, CLOSE, LIFT, ANSWER, INBOX] {
            assert_eq!(
                due_on(&c, &carry, &outcome(e, false, ""), 1_000),
                Some(21_000)
            );
            assert_eq!(due_on(&c, &carry, &lost(e, ""), 1_000), Some(21_000));
            assert_eq!(due_on(&c, &carry, &outcome(e, true, ""), 1_000), None);
        }
        for e in [OBSERVE, MARK, PUBLISH, WATCH_PUBLISH, "other"] {
            assert_eq!(due_on(&c, &carry, &outcome(e, false, ""), 1_000), None);
        }
        assert_eq!(
            due_on(&cfg(&[]), &carry, &outcome(NOTE, false, ""), 1_000),
            None
        );
    }
}
