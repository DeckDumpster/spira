//! MARGIN COMMENTS: each comment of the operator's in the Margin reader is delivered on
//! `review/<id>`, and a publish there unseals the review or says the design page's pass is done.
//! One on the thread of a duty's pending request is also handed to `grant-duty`.
//! It hears `margin.changed` and `margin.unreachable` from the Margin source; its own wake sweeps
//! failed acts for another try and pages a feed unreachable past its grace on
//! `watch/margin-comments/all`. An act dropped past its attempts is an event on `/event`.

use std::collections::BTreeMap;

use conditions::{report, resend, Change, Watching};
use decider::{Arg, Ask, Decider, Decision, Effect, Event, Input, Outcome, Request, Values, STORE_CALL};
use serde::{Deserialize, Serialize};

pub const NAME: &str = "margin-comments";
pub const STREAM: &str = "task.margin-comments";
pub const BOOT: &str = "margin-comments.boot";
pub const STATE_TAG: &str = "margin-comments.state";
pub const HEARD: &str = "margin-comments.heard";
pub const DELIVER: &str = "margin.deliver";
pub const PUBLISH: &str = "margin.publish";
/// The fact naming the threads that wait for the operator's answer to a duty request.
pub const DUTY_REQUESTS: &str = "duty_requests";
const GRANT_VERB: &str = "grant-duty";
const GRANT_DEADLINE_MS: u64 = 15_000;
/// The events of the Margin source, on whatever stream it emits them.
pub const MARGIN_CHANGED: &str = "margin.changed";
pub const MARGIN_UNREACHABLE: &str = "margin.unreachable";
/// The author the reader's own comments carry.
pub const READER: &str = "reader";
pub const SWEEP_KEY: &str = "SPIRA_RUNTIME_SWEEP_SECS";

const DELIVER_DEADLINE_MS: u64 = 60_000;
pub const PUBLISH_CALL_SECS: u64 = 100;
const PUBLISH_DEADLINE_MS: u64 = (PUBLISH_CALL_SECS + 20) * 1000;
pub const MAX_ATTEMPTS: u32 = 20;
pub const UNREACHABLE_PAGE_MS: u64 = 180_000;
const WATCH_PUBLISH_DEADLINE_MS: u64 = 10_000;

/// The change kinds that carry a new comment: a thread's first comment is logged as the thread's creation.
const NEW_COMMENT_KINDS: [&str; 2] = ["thread_created", "comment_created"];
const PUBLISHED_KIND: &str = "published";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub sweep_ms: u64,
}

/// The body of a `margin.unreachable` event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unreachable {
    pub since_ms: u64,
    pub error: String,
}

/// The body of a `margin.changed` event: the reader's change feed through `through`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Changes {
    pub through: u64,
    pub changes: Vec<serde_json::Value>,
}

/// The input of `margin.deliver`: one comment of the operator's, and where it sits in its answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Deliver {
    pub collection: String,
    pub thread: String,
    pub comment: String,
    pub seq: u64,
    pub batch: Vec<u64>,
    pub through: u64,
}

/// The input of `margin.publish`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Publish {
    pub collection: String,
    pub seq: u64,
    pub batch: Vec<u64>,
    pub through: u64,
}

/// An act as it was asked: the request's name, input, deadline and key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Spec {
    pub name: String,
    pub input: String,
    pub deadline_ms: u64,
    pub key: String,
}

impl Spec {
    fn request(&self) -> Effect {
        Effect::Request(Request {
            name: self.name.clone(),
            key: self.key.clone(),
            input: self.input.clone(),
            deadline_ms: self.deadline_ms,
        })
    }

