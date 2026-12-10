//! The operator's comments in the Margin reader are published on `review/<id>`, their Publish a `cr unseal`.
//! Driven by `margin.changed`; the boot timer only sweeps failed acts for another try.
//! Topics: a condition, retained on `watch/margin-comments/all` while an overdue feed is
//! unreachable; a dropped act is an event on `watch/margin-comments/event`.

pub mod reads;
pub mod review_topics;
mod row;
pub use row::{TaskRow, CLASSES};

use std::collections::BTreeMap;

use margin_client::{Changes, READER};
use runtime::event::*;
use serde::{Deserialize, Serialize};

use super::{answered_spec, carried, iso8601};
use task_kernel::watch_topics::{self, Watched};

/// The body of a `margin.unreachable` event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unreachable {
    pub since_ms: u64,
    pub error: String,
}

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

/// What this task asks of the host's effects.
pub trait HostBinding: crate::Host {
    fn margin_deliver(&self, input: &str) -> Result<String, String>;
    fn margin_publish(&self, input: &str) -> Result<String, String>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rigs;
    use crate::scene::effects;
    use runtime::taskrig::TaskRig;
    use serde_json::json;

    fn at(tag: EventKindTag, body: &str, at: u64) -> Event {
        Event {
            id: EventId("e".into()),
            stream: StreamKey(STREAM.into()),
            kind: EventKind::new(tag, body),
            at,
            cause: None,
            correlation: CorrelationId("c".into()),
        }
    }

    fn changes(list: serde_json::Value) -> String {
        json!({"through": 40, "changes": list}).to_string()
    }

    fn reader_comment(seq: u64, kind: &str, comment: &str) -> serde_json::Value {
        json!({"seq": seq, "kind": kind, "author": READER, "collection_id": "col",
               "thread_id": "th", "comment_id": comment})
    }

    fn act(name: &str, key: &str) -> EffectSpec {
        EffectSpec::keyed(name, key, "{}", 1_000)
    }

    fn rig() -> TaskRig {
        TaskRig::new(1, MarginComments { sweep_ms: 30_000 }.registration())
            .unwrap()
            .double(DELIVER, |_| Ok(String::new()))
            .double(PUBLISH, |_| Ok(String::new()))
            .double(task_kernel::answers::WATCH_PUBLISH, |_| Ok(String::new()))
    }

    fn changed(rig: &mut TaskRig, list: serde_json::Value) {
        rig.deliver(
            MARGIN_STREAM,
            EventKind::new(MARGIN_CHANGED, &changes(list)),
        )
        .unwrap();
    }

    #[test_id(ttnu41s)]
    #[test]
    fn the_readers_new_comment_is_delivered_keyed_by_its_comment() {
        let (_, cmds, _) = decide(
            &Carry::default(),
            &at(
                MARGIN_CHANGED,
                &changes(json!([reader_comment(7, "comment_created", "c1")])),
                1,
            ),
            None,
        );
        let fx = effects(&cmds);
        assert_eq!(fx.len(), 1);
        assert_eq!(
            (fx[0].name.as_str(), fx[0].key.as_str()),
            (DELIVER, "margin-comments:comment:c1")
        );
        let input: Deliver = serde_json::from_str(&fx[0].input).unwrap();
        assert_eq!((input.seq, input.through, input.batch), (7, 40, vec![7]));
    }

    #[test_id(tylnm6w)]
    #[test]
    fn a_threads_creation_counts_as_its_first_comment() {
        let (_, cmds, _) = decide(
            &Carry::default(),
            &at(
                MARGIN_CHANGED,
                &changes(json!([reader_comment(1, "thread_created", "c0")])),
                1,
            ),
            None,
        );
        assert_eq!(effects(&cmds).len(), 1);
    }

    #[test_id(tff15qw)]
    #[test]
    fn a_comment_by_anyone_but_the_reader_is_not_delivered() {
        let mut c = reader_comment(1, "comment_created", "c1");
        c["author"] = json!("claude");
        let (_, cmds, _) = decide(
            &Carry::default(),
            &at(
                MARGIN_CHANGED,
                &changes(json!([c, {"seq": 2, "kind": "edited"}])),
                1,
            ),
            None,
        );
        assert!(cmds.is_empty());
    }

    #[test_id(tnrymyo)]
    #[test]
    fn a_comment_missing_an_id_is_skipped_without_blocking_the_rest() {
        let mut bad = reader_comment(1, "comment_created", "c1");
        bad.as_object_mut().unwrap().remove("thread_id");
        let (_, cmds, _) = decide(
            &Carry::default(),
            &at(
                MARGIN_CHANGED,
                &changes(json!([bad, reader_comment(2, "comment_created", "c2")])),
                1,
            ),
            None,
        );
        let fx = effects(&cmds);
        assert_eq!(fx.len(), 1);
        let input: Deliver = serde_json::from_str(&fx[0].input).unwrap();
        assert_eq!((input.comment.as_str(), input.batch), ("c2", vec![1, 2]));
    }

