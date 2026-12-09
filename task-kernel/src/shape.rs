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
            format!("{k} is not in the settings (no row of tasks::all() declares it)")
        })
    };
    pinned(keys, &get).unwrap_or_else(|e| panic!("{task} refuses to build: {e}"))
}
