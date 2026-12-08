//! The operator's comments in the Margin reader are published on `review/<id>`, their Publish a `cr unseal`.
//! Driven by `margin.changed`; the boot timer only sweeps failed acts for another try.
//! Topics: a condition, retained on `watch/margin-comments/all` while an overdue feed is
//! unreachable; a dropped act is an event on `watch/margin-comments/event`.

use std::collections::BTreeMap;

use margin_client::{Changes, READER};
use runtime::event::*;
use serde::{Deserialize, Serialize};

use super::{answered_spec, carried, iso8601};
use crate::sources::margin_changed::Unreachable;
use crate::watch_topics::{self, Watched};

pub const NAME: &str = "margin-comments";
pub const STREAM: &str = "task.margin-comments";
pub const BOOT: EventKindTag = "margin-comments.boot";
pub const STATE_TAG: EventKindTag = "margin-comments.state";
pub const OVERDUE: EventKindTag = "margin-comments.overdue";
pub const DELIVER: &str = "margin.deliver";
pub const PUBLISH: &str = "margin.publish";

const DELIVER_DEADLINE_MS: u64 = 60_000;
pub const PUBLISH_CALL_SECS: u64 = 100;
const PUBLISH_DEADLINE_MS: u64 = (PUBLISH_CALL_SECS + 20) * 1000;
pub const MAX_ATTEMPTS: u32 = 20;
const UNREACHABLE_PAGE_MS: u64 = 180_000;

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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failed {
    pub spec: EffectSpec,
    pub attempts: u32,
}

/// Carried between events as the body of the latest state event.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Carry {
    /// Epoch milliseconds the current run of unanswered feeds began; `None` while the feed answers.
    pub unreachable: Option<u64>,
    /// Whether the current run of unanswered feeds is overdue, so its page is held.
    #[serde(default)]
    pub paged: bool,
    /// Counts state changes: the carry is written on whichever stream the event came from, and the newest is the highest.
    #[serde(default)]
    pub rev: u64,
    /// Acts that failed and wait for the next sweep, by key.
    pub failed: BTreeMap<String, Failed>,
    #[serde(default)]
    pub watch: Watched,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MarginComments {
    pub sweep_ms: u64,
}

impl MarginComments {
    pub fn registration(self) -> Registration {
        Registration::new(NAME, self)
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("margin-comments/boot", STREAM, EventKind::new(BOOT, ""))
    }
}

fn json<T: Serialize>(v: &T) -> String {
    serde_json::to_string(v).unwrap_or_default()
}

/// The change kinds that carry a new comment: a thread's first comment is logged as the thread's creation.
const NEW_COMMENT_KINDS: [&str; 2] = ["thread_created", "comment_created"];
const PUBLISHED_KIND: &str = "published";

fn actions(changes: &Changes) -> Vec<Command> {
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
    let mut cmds = vec![];
    for (seq, c) in acts {
        let spec = if c["kind"].as_str() == Some(PUBLISHED_KIND) {
            field(c, "collection_id").map(|collection| {
                EffectSpec::keyed(
                    PUBLISH,
                    format!("{NAME}:publish:{collection}"),
                    json(&Publish {
                        collection,
                        seq,
                        batch: batch.clone(),
                        through,
                    }),
                    PUBLISH_DEADLINE_MS,
                )
            })
        } else {
            match (
                field(c, "collection_id"),
                field(c, "thread_id"),
                field(c, "comment_id"),
            ) {
                (Some(collection), Some(thread), Some(comment)) => Some(EffectSpec::keyed(
                    DELIVER,
                    format!("{NAME}:comment:{comment}"),
                    json(&Deliver {
                        collection,
                        thread,
                        comment,
                        seq,
                        batch: batch.clone(),
                        through,
                    }),
                    DELIVER_DEADLINE_MS,
                )),
                _ => None,
            }
        };
        cmds.extend(spec.map(Command::Effect));
    }
    cmds
}

