//! Whether the runtime is subscribed to the broker. Driven by `topic.feed`, which the
//! `topic.changed` source submits when that changes, and by the release component's activation
//! record being closed; no timer.
//! Topic: a condition, retained on `watch/topic-feed/broker` while it is not subscribed and no
//! release activation is under way.

use std::path::{Path, PathBuf};

use runtime::event::*;
use serde::{Deserialize, Serialize};

use super::{answers_observe, carried};
use crate::watch_topics::{self, Watched};

pub const NAME: &str = "topic-feed";
pub const STREAM: &str = "task.topic-feed";
pub const BOOT: EventKindTag = "topic-feed.boot";
pub const STATE_TAG: EventKindTag = "topic-feed.state";
pub const SUBJECT: &str = "broker";
/// Asks the release component whether an activation is under way.
pub const ACTIVATING: &str = "topic-feed.activating";
const UNDER_WAY: &str = "under-way";
const ACTIVATING_DEADLINE_MS: u64 = 5_000;

/// The runner of [`ACTIVATING`].
pub fn activating(run_dir: &Path) -> Result<String, String> {
    let running = release::waiting::query(&run_dir.join("release"))?;
    Ok(if running.is_some() { UNDER_WAY } else { "none" }.into())
}

/// The record whose closing ends an activation, which the row wakes on.
pub fn watched(run_dir: &Path) -> Vec<PathBuf> {
    vec![release::waiting::record_path(&run_dir.join("release"))]
}

/// Carried between events as the body of the latest state event.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Carry {
    /// Counts state changes: the carry is written on whichever stream the event came from, and the newest is the highest.
    pub rev: u64,
    pub watch: Watched,
    /// Why the subscription is down; `None` while it is up.
    #[serde(default)]
    pub lost: Option<String>,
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

/// The carry's condition brought to what `lost` says, and the publish that asks for if it moved.
fn decide(carry: &Carry, lost: Option<&str>, at: u64) -> (Carry, Option<EffectSpec>) {
    let mut next = carry.clone();
    next.lost = lost.map(str::to_string);
    let held = lost.map(|why| {
        next.watch.kept(SUBJECT, SUBJECT, || {
            format!("BROKER: the runtime is not subscribed, so no topic wakes a task: {why}")
        })
    });
    let publish = next.watch.pass(NAME, held.into_iter().collect(), at);
    (next, publish)
}

/// A loss not yet raised waits on the release component's answer.
fn unraised(carry: &Carry) -> bool {
    carry.lost.is_some() && carry.watch.find(SUBJECT, SUBJECT).is_none()
}

fn ask() -> Command {
    Command::Probe(EffectSpec::probe(ACTIVATING, "", ACTIVATING_DEADLINE_MS))
}

fn moved(carry: &Carry, mut next: Carry, publish: Option<EffectSpec>) -> Vec<Command> {
    let mut cmds: Vec<Command> = publish.map(Command::Effect).into_iter().collect();
    if next != *carry {
        next.rev = carry.rev + 1;
        cmds.push(Command::Emit(EventKind::new(
            STATE_TAG,
            &serde_json::to_string(&next).unwrap_or_default(),
        )));
    }
    cmds
}

/// The condition a lost subscription raises, as the composition delivers it to the broker.
pub fn declared() -> Vec<crate::compose::Declared> {
    use crate::compose::{Declared, Delivery};
    let drive = |hosted: &crate::compose::Hosted, _: &crate::compose::Drive| {
        let publish = decide(&Carry::default(), Some("probe"), 1)
            .1
            .ok_or("a lost subscription asked for no publish")?;
        hosted.run(&publish.name, &publish.input).map(|_| ())
    };
    vec![Declared {
        delivers: Delivery::Topic {
            family: "watch/topic-feed/broker",
            sample: "watch/topic-feed/broker",
        },
        drive,
    }]
}

impl Handler for TopicFeedWatch {
    fn interests(&self) -> &[EventKindTag] {
        &[
            BOOT,
            TOPIC_FEED,
            EFFECT_SUCCEEDED,
            EFFECT_FAILED,
            EFFECT_TIMED_OUT,
        ]
    }

