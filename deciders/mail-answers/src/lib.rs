//! What `mail.answers` decides: from the unread mail and the replies the observe read, which
//! mailbox topics to publish and which store steps each reply still needs; from each step's
//! answer, which line of the reply ledger to record. The observe (the maildir and the ledger),
//! each step, each ledger line and each inbox row are requests `worker-surfaces` answers; the
//! publish of a mailbox's topic is the scheduler's.

use std::collections::{BTreeMap, BTreeSet};

use conditions::{fnv1a, report, split, Change};
use decider::{Ask, Asked, Decider, Decision, Effect, Event, Input, Outcome, Request, Row, Values, Watch};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const NAME: &str = "mail.answers";
pub const ARRIVED: &str = "mail.arrived";

pub const OBSERVE: &str = "mail.answers.observe";
pub const NOTE: &str = "mail.answers.note";
pub const CLOSE: &str = "mail.answers.close";
pub const LIFT: &str = "mail.answers.lift";
pub const ANSWER: &str = "mail.answers.answer";
pub const INBOX: &str = "mail.answers.inbox";
pub const MARK: &str = "mail.answers.mark";
pub const PUBLISH: &str = decider::PUBLISH;
/// What a mailbox publish was named before it ran as the scheduler's own publish: one lost at a
/// restart under this name is still marked unknown.
pub const LEGACY_PUBLISH: &str = "mail.publish";

/// A step failing this often is abandoned.
pub const MAX_ATTEMPTS: u32 = 30;

pub const CADENCE_KEY: &str = "SPIRA_RUNTIME_MAIL_ANSWERS_SECS";
pub const READERS_KEY: &str = "SPIRA_MAIL_READERS";
pub const RETRIES_KEY: &str = "SPIRA_BDQ_CONN_RETRIES";
pub const DB_KEY: &str = "SPIRA_DB";
pub const MAIL_KEY: &str = "SPIRA_MAIL";

const STORE_MS: u64 = 15_000;
const INBOX_MS: u64 = 10_000;
const MARK_MS: u64 = 5_000;
const PUBLISH_MS: u64 = 10_000;
pub const OBSERVE_MS: u64 = 10_000;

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
    pub channel: String,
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

/// The per-reply step machine; the ledger holds it, not the scheduler.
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

/// `state × event → state` per reply.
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

/// One store or host request for one reply's step: the input of every request but the observe.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Job {
    pub key: String,
    /// The ledger line the step marks on success (`note-orig`, `close`, …), or for `mark` the line.
    pub step: String,
    pub bead: String,
    pub kind: String,
    pub work_bead: String,
    pub actor: String,
    pub para: String,
    pub body: String,
    pub subject: String,
    /// How the reply arrived, where it says.
    pub channel: String,
    /// A note's text, or an inbox row's body.
    pub text: String,
    pub conn_retries: u32,
}

/// The declared keys' values, read once.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config {
    pub gap_ms: u64,
    pub readers: String,
    /// Without a control store the replies are left alone and only the mailboxes are published.
    pub no_store: bool,
    pub retries: u32,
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
        channel: r.channel.clone(),
        text,
        conn_retries: retries,
    }
}

fn request(name: &str, j: &Job, deadline_ms: u64) -> Request {
    let key = if name == MARK {
        format!("{}/mark/{}", j.key, j.step)
    } else {
        format!("{}/{}", j.key, j.step)
    };
    Request {
        name: name.into(),
        key,
        input: serde_json::to_string(j).unwrap_or_default(),
        deadline_ms,
    }
}

/// The topic prefix of a mailbox's retained unread mail.
pub fn mail_prefix(mailbox: &str) -> String {
    format!("mail/{mailbox}")
}

