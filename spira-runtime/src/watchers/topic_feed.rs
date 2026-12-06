//! Whether the runtime is subscribed to the broker. Driven by `topic.feed`, which the
//! `topic.changed` source submits when that changes; no timer.
//! Topic: a condition, retained on `watch/topic-feed/broker` while it is not subscribed.

use runtime::event::*;
use serde::{Deserialize, Serialize};

use super::carried;
use crate::watch_topics::{self, Watched};

pub const NAME: &str = "topic-feed";
pub const STREAM: &str = "task.topic-feed";
pub const BOOT: EventKindTag = "topic-feed.boot";
pub const STATE_TAG: EventKindTag = "topic-feed.state";
pub const SUBJECT: &str = "broker";

/// Carried between events as the body of the latest state event.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Carry {
    /// Counts state changes: the carry is written on whichever stream the event came from, and the newest is the highest.
    pub rev: u64,
    pub watch: Watched,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TopicFeedWatch;

impl TopicFeedWatch {
    pub fn registration(self) -> Registration {
        Registration::new(NAME, self)
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("topic-feed/boot", STREAM, EventKind::new(BOOT, ""))
    }
}

impl Handler for TopicFeedWatch {
    fn interests(&self) -> &[EventKindTag] {
        &[BOOT, TOPIC_FEED, EFFECT_SUCCEEDED, EFFECT_FAILED, EFFECT_TIMED_OUT]
    }

    fn handle(&self, _ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        let carry = [StreamKey(STREAM.into()), StreamKey(TOPIC_STREAM.into())].iter().map(|s| carried::<Carry>(view, s, STATE_TAG)).max_by_key(|c| c.rev).unwrap_or_default();
        if let Some(again) = watch_topics::again(view, ev, &carry.watch.published) {
            return vec![Command::Effect(again)];
        }
        match ev.kind.tag.as_str() {
            BOOT => watch_topics::say_again(NAME, &carry.watch.published, ev.at).map(Command::Effect).into_iter().collect(),
            TOPIC_FEED => {
                let Some(feed) = TopicFeed::parse(&ev.kind.body) else { return vec![] };
                let mut next = carry.clone();
                let held = (!feed.up).then(|| next.watch.kept(SUBJECT, SUBJECT, || format!("BROKER: the runtime is not subscribed, so no topic wakes a task: {}", feed.why)));
                let publish = next.watch.pass(NAME, held.into_iter().collect(), ev.at);
                let mut cmds: Vec<Command> = publish.map(Command::Effect).into_iter().collect();
                if next != carry {
                    next.rev = carry.rev + 1;
                    cmds.push(Command::Emit(EventKind::new(STATE_TAG, &serde_json::to_string(&next).unwrap_or_default())));
                }
                cmds
            }
            _ => vec![],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn says(rig: &mut runtime::taskrig::TaskRig, up: bool) {
        let why = if up { "" } else { "connection refused" };
        rig.deliver(TOPIC_STREAM, TopicFeed { up, why: why.into() }.kind()).unwrap();
    }

    #[test_id(tsa55w0)]
    #[test]
    fn an_unreachable_broker_raises_the_condition_once_and_its_return_clears_it() {
        let mut rig = runtime::taskrig::TaskRig::new(1, TopicFeedWatch.registration()).unwrap().with_sweep();
        says(&mut rig, true);
        assert!(watch_topics::asked(&rig).is_empty(), "a first connect says nothing");
        says(&mut rig, false);
        says(&mut rig, false);
        says(&mut rig, true);
        let [raised, cleared] = &watch_topics::asked(&rig)[..] else { panic!("raised once, cleared once") };
        assert_eq!((raised.prefix.as_str(), raised.set.keys().map(String::as_str).collect::<Vec<_>>()), ("watch/topic-feed", vec![SUBJECT]));
        assert!(raised.set[SUBJECT].text.ends_with("connection refused"), "{raised:?}");
        assert!(cleared.set.is_empty() && cleared.clear.iter().any(|s| s == SUBJECT), "{cleared:?}");
    }
}