    #[test_id(ta5lyhp)]
    #[test]
    fn a_published_change_publishes_its_collection_whoever_made_it() {
        let c = json!({"seq": 3, "kind": "published", "author": "anyone", "collection_id": "col"});
        let (_, cmds, _) = decide(
            &Carry::default(),
            &at(MARGIN_CHANGED, &changes(json!([c])), 1),
            None,
        );
        let fx = effects(&cmds);
        assert_eq!(
            (fx[0].name.as_str(), fx[0].key.as_str()),
            (PUBLISH, "margin-comments:publish:col")
        );
        assert_eq!(fx[0].deadline_ms, (PUBLISH_CALL_SECS + 20) * 1000);
    }

    #[test_id(tgfqv7l)]
    #[test]
    fn a_change_body_that_does_not_parse_asks_for_nothing() {
        let (_, cmds, _) = decide(&Carry::default(), &at(MARGIN_CHANGED, "x", 1), None);
        assert!(cmds.is_empty());
    }

    #[test_id(tnux4m5)]
    #[test]
    fn the_feed_answering_ends_an_unreachable_run_and_its_page() {
        let carry = Carry {
            unreachable: Some(5),
            paged: true,
            ..Default::default()
        };
        let (next, _, _) = decide(&carry, &at(MARGIN_CHANGED, &changes(json!([])), 1), None);
        assert_eq!((next.unreachable, next.paged), (None, false));
    }

    #[test_id(tj7wvmm)]
    #[test]
    fn an_unreachable_feed_arms_its_overdue_timer_three_minutes_after_it_began() {
        let body = json!({"since_ms": 10_000, "error": "refused"}).to_string();
        let (next, cmds, _) = decide(
            &Carry::default(),
            &at(MARGIN_UNREACHABLE, &body, 11_000),
            None,
        );
        assert_eq!(next.unreachable, Some(10_000));
        match &cmds[0] {
            Command::Timer { at, kind } => assert_eq!((*at, kind.tag.as_str()), (190_000, OVERDUE)),
            _ => panic!("no timer"),
        }
    }

    #[test_id(t7g0em1)]
    #[test]
    fn an_unreachable_report_while_already_paged_changes_nothing() {
        let carry = Carry {
            unreachable: Some(1),
            paged: true,
            ..Default::default()
        };
        let body = json!({"since_ms": 10_000, "error": "x"}).to_string();
        let (next, cmds, _) = decide(&carry, &at(MARGIN_UNREACHABLE, &body, 11_000), None);
        assert!(cmds.is_empty() && next == carry);
    }

    #[test_id(ttbyobv)]
    #[test]
    fn overdue_pages_only_the_run_still_standing() {
        let body = json!({"since_ms": 10_000, "error": "refused"}).to_string();
        let standing = Carry {
            unreachable: Some(10_000),
            ..Default::default()
        };
        let (next, _, said) = decide(&standing, &at(OVERDUE, &body, 200_000), None);
        assert!(next.paged);
        assert_eq!(
            said,
            vec!["margin feed unreachable since 1970-01-01T00:00:10Z: refused"]
        );
        let ended = Carry::default();
        let (next, _, said) = decide(&ended, &at(OVERDUE, &body, 200_000), None);
        assert!(!next.paged && said.is_empty());
    }

    #[test_id(tkcfkuv)]
    #[test]
    fn a_failed_act_is_kept_with_its_attempts_and_a_success_forgets_it() {
        let spec = act(DELIVER, "k");
        let failed = at(EFFECT_FAILED, "x", 1);
        let (c, _, _) = decide(&Carry::default(), &failed, Some(&spec));
        assert_eq!(c.failed["k"].attempts, 1);
        let (c, _, _) = decide(&c, &at(EFFECT_TIMED_OUT, "", 2), Some(&spec));
        assert_eq!(c.failed["k"].attempts, 2);
        let (c, _, _) = decide(&c, &at(EFFECT_SUCCEEDED, "", 3), Some(&spec));
        assert!(c.failed.is_empty());
    }

    #[test_id(t54nxmv)]
    #[test]
    fn an_outcome_of_some_other_effect_is_not_this_tasks_to_keep() {
        let spec = act("other", "k");
        let (c, _, _) = decide(&Carry::default(), &at(EFFECT_FAILED, "x", 1), Some(&spec));
        assert!(c.failed.is_empty());
        let (c, _, _) = decide(&Carry::default(), &at(EFFECT_FAILED, "x", 1), None);
        assert!(c.failed.is_empty());
    }