/// The publishes of each mailbox whose unread mail differs from what is retained for it.
fn publication(published: &Mailboxes, unread: &Mailboxes, seq: u64, now_ms: u64) -> Vec<Effect> {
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
            split(change)
        })
        .map(|part| {
            let input = serde_json::to_string(&part).unwrap_or_default();
            Effect::Request(Request {
                name: PUBLISH.into(),
                key: format!("{}/{now_ms}/{:016x}", part.prefix, fnv1a(&input)),
                input,
                deadline_ms: PUBLISH_MS,
            })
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

fn observe(config: &Config, carry: &Carry, mail_only: bool) -> Effect {
    let mut known = carry.published.clone();
    known.retain(|_, v| !v.is_null());
    let input = serde_json::to_string(&ObserveIn {
        mail_only,
        readers: config.readers.clone(),
        published: by_mailbox(&known),
    })
    .unwrap_or_default();
    Effect::Probe(Request {
        name: OBSERVE.into(),
        key: String::new(),
        input,
        deadline_ms: OBSERVE_MS,
    })
}

/// The requests one reply still needs, by the branch structure of the mail library's `apply`:
/// each step the ledger has not recorded, an abandoned step said once, nothing once all are done.
fn plan(r: &Reply, retries: u32) -> Vec<Request> {
    let Some(o) = &r.orig else { return vec![] };
    let mut acts = vec![];
    let mut abandoned: Vec<&str> = vec![];
    let mut want = |name: &'static str,
                    step: &'static str,
                    text: String,
                    deadline: u64,
                    acts: &mut Vec<Request>| {
        if r.done.contains(step) {
            return;
        }
        if r.fails.get(step).copied().unwrap_or(0) >= MAX_ATTEMPTS {
            abandoned.push(step);
            return;
        }
        acts.push(request(name, &job(r, step, text, retries), deadline));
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
                acts.push(request(MARK, &job(r, "close", String::new(), retries), MARK_MS));
            }
            let bead = &o.bead;
            want(NOTE, "refused-note", format!("Answer from {actor} to \"{subject}\" (not applied as a close: the lifecycle refused it): {para}"), STORE_MS, &mut acts);
            let mut inbox = job(r, "refused-inbox", format!("{actor} replied to \"{subject}\" (thread bead {bead}); the lifecycle refused the close.\nThe answer is noted on {bead}:\n{para}"), retries);
            inbox.subject = format!("Mail reply to {bead} refused as a close");
            if !r.done.contains("refused-inbox") {
                acts.push(request(INBOX, &inbox, INBOX_MS));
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
        acts.push(request(INBOX, &j, INBOX_MS));
    }
    acts
}

/// The report of each inbox row among `acts` whose write has not failed before: a retried row
/// is not reported again.
fn reports(r: &Reply, acts: &[Request], now_ms: u64) -> Vec<Effect> {
    acts.iter()
        .filter(|a| a.name == INBOX)
        .filter_map(|a| serde_json::from_str::<Job>(&a.input).ok())
        .filter(|j| !r.fails.contains_key(&j.step))
        .map(|j| Effect::Publish(report(NAME, &format!("{}: {}", j.subject, j.text), now_ms)))
        .collect()
}

/// `key/step` and why from a step's answer: its success body, or the head of its failure.
fn key_step(body: &str) -> Option<(String, String)> {
    let head = body.split_once(": ").map_or(body, |(head, _)| head);
    let (key, step) = head.rsplit_once('/')?;
    Some((key.to_string(), step.to_string()))
}

fn mark(config: &Config, key: &str, line: &str) -> Effect {
    let j = Job {
        key: key.into(),
        step: line.into(),
        conn_retries: config.retries,
        ..Job::default()
    };
    Effect::Request(request(MARK, &j, MARK_MS))
}

type Turn = (Carry, Vec<Effect>);

/// An observed reply asks for the steps its ledger lacks; a reply already `complete` is refused
/// and nothing of the pass is asked.
fn observed(config: &Config, carry: &Carry, s: &Snapshot, now_ms: u64) -> Turn {
    let seq = now_ms.max(carry.seq + 1);
    let mut effects = publication(&by_mailbox(&carry.published), &s.unread, seq, now_ms);
    let mut next = carry.clone();
    next.published = flat(&s.unread);
    if !effects.is_empty() {
        next.seq = seq;
    }
    if config.no_store {
        return (next, effects);
    }
    if s.replies.iter().any(|r| r.done.contains("complete")) {
        return (carry.clone(), vec![]);
    }
    for r in &s.replies {
        let mut acts = plan(r, config.retries);
        if acts.is_empty() {
            effects.push(mark(config, &r.key, "complete"));
            continue;
        }
        let told = reports(r, &acts, now_ms);
        effects.extend(acts.drain(..).map(Effect::Request));
        effects.extend(told);
    }
    (next, effects)
}

/// A step's answer is recorded in the ledger: `<step>`, `fail:<step>`, or `close:refused` for a
/// lifecycle refusal. A step lost with a stopping process records nothing, so it is planned again.
fn stepped(config: &Config, asked: &Asked, outcome: &Outcome) -> Vec<Effect> {
    let line = |step: &str| {
        let j: Job = serde_json::from_str(&asked.input).unwrap_or_default();
        mark(config, &j.key, step)
    };
    match outcome {
        Outcome::Succeeded(body) => key_step(body)
            .map(|(key, step)| mark(config, &key, &step))
            .into_iter()
            .collect(),
        Outcome::Failed(_) | Outcome::TimedOut { lost_at_restart: false } => {
            let j: Job = serde_json::from_str(&asked.input).unwrap_or_default();
            vec![line(&format!("fail:{}", j.step))]
        }
        Outcome::TimedOut { lost_at_restart: true } | Outcome::Shadowed => vec![],
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Decide;

impl Decider for Decide {
    type State = Carry;
    type Config = Config;
    const ROWS: &'static [Row] = &[Row::Map("published"), Row::Field("seq")];
    const HEARS: &'static [&'static str] = &[ARRIVED];
    const WATCHES: &'static [Watch] = &[Watch::PathTreeTo(MAIL_KEY, 2)];

    fn min_gap_ms(config: &Config) -> u64 {
        config.gap_ms
    }

    fn configure(values: &Values) -> Result<Config, String> {
        Ok(Config {
            gap_ms: values.positive::<u64>(CADENCE_KEY)? * 1000,
            readers: values.get(READERS_KEY)?.to_string(),
            no_store: values.get(DB_KEY)?.is_empty(),
            retries: values
                .get(RETRIES_KEY)
                .ok()
                .and_then(|v| v.trim().parse().ok())
                .unwrap_or(1),
        })
    }

    fn declares(&self) -> &[Ask] {
        &[]
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let (config, carry) = (input.config, input.carried);
        let kept = |effects| Decision {
            effects,
            carry: carry.clone(),
            next_wake_ms: None,
        };
        let again = |at| input.now_ms + at;
        match input.event {
            Event::Woke => kept(vec![observe(config, carry, false)]),
            Event::Heard { tag, .. } if tag == ARRIVED => kept(vec![observe(config, carry, true)]),
            Event::Heard { .. } => kept(vec![]),
            Event::Answered { asked, outcome } => match asked.name.as_str() {
                OBSERVE => match outcome {
                    Outcome::Succeeded(body) => {
                        let (carry, effects) = serde_json::from_str::<Snapshot>(body)
                            .map_or_else(
                                |_| (carry.clone(), vec![]),
                                |s| observed(config, carry, &s, input.now_ms),
                            );
                        Decision {
                            effects,
                            carry,
                            next_wake_ms: None,
                        }
                    }
                    _ => kept(vec![]),
                },
                PUBLISH | LEGACY_PUBLISH => Decision {
                    effects: vec![],
                    carry: match outcome {
                        Outcome::Succeeded(_) => carry.clone(),
                        _ => unknown(carry, &asked.input),
                    },
                    next_wake_ms: None,
                },
                NOTE | CLOSE | LIFT | ANSWER | INBOX => {
                    let retry = match outcome {
                        Outcome::Succeeded(_) => None,
                        _ => Some(again(config.gap_ms)),
                    };
                    Decision {
                        effects: stepped(config, asked, outcome),
                        carry: carry.clone(),
                        next_wake_ms: retry,
                    }
                }
                _ => kept(vec![]),
            },
        }
    }
}

#[cfg(test)]
mod tests;