    /// The act an answer names: its key is derived from its input as the act was keyed.
    fn of(name: &str, input: &str) -> Option<Spec> {
        let (key, deadline_ms) = match name {
            DELIVER => (
                comment_key(&serde_json::from_str::<Deliver>(input).ok()?.comment),
                DELIVER_DEADLINE_MS,
            ),
            PUBLISH => (
                publish_key(&serde_json::from_str::<Publish>(input).ok()?.collection),
                PUBLISH_DEADLINE_MS,
            ),
            STORE_CALL => match decider::store_argv(input)?.as_slice() {
                [verb, _, _, comment] if verb == GRANT_VERB => {
                    (grant_key(comment), GRANT_DEADLINE_MS)
                }
                _ => return None,
            },
            _ => return None,
        };
        Some(Spec {
            name: name.to_string(),
            input: input.to_string(),
            deadline_ms,
            key,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failed {
    pub spec: Spec,
    pub attempts: u32,
}

/// A comment of the operator's and the thread it stands on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Heard {
    pub thread: String,
    pub comment: String,
}

#[derive(Deserialize)]
struct Pending {
    request: String,
    thread: String,
}

#[derive(Deserialize)]
struct Requests {
    requests: Vec<Pending>,
}

/// The `grant-duty` call for each comment that stands on a pending request's thread; `Err` while
/// the requests cannot be read.
fn grants(input: &Input<'_, Carry, Config>, comments: &[Heard]) -> Result<Vec<Spec>, String> {
    if comments.is_empty() {
        return Ok(vec![]);
    }
    let facts = input.facts.map_err(str::to_string)?;
    let Ok(read) = facts.read(DUTY_REQUESTS) else {
        return Ok(vec![]);
    };
    let pending: Requests = serde_json::from_str(read).map_err(|e| e.to_string())?;
    Ok(comments
        .iter()
        .filter_map(|c| {
            let p = pending.requests.iter().find(|p| p.thread == c.thread)?;
            let call = Request::store_call(
                &grant_key(&c.comment),
                &[GRANT_VERB, &p.request, "--comment", &c.comment],
                GRANT_DEADLINE_MS,
            );
            Some(Spec {
                name: call.name,
                input: call.input,
                deadline_ms: call.deadline_ms,
                key: call.key,
            })
        })
        .collect())
}

/// Carried between turns.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Carry {
    /// Epoch milliseconds the current run of unanswered feeds began; `None` while the feed answers.
    pub unreachable: Option<u64>,
    /// Whether the current run of unanswered feeds is overdue, so its page is held.
    #[serde(default)]
    pub paged: bool,
    /// Counts changes of the carry; the newest carry is the highest.
    #[serde(default)]
    pub rev: u64,
    /// Acts that failed and wait for the next sweep, by key.
    pub failed: BTreeMap<String, Failed>,
    /// His comments heard while the pending requests could not be read, asked about again.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unjudged: Vec<Heard>,
    #[serde(default)]
    pub watch: Watching,
    /// What the feed said when the current run of unanswered feeds was last reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Epoch milliseconds the next sweep is due; `None` until the first, so a start sweeps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sweep_at: Option<u64>,
}

fn comment_key(comment: &str) -> String {
    format!("{NAME}:comment:{comment}")
}

fn grant_key(comment: &str) -> String {
    format!("{NAME}:grant:{comment}")
}

fn publish_key(collection: &str) -> String {
    format!("{NAME}:publish:{collection}")
}

fn json<T: Serialize>(v: &T) -> String {
    serde_json::to_string(v).unwrap_or_default()
}

/// The acts a change feed asks for: a delivery for each of the reader's new comments and a
/// publish for each published collection, each told the batch it sits in.
fn acts(changes: &Changes) -> Vec<Spec> {
    let field = |c: &serde_json::Value, k: &str| c[k].as_str().map(str::to_string);
    let wanted = |c: &serde_json::Value| match c["kind"].as_str() {
        Some(k) if NEW_COMMENT_KINDS.contains(&k) => c["author"].as_str() == Some(READER),
        Some(PUBLISHED_KIND) => true,
        _ => false,
    };
    let acts: Vec<(u64, &serde_json::Value)> = changes
        .changes
        .iter()
        .filter(|c| wanted(c))
        .filter_map(|c| c["seq"].as_u64().map(|s| (s, c)))
        .collect();
    let batch: Vec<u64> = acts.iter().map(|(s, _)| *s).collect();
    let through = changes.through;
    acts.into_iter()
        .filter_map(|(seq, c)| {
            if c["kind"].as_str() == Some(PUBLISHED_KIND) {
                let collection = field(c, "collection_id")?;
                return Some(Spec {
                    name: PUBLISH.into(),
                    key: publish_key(&collection),
                    input: json(&Publish {
                        collection,
                        seq,
                        batch: batch.clone(),
                        through,
                    }),
                    deadline_ms: PUBLISH_DEADLINE_MS,
                });
            }
            let (collection, thread, comment) = (
                field(c, "collection_id")?,
                field(c, "thread_id")?,
                field(c, "comment_id")?,
            );
            Some(Spec {
                name: DELIVER.into(),
                key: comment_key(&comment),
                input: json(&Deliver {
                    collection,
                    thread,
                    comment,
                    seq,
                    batch: batch.clone(),
                    through,
                }),
                deadline_ms: DELIVER_DEADLINE_MS,
            })
        })
        .collect()
}

/// The operator's new comments a change feed names.
fn his_comments(specs: &[Spec]) -> Vec<Heard> {
    specs
        .iter()
        .filter(|s| s.name == DELIVER)
        .filter_map(|s| serde_json::from_str::<Deliver>(&s.input).ok())
        .map(|d| Heard {
            thread: d.thread,
            comment: d.comment,
        })
        .collect()
}

/// `YYYY-MM-DDTHH:MM:SSZ` of an epoch millisecond.
fn iso(ms: u64) -> String {
    crate::sentinel_wire::iso_utc((ms / 1000) as i64)
}

/// When the feed's unanswered run is due its page; `None` once paged or while it answers.
fn page_due(carry: &Carry) -> Option<u64> {
    let since = carry.unreachable.filter(|_| !carry.paged)?;
    Some(since + UNREACHABLE_PAGE_MS)
}

/// What the topics say again: the publisher may have lost what the row holds.
fn say_again(published: &conditions::Published, now_ms: u64) -> Option<Effect> {
    let input = conditions::carried(NAME, published);
    (!input.is_empty()).then(|| {
        Effect::Request(Request {
            name: decider::PUBLISH.into(),
            key: conditions::held_key(NAME, now_ms),
            input,
            deadline_ms: WATCH_PUBLISH_DEADLINE_MS,
        })
    })
}

/// Takes the topics to `next`: while the feed stands paged its page is held, with `line` when
/// this turn is the one that pages.
fn page(next: &mut Carry, line: Option<String>, now_ms: u64) -> Option<Change> {
    let held = next.paged.then(|| {
        next.watch.kept("unreachable", "all", || {
            line.unwrap_or_else(|| {
                format!(
                    "margin feed unreachable since {}",
                    iso(next.unreachable.unwrap_or(now_ms))
                )
            })
        })
    });
    next.watch.pass(NAME, held.into_iter().collect(), now_ms)
}

pub struct Decide {
    asks: Vec<Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        Decide {
            asks: vec![Ask::read(DUTY_REQUESTS, vec![Arg::text("list-duty-requests")])],
        }
    }
}

impl Decide {
    /// The overdue feed paged, and the sweep when it is due: each failed act asked again, one
    /// past its attempts dropped and reported, and what the topics hold said again.
    fn woke(&self, input: &Input<'_, Carry, Config>) -> (Carry, Vec<Effect>) {
        let (carry, now_ms) = (input.carried, input.now_ms);
        let mut next = carry.clone();
        let mut effects = vec![];
        if page_due(carry).is_some_and(|due| now_ms >= due) {
            next.paged = true;
            let line = format!(
                "margin feed unreachable since {}{}",
                iso(carry.unreachable.unwrap_or(now_ms)),
                carry
                    .error
                    .as_deref()
                    .map(|e| format!(": {e}"))
                    .unwrap_or_default()
            );
            effects.extend(page(&mut next, Some(line), now_ms).map(Effect::Publish));
        }
        if carry.sweep_at.is_some_and(|due| now_ms < due) {
            return (next, effects);
        }
        for (key, f) in std::mem::take(&mut next.failed) {
            if f.attempts >= MAX_ATTEMPTS {
                let line = format!("margin act {key} failed {} times and is dropped until the next restart reads it again", f.attempts);
                effects.push(Effect::Publish(report(NAME, &line, now_ms)));
            } else {
                effects.push(f.spec.request());
                next.failed.insert(key, f);
            }
        }
        if let Ok(found) = grants(input, &next.unjudged) {
            next.unjudged.clear();
            effects.extend(found.iter().map(Spec::request));
        }
        next.sweep_at = (!next.failed.is_empty() || !next.unjudged.is_empty())
            .then(|| now_ms + input.config.sweep_ms);
        effects.extend(say_again(&next.watch.published, now_ms));
        effects.extend(page(&mut next, None, now_ms).map(Effect::Publish));
        (next, effects)
    }