    fn handle(&self, _ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        let carry = [StreamKey(STREAM.into()), StreamKey(TOPIC_STREAM.into())]
            .iter()
            .map(|s| carried::<Carry>(view, s, STATE_TAG))
            .max_by_key(|c| c.rev)
            .unwrap_or_default();
        if let Some(again) = watch_topics::again(view, ev, &carry.watch.published) {
            return vec![Command::Effect(again)];
        }
        // Only an answered "under way" holds the raise: a release component that cannot say is not an activation.
        if answers_observe(view, ev, ACTIVATING) {
            let under_way = ev.kind.tag == EFFECT_SUCCEEDED && ev.kind.body == UNDER_WAY;
            if under_way || !unraised(&carry) {
                return vec![];
            }
            let (next, publish) = decide(&carry, carry.lost.as_deref(), ev.at);
            return moved(&carry, next, publish);
        }
        match ev.kind.tag.as_str() {
            BOOT => {
                let again = watch_topics::say_again(NAME, &carry.watch.published, ev.at)
                    .map(Command::Effect);
                again
                    .into_iter()
                    .chain(unraised(&carry).then(ask))
                    .collect()
            }
            TOPIC_FEED => {
                let Some(feed) = TopicFeed::parse(&ev.kind.body) else {
                    return vec![];
                };
                if feed.up {
                    let (next, publish) = decide(&carry, None, ev.at);
                    return moved(&carry, next, publish);
                }
                let mut next = carry.clone();
                next.lost = Some(feed.why);
                let asks = unraised(&next).then(ask);
                moved(&carry, next, None).into_iter().chain(asks).collect()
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
        rig.deliver(
            TOPIC_STREAM,
            TopicFeed {
                up,
                why: why.into(),
            }
            .kind(),
        )
        .unwrap();
    }

    #[test_id(tsa55w0)]
    #[test]
    fn an_unreachable_broker_raises_the_condition_once_and_its_return_clears_it() {
        let mut rig = runtime::taskrig::TaskRig::new(1, TopicFeedWatch.registration())
            .unwrap()
            .with_sweep();
        says(&mut rig, true);
        assert!(
            watch_topics::asked(&rig).is_empty(),
            "a first connect says nothing"
        );
        says(&mut rig, false);
        says(&mut rig, false);
        says(&mut rig, true);
        let [raised, cleared] = &watch_topics::asked(&rig)[..] else {
            panic!("raised once, cleared once")
        };
        assert_eq!(
            (
                raised.prefix.as_str(),
                raised.set.keys().map(String::as_str).collect::<Vec<_>>()
            ),
            ("watch/topic-feed", vec![SUBJECT])
        );
        assert!(
            raised.set[SUBJECT].text.ends_with("connection refused"),
            "{raised:?}"
        );
        assert!(
            cleared.set.is_empty() && cleared.clear.iter().any(|s| s == SUBJECT),
            "{cleared:?}"
        );
    }

    /// The service's own row, booted over a run directory where an activation is under way.
    fn activating_rig(
        tag: &str,
    ) -> (
        runtime::taskrig::TaskRig,
        release::waiting::Held,
        String,
        testkit::TempDir,
    ) {
        let t = testkit::TempDir::new(tag);
        let state = t.path().join("release");
        std::fs::create_dir_all(&state).unwrap();
        let held =
            release::waiting::begin(&state, &"a".repeat(40), &["spira-broker.service".into()])
                .unwrap();
        let record = release::waiting::record_path(&state).display().to_string();
        let mut s = crate::settings::fixture();
        s.world.run_dir = t.path().to_path_buf();
        let row = crate::tasks::all().find(|r| r.name == NAME).unwrap();
        let run = t.path().to_path_buf();
        let mut rig = runtime::taskrig::TaskRig::new(1, crate::registration(row, &s))
            .unwrap()
            .double(ACTIVATING, move |_| activating(&run))
            .with_sweep();
        let (_, stream, boot) = TopicFeedWatch::boot();
        rig.tick(stream, boot).unwrap();
        (rig, held, record, t)
    }

    #[test_id(tcuw8yy)]
    #[test]
    fn a_feed_lost_to_an_activation_is_raised_only_if_still_lost_when_the_activation_ends() {
        let (mut rig, held, record, _t) = activating_rig("topic-feed-activation");

        says(&mut rig, false);
        assert!(
            watch_topics::asked(&rig).is_empty(),
            "an activation's own restart is not a condition"
        );

        drop(held);
        rig.deliver_files(&[&record]).unwrap();
        rig.advance(1).unwrap();
        let [raised] = &watch_topics::asked(&rig)[..] else {
            panic!("raised once: {:?}", watch_topics::asked(&rig))
        };
        assert!(
            raised.set[SUBJECT].text.ends_with("connection refused"),
            "{raised:?}"
        );
    }

    #[test_id(tglm3dk)]
    #[test]
    fn a_feed_that_returns_during_the_activation_says_nothing_when_it_ends() {
        let (mut rig, held, record, _t) = activating_rig("topic-feed-returned");

        says(&mut rig, false);
        says(&mut rig, true);
        drop(held);
        rig.deliver_files(&[&record]).unwrap();
        rig.advance(1).unwrap();
        assert!(
            watch_topics::asked(&rig).is_empty(),
            "{:?}",
            watch_topics::asked(&rig)
        );
    }
}