/// The new carry, the commands for `ev`, and what it has to say: an act dropped, or an overdue
/// feed. `answered` is the spec `ev` is the outcome of, if it is one.
pub fn decide(
    carry: &Carry,
    ev: &Event,
    answered: Option<&EffectSpec>,
) -> (Carry, Vec<Command>, Vec<String>) {
    let mut next = carry.clone();
    let mut cmds = vec![];
    let mut said = vec![];
    match ev.kind.tag.as_str() {
        BOOT => {
            for (key, f) in std::mem::take(&mut next.failed) {
                if f.attempts >= MAX_ATTEMPTS {
                    said.push(format!("margin act {key} failed {} times and is dropped until the next restart reads it again", f.attempts));
                } else {
                    cmds.push(Command::Effect(f.spec.clone()));
                    next.failed.insert(key, f);
                }
            }
        }
        MARGIN_CHANGED => {
            next.unreachable = None;
            next.paged = false;
            if let Ok(changes) = serde_json::from_str::<Changes>(&ev.kind.body) {
                cmds.extend(actions(&changes));
            }
        }
        MARGIN_UNREACHABLE => {
            if let (false, Ok(u)) = (
                carry.paged,
                serde_json::from_str::<Unreachable>(&ev.kind.body),
            ) {
                next.unreachable = Some(u.since_ms);
                cmds.push(Command::Timer {
                    at: u.since_ms + UNREACHABLE_PAGE_MS,
                    kind: EventKind::new(OVERDUE, &ev.kind.body),
                });
            }
        }
        OVERDUE => {
            if let (false, Ok(u)) = (
                carry.paged,
                serde_json::from_str::<Unreachable>(&ev.kind.body),
            ) {
                if carry.unreachable == Some(u.since_ms) {
                    next.paged = true;
                    said.push(format!(
                        "margin feed unreachable since {}: {}",
                        iso8601(u.since_ms / 1000),
                        u.error
                    ));
                }
            }
        }
        EFFECT_SUCCEEDED | EFFECT_FAILED | EFFECT_TIMED_OUT => {
            let Some(spec) = answered.filter(|s| s.name == DELIVER || s.name == PUBLISH) else {
                return (next, cmds, said);
            };
            if ev.kind.tag == EFFECT_SUCCEEDED {
                next.failed.remove(&spec.key);
            } else {
                let attempts = carry.failed.get(&spec.key).map_or(0, |f| f.attempts) + 1;
                next.failed.insert(
                    spec.key.clone(),
                    Failed {
                        spec: spec.clone(),
                        attempts,
                    },
                );
            }
        }
        _ => {}
    }
    (next, cmds, said)
}

/// Takes the topics from `carry` to `next` after the pass that said `said`: the sweep's lines
/// are acts dropped, and while the feed stands paged its page is held.
fn topics(next: &mut Carry, ev: &Event, said: &[String]) -> Vec<Command> {
    let mut out: Vec<EffectSpec> = vec![];
    if ev.kind.tag == BOOT {
        out.extend(
            said.iter()
                .map(|line| watch_topics::report(NAME, line, ev.at)),
        );
        out.extend(watch_topics::say_again(NAME, &next.watch.published, ev.at));
    }
    // Only the overdue pass says the page; a sweep's lines are acts dropped.
    let paging = said.first().filter(|_| ev.kind.tag == OVERDUE);
    let page = next.paged.then(|| {
        next.watch.kept("unreachable", "all", || {
            paging.map_or_else(
                || {
                    format!(
                        "margin feed unreachable since {}",
                        iso8601(next.unreachable.unwrap_or(ev.at) / 1000)
                    )
                },
                |l| l.to_string(),
            )
        })
    });
    out.extend(next.watch.pass(NAME, page.into_iter().collect(), ev.at));
    out.into_iter().map(Command::Effect).collect()
}