    fn heard(
        &self,
        input: &Input<'_, Carry, Config>,
        tag: &str,
        body: &str,
    ) -> (Carry, Vec<Effect>) {
        let (carry, now_ms) = (input.carried, input.now_ms);
        let mut next = carry.clone();
        match tag {
            MARGIN_CHANGED => {
                next.unreachable = None;
                next.paged = false;
                next.error = None;
                let specs = serde_json::from_str::<Changes>(body)
                    .map(|c| acts(&c))
                    .unwrap_or_default();
                let mut effects: Vec<Effect> = specs.iter().map(Spec::request).collect();
                let his = his_comments(&specs);
                match grants(input, &his) {
                    Ok(found) => effects.extend(found.iter().map(Spec::request)),
                    Err(_) => {
                        next.unjudged.extend(his);
                        next.sweep_at = Some(now_ms + input.config.sweep_ms);
                    }
                }
                effects.extend(page(&mut next, None, now_ms).map(Effect::Publish));
                (next, effects)
            }
            MARGIN_UNREACHABLE => match serde_json::from_str::<Unreachable>(body) {
                Ok(u) if !carry.paged => {
                    next.unreachable = Some(u.since_ms);
                    next.error = Some(u.error);
                    (next, vec![])
                }
                _ => (next, vec![]),
            },
            _ => (next, vec![]),
        }
    }

