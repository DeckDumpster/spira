//! What the P1-shaped tasks share: the tick half of the P1 shape (one observe probe, the next
//! tick armed), the carried state read back from its own stream, decide's acts turned into
//! commands, the config each task pins at boot, and the checks its acceptance tests share.
//!
//! A task module keeps its own contract: its snapshot, its carry, its `decide`, its act table.
//! This holds only the plumbing that would otherwise be copied per task.

use std::collections::BTreeMap;

use runtime::event::*;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::answers::{answered_spec, answers_observe, carried, lost_at_restart};

/// One act `decide` asks for: the effect by its contract name, the idempotency key the
/// contract's Act table gives it, and its input.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Act {
    pub effect: String,
    pub key: String,
    pub input: String,
}

impl Act {
    pub fn new(effect: &str, key: impl Into<String>) -> Self {
        Act {
            effect: effect.into(),
            key: key.into(),
            input: String::new(),
        }
    }

    pub fn with_input(mut self, input: impl Into<String>) -> Self {
        self.input = input.into();
        self
    }
}

/// An effect built elsewhere, as an act; its deadline is the Act table's.
impl From<EffectSpec> for Act {
    fn from(spec: EffectSpec) -> Self {
        Act {
            effect: spec.name,
            key: spec.key,
            input: spec.input,
        }
    }
}

/// The fixed names of one task: its stream, its tick, the tag its carry is emitted under, and
/// its observe probe with that probe's deadline.
pub struct Shape {
    pub name: &'static str,
    pub stream: &'static str,
    pub tick: EventKindTag,
    pub state: EventKindTag,
    pub observe: &'static str,
    pub observe_deadline_ms: u64,
}

/// The P1 tick: one memory-only observe probe carrying `input`. The next one comes from what the row declares, never from a timer.
pub fn on_tick(shape: &Shape, input: String) -> Vec<Command> {
    vec![Command::Probe(EffectSpec::probe(
        shape.observe,
        input,
        shape.observe_deadline_ms,
    ))]
}

/// A task's handler that, when one of the task's own effects fails or times out, asks to be woken `retry_ms` later:
/// with no timer of its own, nothing else would look again at what the failure left undone.
pub struct Retrying<H> {
    inner: H,
    shape: &'static Shape,
    retry_ms: u64,
}

impl<H> Retrying<H> {
    pub fn new(inner: H, shape: &'static Shape, retry_ms: u64) -> Self {
        Retrying {
            inner,
            shape,
            retry_ms,
        }
    }
}

impl<H: Handler> Handler for Retrying<H> {
    fn interests(&self) -> &[EventKindTag] {
        self.inner.interests()
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        let mut out = self.inner.handle(ctx, view, ev);
        let failed = ev.kind.tag == EFFECT_FAILED || ev.kind.tag == EFFECT_TIMED_OUT;
        if failed
            && ev.stream.0 == self.shape.stream
            && !lost_at_restart(ev)
            && answered_spec(view, ev).is_some()
        {
            out.push(Command::Due {
                at: ev.at + self.retry_ms,
            });
        }
        out
    }

    fn watches_foreign_outcomes(&self) -> bool {
        self.inner.watches_foreign_outcomes()
    }
}

/// The snapshot `ev` carries when it is the success of this task's observe probe.
pub fn observed<S: DeserializeOwned>(shape: &Shape, view: &Projection, ev: &Event) -> Option<S> {
    if ev.stream.0 != shape.stream
        || ev.kind.tag != EFFECT_SUCCEEDED
        || !answers_observe(view, ev, shape.observe)
    {
        return None;
    }
    serde_json::from_str(&ev.kind.body).ok()
}

/// The task's carried state: the body of its latest `shape.state` event, or the default.
pub fn carry<C: DeserializeOwned + Default>(shape: &Shape, view: &Projection) -> C {
    carried(view, &StreamKey(shape.stream.into()), shape.state)
}

/// The deadline the contract's Act table gives `effect`.
pub fn deadline(acts: &[(&str, u64)], effect: &str) -> Option<u64> {
    acts.iter().find(|(n, _)| *n == effect).map(|(_, d)| *d)
}

/// `work.submitted`: a submission became cuttable (sift recorded its pass), so the batchers look now.
pub const WORK_SUBMITTED: EventKindTag = "work.submitted";

pub const CALL_WANTED: EventKindTag = "call.wanted";

/// The sentinel call's carried-state tag, on [`SENTINEL_CALL_STREAM`].
pub const SENTINEL_CALL_STATE: EventKindTag = "sentinel-call.state";

/// The unit the landing pass runs as.
pub const LANDING_RUN_UNIT: &str = "spira-run-sentinel_2dpass-landing.service";

/// How often the publish task looks, in milliseconds.
pub const PUBLISH_CADENCE_MS: u64 = 1_800_000;