impl Handler for MarginComments {
    fn interests(&self) -> &[EventKindTag] {
        &[
            BOOT,
            OVERDUE,
            MARGIN_CHANGED,
            MARGIN_UNREACHABLE,
            EFFECT_SUCCEEDED,
            EFFECT_FAILED,
            EFFECT_TIMED_OUT,
        ]
    }

    fn handle(&self, _ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        let own = StreamKey(STREAM.into());
        let carry = [own, StreamKey(MARGIN_STREAM.into())]
            .iter()
            .map(|s| carried::<Carry>(view, s, STATE_TAG))
            .max_by_key(|c| c.rev)
            .unwrap_or_default();
        let answered = answered_spec(view, ev);
        if let Some(again) = watch_topics::again(view, ev, &carry.watch.published) {
            return vec![Command::Effect(again)];
        }
        let (mut next, mut cmds, said) = decide(&carry, ev, answered.as_ref());
        let published = topics(&mut next, ev, &said);
        cmds.extend(published);
        if next.failed.len() > carry.failed.len()
            || next
                .failed
                .iter()
                .any(|(k, f)| carry.failed.get(k).is_some_and(|c| c.attempts < f.attempts))
        {
            cmds.push(Command::Due {
                at: ev.at + self.sweep_ms,
            });
        }
        if next != carry {
            next.rev = carry.rev + 1;
            cmds.push(Command::Emit(EventKind::new(STATE_TAG, &json(&next))));
        }
        if ev.kind.tag == BOOT {
            cmds.push(Command::Timer {
                at: ev.at + self.sweep_ms,
                kind: EventKind::new(BOOT, ""),
            });
        }
        cmds
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn event(tag: &str, body: String) -> Event {
        Event {
            id: EventId("e".into()),
            stream: StreamKey(MARGIN_STREAM.into()),
            kind: EventKind::new(tag, &body),
            at: 1_000_000,
            cause: None,
            correlation: CorrelationId("c".into()),
        }
    }

    fn comment(seq: u64, id: &str, author: &str) -> serde_json::Value {
        json!({"seq": seq, "kind": "comment_created", "collection_id": "col1", "thread_id": "t1", "comment_id": id, "author": author, "visibility": "now", "body": "x"})
    }

    fn changed(changes: Vec<serde_json::Value>) -> Event {
        event(
            MARGIN_CHANGED,
            serde_json::to_string(&Changes {
                through: 9,
                changes,
            })
            .unwrap(),
        )
    }

    fn effects(cmds: &[Command]) -> Vec<(String, String)> {
        cmds.iter()
            .filter_map(|c| {
                if let Command::Effect(s) = c {
                    Some((s.name.clone(), s.key.clone()))
                } else {
                    None
                }
            })
            .collect()
    }

    #[test_id(ttu5nhc)]
    #[test]
    fn two_comments_by_the_operator_and_one_by_an_agent_are_two_deliveries_keyed_by_comment() {
        let ev = changed(vec![
            comment(3, "c-1", "reader"),
            comment(4, "c-2", "concierge"),
            comment(5, "c-3", "reader"),
        ]);
        let (_, cmds, _) = decide(&Carry::default(), &ev, None);
        assert_eq!(
            effects(&cmds),
            [
                (
                    DELIVER.to_string(),
                    "margin-comments:comment:c-1".to_string()
                ),
                (
                    DELIVER.to_string(),
                    "margin-comments:comment:c-3".to_string()
                )
            ]
        );
        let Command::Effect(first) = &cmds[0] else {
            unreachable!()
        };
        let d: Deliver = serde_json::from_str(&first.input).unwrap();
        assert_eq!((d.seq, d.batch, d.through), (3, vec![3, 5], 9));
    }

    #[test_id(tul4gty)]
    #[test]
    fn a_publish_change_is_one_publish_keyed_by_collection() {
        let ev = changed(vec![
            json!({"seq": 7, "kind": "published", "collection_id": "col1"}),
            json!({"seq": 8, "kind": "collection_updated", "collection_id": "col1"}),
        ]);
        assert_eq!(
            effects(&decide(&Carry::default(), &ev, None).1),
            [(
                PUBLISH.to_string(),
                "margin-comments:publish:col1".to_string()
            )]
        );
    }

    #[test_id(tiszg4b)]
    #[test]
    fn an_unreachable_feed_is_said_once_it_is_overdue_and_again_after_a_good_answer() {
        let body = |since| {
            serde_json::to_string(&Unreachable {
                since_ms: since,
                error: "connection refused".into(),
            })
            .unwrap()
        };
        let down = |since| event(MARGIN_UNREACHABLE, body(since));
        let overdue = |since| Event {
            at: since + UNREACHABLE_PAGE_MS,
            ..event(OVERDUE, body(since))
        };
        let (c1, armed, _) = decide(&Carry::default(), &down(1_000), None);
        assert!(
            matches!(&armed[..], [Command::Timer { at, .. }] if *at == 1_000 + UNREACHABLE_PAGE_MS),
            "{}",
            armed.len()
        );
        let (c2, _, said1) = decide(&c1, &overdue(1_000), None);
        let (c3, _, said2) = decide(&c2, &overdue(1_000), None);
        let (c4, _, again) = decide(&c3, &down(2_000), None);
        assert_eq!((said1.len(), said2.len(), again.len()), (1, 0, 0));
        assert!(
            said1[0]
                .contains("margin feed unreachable since 1970-01-01T00:00:01Z: connection refused"),
            "{}",
            said1[0]
        );
        let (c5, back, _) = decide(
            &c4,
            &Event {
                at: 241_000,
                ..changed(vec![])
            },
            None,
        );
        assert_eq!((c5.unreachable, c5.paged, back.len()), (None, false, 0));
        assert_eq!(decide(&c5, &down(3_000), None).1.len(), 1);
    }

    #[test_id(tuvprkw)]
    #[test]
    fn a_failed_delivery_is_asked_again_on_the_sweep_until_it_lands() {
        let ev = changed(vec![comment(3, "c-1", "reader")]);
        let Command::Effect(spec) = decide(&Carry::default(), &ev, None).1.remove(0) else {
            unreachable!()
        };
        let (failed, _, _) = decide(
            &Carry::default(),
            &event(EFFECT_FAILED, "boom".into()),
            Some(&spec),
        );
        assert_eq!(failed.failed[&spec.key].attempts, 1);
        let (still, again, _) = decide(&failed, &event(BOOT, String::new()), None);
        assert_eq!(effects(&again), [(DELIVER.to_string(), spec.key.clone())]);
        let (done, _, _) = decide(&still, &event(EFFECT_SUCCEEDED, String::new()), Some(&spec));
        assert!(done.failed.is_empty());
    }

    fn rig() -> runtime::taskrig::TaskRig {
        runtime::taskrig::TaskRig::new(1, MarginComments { sweep_ms: 60_000 }.registration())
            .unwrap()
    }

    #[test_id(tnb951r)]
    #[test]
    fn an_overdue_feed_publishes_the_condition_on_its_topic() {
        let mut rig = rig();
        let down = serde_json::to_string(&Unreachable {
            since_ms: 0,
            error: "refused".into(),
        })
        .unwrap();
        rig.deliver(MARGIN_STREAM, EventKind::new(MARGIN_UNREACHABLE, &down))
            .unwrap();
        rig.advance(UNREACHABLE_PAGE_MS).unwrap();
        let [change] = &watch_topics::asked(&rig)[..] else {
            panic!("one publish")
        };
        assert_eq!(
            (
                change.prefix.as_str(),
                change.set.keys().map(String::as_str).collect::<Vec<_>>()
            ),
            (&*format!("watch/{NAME}"), vec!["all"])
        );
        assert!(
            change.set["all"]
                .text
                .starts_with("margin feed unreachable since "),
            "{change:?}"
        );
    }

    #[test_id(tj9tagw)]
    #[test]
    fn a_dropped_act_is_one_event() {
        let spec = EffectSpec::keyed(DELIVER, "k", "", 1);
        let carry = Carry {
            failed: BTreeMap::from([(
                "k".to_string(),
                Failed {
                    spec,
                    attempts: MAX_ATTEMPTS,
                },
            )]),
            ..Carry::default()
        };
        let boot = event(BOOT, String::new());
        let (mut next, _, said) = decide(&carry, &boot, None);
        let published = topics(&mut next, &boot, &said);
        let [Command::Effect(spec)] = &published[..] else {
            panic!("one publish")
        };
        let change: watch_topics::Change = serde_json::from_str(&spec.input).unwrap();
        assert_eq!((spec.name.as_str(), change.event.map(|e| e.text)), (crate::watchers::WATCH_PUBLISH, Some("margin act k failed 20 times and is dropped until the next restart reads it again".to_string())));
    }

    #[test_id(ty0ut3z)]
    #[test]
    fn a_page_older_than_the_topics_is_not_worded_by_a_dropped_act() {
        let spec = EffectSpec::keyed(DELIVER, "k", "", 1);
        let carry = Carry {
            paged: true,
            unreachable: Some(1_000),
            failed: BTreeMap::from([(
                "k".to_string(),
                Failed {
                    spec,
                    attempts: MAX_ATTEMPTS,
                },
            )]),
            ..Carry::default()
        };
        let boot = event(BOOT, String::new());
        let (mut next, _, said) = decide(&carry, &boot, None);
        topics(&mut next, &boot, &said);
        assert_eq!(
            next.watch.published["all"].text,
            "margin feed unreachable since 1970-01-01T00:00:01Z"
        );
    }

    #[test_id(t4apnd1)]
    #[test]
    fn a_restarted_task_says_the_held_page_again() {
        let mut rig = rig();
        let down = serde_json::to_string(&Unreachable {
            since_ms: 0,
            error: "refused".into(),
        })
        .unwrap();
        rig.deliver(MARGIN_STREAM, EventKind::new(MARGIN_UNREACHABLE, &down))
            .unwrap();
        rig.advance(UNREACHABLE_PAGE_MS).unwrap();
        let page = watch_topics::asked(&rig)[0].set.clone();
        let (_, stream, kind) = MarginComments::boot();
        rig.tick(stream, kind).unwrap();
        let again: Vec<String> = rig
            .requested()
            .iter()
            .filter(|q| q.name == crate::watchers::WATCH_PUBLISH && watch_topics::carries(&q.input))
            .map(|q| q.input.clone())
            .collect();
        assert_eq!(again, [watch_topics::carried(NAME, &page)]);
    }

    #[test_id(thge800)]
    #[test]
    fn a_failed_act_is_tried_again_at_the_failure_plus_the_sweep_and_not_before() {
        let mut rig =
            crate::watchers::due_rig(MarginComments { sweep_ms: 60_000 }.registration(), 60_000)
                .double(DELIVER, |_| Err("smtp down".into()));
        let (_, stream, kind) = MarginComments::boot();
        rig.tick(stream, kind).unwrap();
        let comment = json!({"seq": 3, "kind": "comment_created", "collection_id": "col1", "thread_id": "t1", "comment_id": "c-1", "author": "reader", "visibility": "now", "body": "x"});
        rig.deliver(
            MARGIN_STREAM,
            EventKind::new(
                MARGIN_CHANGED,
                &serde_json::to_string(&Changes {
                    through: 9,
                    changes: vec![comment],
                })
                .unwrap(),
            ),
        )
        .unwrap();
        assert_eq!(crate::watchers::asked_for(&rig, DELIVER), 1);
        rig.advance(59_999).unwrap();
        assert_eq!(
            crate::watchers::asked_for(&rig, DELIVER),
            1,
            "not before the sweep"
        );
        rig.advance(1).unwrap();
        assert_eq!(crate::watchers::asked_for(&rig, DELIVER), 2);
    }
}