    fn answered(
        &self,
        input: &Input<'_, Carry, Config>,
        name: &str,
        asked: &str,
        outcome: &Outcome,
    ) -> (Carry, Vec<Effect>) {
        let carry = input.carried;
        let mut next = carry.clone();
        let Some(spec) = Spec::of(name, asked) else {
            return (next, vec![]);
        };
        if let Outcome::Succeeded(_) = outcome {
            next.failed.remove(&spec.key);
            return (next, vec![]);
        }
        let attempts = carry.failed.get(&spec.key).map_or(0, |f| f.attempts) + 1;
        next.failed
            .insert(spec.key.clone(), Failed { spec, attempts });
        next.sweep_at = Some(input.now_ms + input.config.sweep_ms);
        (next, vec![])
    }
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;

    const HEARS: &'static [&'static str] = &[MARGIN_CHANGED, MARGIN_UNREACHABLE];

    fn min_gap_ms(config: &Config) -> u64 {
        config.sweep_ms
    }

    fn configure(values: &Values) -> Result<Config, String> {
        Ok(Config {
            sweep_ms: values.positive::<u64>(SWEEP_KEY)? * 1000,
        })
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let carry = input.carried;
        let (mut next, mut effects) = match input.event {
            Event::Woke => self.woke(input),
            Event::Heard { tag, body } => self.heard(input, tag, body),
            Event::Answered { asked, outcome } => match (asked.name.as_str(), outcome) {
                (
                    decider::PUBLISH,
                    Outcome::TimedOut {
                        lost_at_restart: true,
                    },
                ) => {
                    let again = serde_json::from_str(&asked.input)
                        .ok()
                        .and_then(|lost| resend(&lost, &carry.watch.published));
                    (
                        carry.clone(),
                        again.map(Effect::Publish).into_iter().collect(),
                    )
                }
                (name, outcome) => self.answered(input, name, &asked.input, outcome),
            },
        };
        let swept_only = Carry {
            sweep_at: carry.sweep_at,
            ..next.clone()
        };
        if swept_only != *carry {
            next.rev = carry.rev + 1;
        } else if next != *carry {
            // When the next sweep is due is not worth a journal row: a restart sweeps at once.
            effects.push(Effect::CarryUnjournaled);
        }
        let next_wake_ms = page_due(&next).into_iter().chain(next.sweep_at).min();
        Decision {
            effects,
            carry: next,
            next_wake_ms,
        }
    }
}

#[cfg(test)]
mod tests;