/// How many event sequence numbers one look at the journal reads past its resume point.
pub const EVENT_SEQ_SPAN: u64 = 10_000;
pub const CUT_WANTED: EventKindTag = "queue.step.cut_wanted";
pub const PUBLISH_WANTED: EventKindTag = "queue.step.publish_wanted";
pub const SETTLE_WANTED: EventKindTag = "batch.settle_wanted";
pub const SENTINEL_CALL_STREAM: &str = "task.sentinel-call";
pub const BATCHER_LOCAL_STREAM: &str = "task.batcher.local";
pub const BATCHER_FORGE_STREAM: &str = "task.batcher.forge";
pub const QUEUE_STEP_STREAM: &str = "task.queue.step";
pub const PUBLISH_STREAM: &str = "task.publish";

/// Where each cross-task hand-off is delivered: the streams of the tasks it wakes. A hand-off
/// lands on the target's own stream (`Command::EmitTo`), where its handler hears it; one listed
/// nowhere stays on the emitter's stream.
pub fn targets(tag: &str) -> &'static [&'static str] {
    match tag {
        CALL_WANTED => &[SENTINEL_CALL_STREAM],
        WORK_SUBMITTED | CUT_WANTED => &[BATCHER_LOCAL_STREAM, BATCHER_FORGE_STREAM],
        PUBLISH_WANTED => &[PUBLISH_STREAM],
        SETTLE_WANTED => &[QUEUE_STEP_STREAM],
        _ => &[],
    }
}

/// `decide`'s answer as commands: the carry emitted only when it changed, an act named in `emits` as
/// a hand-off of that tag (`call.wanted`, `work.submitted`, ...) delivered to each of its
/// [`targets`], and every other act as a journaled effect under the deadline its Act table row
/// gives. An act the table does not name is a bug in `decide`, so it panics naming it rather
/// than running under a made-up deadline.
pub fn commands<C: Serialize + PartialEq>(
    shape: &Shape,
    table: &[(&str, u64)],
    emits: &[EventKindTag],
    old: &C,
    new: &C,
    acts: Vec<Act>,
) -> Vec<Command> {
    let mut out = vec![];
    if old != new {
        out.push(Command::Emit(EventKind::new(
            shape.state,
            &serde_json::to_string(new).unwrap_or_default(),
        )));
    }
    for a in acts {
        if emits.contains(&a.effect.as_str()) {
            let kind = EventKind::new(&a.effect, &a.input);
            match targets(&a.effect) {
                [] => out.push(Command::Emit(kind)),
                to => out.extend(to.iter().map(|s| Command::EmitTo {
                    stream: StreamKey(s.to_string()),
                    kind: kind.clone(),
                })),
            }
            continue;
        }
        let deadline_ms = deadline(table, &a.effect).unwrap_or_else(|| {
            panic!(
                "{}: decide asked for {}, which its Act table does not name",
                shape.name, a.effect
            )
        });
        out.push(Command::Effect(EffectSpec {
            name: a.effect,
            input: a.input,
            deadline_ms,
            key: a.key,
        }));
    }
    out
}

/// Every key in `keys` read through `get`, refusing on the first that does not resolve.
pub fn pinned(
    keys: &[&str],
    get: &dyn Fn(&str) -> Result<String, String>,
) -> Result<BTreeMap<String, String>, String> {
    keys.iter()
        .map(|k| get(k).map(|v| (k.to_string(), v)))
        .collect()
}