    #[test_id(tdw9ipa)]
    #[test]
    fn a_sweep_asks_failed_acts_again_and_drops_one_past_the_attempt_limit() {
        let mut carry = Carry::default();
        carry.failed.insert(
            "again".into(),
            Failed {
                spec: act(DELIVER, "again"),
                attempts: MAX_ATTEMPTS - 1,
            },
        );
        carry.failed.insert(
            "dead".into(),
            Failed {
                spec: act(DELIVER, "dead"),
                attempts: MAX_ATTEMPTS,
            },
        );
        let (next, cmds, said) = decide(&carry, &at(BOOT, "", 1), None);
        assert_eq!(
            effects(&cmds)
                .iter()
                .map(|s| s.key.as_str())
                .collect::<Vec<_>>(),
            ["again"]
        );
        assert_eq!(next.failed.keys().collect::<Vec<_>>(), ["again"]);
        assert_eq!(said.len(), 1);
        assert!(said[0].contains("dead failed 20 times"));
    }

    #[test_id(txs84ws)]
    #[test]
    fn a_comment_that_arrives_is_delivered_through_the_engine() {
        let mut rig = rig();
        changed(
            &mut rig,
            json!([reader_comment(7, "comment_created", "c1")]),
        );
        assert_eq!(rigs::asked(&rig, DELIVER), 1);
    }

    #[test_id(tzebzms)]
    #[test]
    fn a_delivery_that_fails_is_retried_by_the_boot_sweep_and_the_first_failure_arms_a_wake() {
        let n = std::sync::atomic::AtomicUsize::new(0);
        let mut rig = TaskRig::new(1, MarginComments { sweep_ms: 30_000 }.registration())
            .unwrap()
            .double(DELIVER, move |_| {
                match n.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
                    0 => Err("down".into()),
                    _ => Ok(String::new()),
                }
            });
        changed(
            &mut rig,
            json!([reader_comment(7, "comment_created", "c1")]),
        );
        assert_eq!(rigs::asked(&rig, DELIVER), 1);
        rig.tick(STREAM, EventKind::new(BOOT, "")).unwrap();
        assert_eq!(rigs::asked(&rig, DELIVER), 2);
        rig.advance(30_000).unwrap();
        assert_eq!(
            rigs::asked(&rig, DELIVER),
            2,
            "a delivered act is not swept again"
        );
    }

    #[test_id(t4f8l24)]
    #[test]
    fn the_boot_re_arms_its_sweep_a_period_later() {
        let mut rig = rig();
        rig.tick(STREAM, EventKind::new(BOOT, "")).unwrap();
        assert_eq!(rig.engine().next_timer_at(), Some(30_000));
        rig.advance(30_000).unwrap();
        assert_eq!(rig.engine().next_timer_at(), Some(60_000));
    }

    #[test_id(tu328bu)]
    #[test]
    fn a_feed_overdue_is_held_as_a_condition_and_a_return_clears_it() {
        let mut rig = rig();
        let body = json!({"since_ms": 0, "error": "refused"}).to_string();
        rig.deliver(MARGIN_STREAM, EventKind::new(MARGIN_UNREACHABLE, &body))
            .unwrap();
        assert!(rigs::publishes(&rig).is_empty());
        rig.advance(UNREACHABLE_PAGE_MS).unwrap();
        let pubs = rigs::publishes(&rig);
        assert_eq!(pubs.len(), 1, "{pubs:?}");
        assert!(pubs[0]
            .to_string()
            .contains("margin feed unreachable since"));
        changed(&mut rig, json!([]));
        let last = rigs::publishes(&rig).pop().unwrap();
        assert_eq!(last["clear"].as_array().unwrap().len(), 1);
    }

    #[test_id(tdcnb3i)]
    #[test]
    fn a_dropped_act_is_reported_once_as_an_event_at_boot() {
        let mut rig = TaskRig::new(1, MarginComments { sweep_ms: 30_000 }.registration())
            .unwrap()
            .double(DELIVER, |_| Err("down".into()))
            .double(task_kernel::answers::WATCH_PUBLISH, |_| Ok(String::new()));
        changed(
            &mut rig,
            json!([reader_comment(7, "comment_created", "c1")]),
        );
        for _ in 0..MAX_ATTEMPTS {
            rig.tick(STREAM, EventKind::new(BOOT, "")).unwrap();
        }
        assert_eq!(rigs::asked(&rig, DELIVER) as u32, MAX_ATTEMPTS);
        let pubs = rigs::publishes(&rig);
        assert_eq!(pubs.len(), 1, "{pubs:?}");
        assert!(pubs[0]["event"].to_string().contains("c1 failed 20 times"));
    }
}