/// The keys of `task`, pinned at boot from the `Settings` its row's `build` is handed (each row
/// key, as `Settings::from_lookup` read it). A key the settings do not hold refuses the build
/// naming it: there is no default, and no read of the process's own config.
pub fn pin<S: crate::Settings>(
    settings: &S,
    task: &str,
    keys: &[&str],
) -> BTreeMap<String, String> {
    let get = |k: &str| {
        settings.task_config().get(k).cloned().ok_or_else(|| {
            format!("{k} is not in the settings (no row of a composed group declares it)")
        })
    };
    pinned(keys, &get).unwrap_or_else(|e| panic!("{task} refuses to build: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture::{event, requested, show, view, Pins};

    static SHAPE: Shape = Shape {
        name: "t",
        stream: "t.stream",
        tick: "t.tick",
        state: "t.state",
        observe: "t.observe",
        observe_deadline_ms: 9,
    };

    #[test_id(tupmvll)]
    #[test]
    fn an_act_built_by_name_and_key_carries_an_input_only_when_given_one() {
        let act = Act::new("t.write", "k");
        assert_eq!(
            (act.effect.as_str(), act.key.as_str(), act.input.as_str()),
            ("t.write", "k", "")
        );
        assert_eq!(act.with_input("in").input, "in");
        let from = Act::from(EffectSpec::keyed("n", "k", "i", 99));
        assert_eq!(from, Act::new("n", "k").with_input("i"));
    }

    #[test_id(tjvgxjl)]
    #[test]
    fn a_tick_asks_one_observe_probe_with_the_input_and_arms_no_timer() {
        assert_eq!(
            show(&on_tick(&SHAPE, "in".into())),
            ["probe t.observe|t.observe|in|9"]
        );
    }

    fn answered(stream: &str, observe: &str, tag: &str, body: &str) -> (Projection, Event) {
        let asked = requested(stream, "req", &EffectSpec::probe(observe, "", 1));
        let ev = event(stream, tag, body, 50, "ans", Some("req"));
        (view(&[asked, ev.clone()]), ev)
    }

    #[test_id(tcqz6fj)]
    #[test]
    fn the_observe_snapshot_is_read_from_this_streams_succeeded_answer_only() {
        let (v, ev) = answered("t.stream", "t.observe", EFFECT_SUCCEEDED, "[1]");
        assert_eq!(observed::<Vec<u8>>(&SHAPE, &v, &ev), Some(vec![1]));
        let (v, ev) = answered("t.stream", "t.observe", EFFECT_FAILED, "[1]");
        assert_eq!(observed::<Vec<u8>>(&SHAPE, &v, &ev), None);
        let (v, ev) = answered("t.stream", "t.write", EFFECT_SUCCEEDED, "[1]");
        assert_eq!(observed::<Vec<u8>>(&SHAPE, &v, &ev), None);
        let (v, ev) = answered("other", "t.observe", EFFECT_SUCCEEDED, "[1]");
        assert_eq!(observed::<Vec<u8>>(&SHAPE, &v, &ev), None);
        let (v, ev) = answered("t.stream", "t.observe", EFFECT_SUCCEEDED, "garbage");
        assert_eq!(observed::<Vec<u8>>(&SHAPE, &v, &ev), None);
    }

    #[test_id(tj7mdsz)]
    #[test]
    fn the_carry_is_the_latest_state_of_this_shape_and_the_default_before_one() {
        let at = |n: &str, id: &str| event("t.stream", "t.state", n, 1, id, None);
        assert_eq!(
            carry::<u32>(&SHAPE, &view(&[at("1", "a"), at("2", "b")])),
            2
        );
        assert_eq!(carry::<u32>(&SHAPE, &view(&[])), 0);
    }

    #[test_id(tupd34l)]
    #[test]
    fn an_act_has_the_deadline_its_table_row_gives_and_none_when_the_table_lacks_it() {
        assert_eq!(deadline(&[("a", 1), ("b", 2)], "b"), Some(2));
        assert_eq!(deadline(&[("a", 1)], "b"), None);
    }

    #[test_id(t36vdrj)]
    #[test]
    fn a_hand_off_is_delivered_to_the_streams_of_the_tasks_it_wakes_and_others_to_none() {
        assert_eq!(targets(CALL_WANTED), [SENTINEL_CALL_STREAM]);
        assert_eq!(
            targets(WORK_SUBMITTED),
            [BATCHER_LOCAL_STREAM, BATCHER_FORGE_STREAM]
        );
        assert_eq!(targets(CUT_WANTED), targets(WORK_SUBMITTED));
        assert_eq!(targets(PUBLISH_WANTED), [PUBLISH_STREAM]);
        assert_eq!(targets(SETTLE_WANTED), [QUEUE_STEP_STREAM]);
        assert!(targets("anything.else").is_empty());
    }

    const TABLE: &[(&str, u64)] = &[("t.write", 4)];

    #[test_id(ts84i97)]
    #[test]
    fn a_decision_emits_its_carry_only_when_it_changed_then_asks_each_act_under_its_deadline() {
        let acts = || vec![Act::new("t.write", "k").with_input("i")];
        let moved = commands(&SHAPE, TABLE, &[], &1, &2, acts());
        assert_eq!(show(&moved), ["emit t.state 2", "effect t.write|k|i|4"]);
        let same = commands(&SHAPE, TABLE, &[], &1, &1, acts());
        assert_eq!(show(&same), ["effect t.write|k|i|4"]);
    }

    #[test_id(totupn5)]
    #[test]
    fn a_hand_off_act_is_emitted_to_each_target_and_one_with_no_target_stays_on_the_emitters_stream(
    ) {
        let out = commands(
            &SHAPE,
            TABLE,
            &[PUBLISH_WANTED, "t.note"],
            &1,
            &1,
            vec![
                Act::new(PUBLISH_WANTED, "").with_input("p"),
                Act::new("t.note", "").with_input("n"),
            ],
        );
        assert_eq!(
            show(&out),
            [
                format!("emit-to {PUBLISH_STREAM} {PUBLISH_WANTED} p"),
                "emit t.note n".to_string()
            ]
        );
        let both = commands(
            &SHAPE,
            TABLE,
            &[WORK_SUBMITTED],
            &1,
            &1,
            vec![Act::new(WORK_SUBMITTED, "")],
        );
        assert_eq!(both.len(), 2);
    }

    #[test_id(tgbicfd)]
    #[test]
    fn an_act_its_table_does_not_name_is_a_bug_in_decide_and_panics_naming_it() {
        let caught = std::panic::catch_unwind(|| {
            show(&commands(
                &SHAPE,
                TABLE,
                &[],
                &1,
                &1,
                vec![Act::new("t.unknown", "")],
            ))
        });
        let msg = caught
            .unwrap_err()
            .downcast_ref::<String>()
            .cloned()
            .unwrap();
        assert!(
            msg.contains("t.unknown") && msg.contains("Act table"),
            "{msg}"
        );
    }

    struct Inner;

    impl Handler for Inner {
        fn interests(&self) -> &[EventKindTag] {
            &["inner.tag"]
        }
        fn handle(&self, _: &Ctx, _: &Projection, _: &Event) -> Vec<Command> {
            vec![Command::Due { at: 1 }]
        }
        fn watches_foreign_outcomes(&self) -> bool {
            true
        }
    }

    fn retried(stream: &str, tag: &str, body: &str) -> Vec<String> {
        let h = Retrying::new(Inner, &SHAPE, 300);
        let asked = requested(stream, "req", &EffectSpec::keyed("t.write", "k", "i", 1));
        let ev = event(stream, tag, body, 100, "ans", Some("req"));
        show(&h.handle(&Ctx::new(100, 1), &view(&[asked, ev.clone()]), &ev))
    }

    #[test_id(tx5fjy5)]
    #[test]
    fn a_failed_effect_of_the_task_is_looked_at_again_a_retry_period_later() {
        assert_eq!(
            retried("t.stream", EFFECT_FAILED, "no"),
            ["due 1", "due 400"]
        );
        assert_eq!(
            retried("t.stream", EFFECT_TIMED_OUT, "slow"),
            ["due 1", "due 400"]
        );
    }

    #[test_id(t93cw7w)]
    #[test]
    fn a_success_a_loss_at_restart_or_another_streams_failure_is_not_retried() {
        assert_eq!(retried("t.stream", EFFECT_SUCCEEDED, ""), ["due 1"]);
        assert_eq!(
            retried(
                "t.stream",
                EFFECT_TIMED_OUT,
                runtime::engine::LOST_AT_RESTART
            ),
            ["due 1"]
        );
        assert_eq!(retried("other", EFFECT_FAILED, "no"), ["due 1"]);
    }

    #[test_id(t36v5tq)]
    #[test]
    fn a_failure_with_no_request_behind_it_is_not_retried() {
        let h = Retrying::new(Inner, &SHAPE, 300);
        let ev = event("t.stream", EFFECT_FAILED, "no", 100, "ans", Some("gone"));
        assert_eq!(
            show(&h.handle(&Ctx::new(100, 1), &view(std::slice::from_ref(&ev)), &ev)),
            ["due 1"]
        );
    }

    #[test_id(t2z4u91)]
    #[test]
    fn the_retrying_handler_hears_and_watches_what_the_one_it_wraps_does() {
        let h = Retrying::new(Inner, &SHAPE, 300);
        assert_eq!(h.interests(), ["inner.tag"]);
        assert!(h.watches_foreign_outcomes());
    }

    #[test_id(t3yd9kv)]
    #[test]
    fn every_key_is_pinned_from_the_door_and_the_first_that_does_not_resolve_refuses() {
        let door = |k: &str| match k {
            "A" | "C" => Ok(format!("v{k}")),
            _ => Err(format!("{k} unknown")),
        };
        assert_eq!(pinned(&["A", "C"], &door).unwrap()["C"], "vC");
        assert_eq!(pinned(&["A", "B", "D"], &door), Err("B unknown".into()));
    }

    #[test_id(tn82c4w)]
    #[test]
    fn a_task_pins_the_keys_of_its_settings_and_refuses_the_build_naming_the_key_they_lack() {
        let pins = Pins::of(&[("A", "1"), ("B", "2")]);
        assert_eq!(pin(&pins, "t", &["A", "B"])["B"], "2");
        let caught = std::panic::catch_unwind(|| pin(&Pins::of(&[("A", "1")]), "t", &["A", "B"]));
        let msg = caught
            .unwrap_err()
            .downcast_ref::<String>()
            .cloned()
            .unwrap();
        assert!(
            msg.starts_with("t refuses to build: B is not in the settings"),
            "{msg}"
        );
    }
}
