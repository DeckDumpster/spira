//! `cockpit-tier-60s`: the pane's minute tier, probes `inflight`, `well`, `repo_labels`,
//! `strands`, `ratelim`, `goodput` and the pane's `view_slow`. Pattern P1.
//! Contract: `wiki/projects/spira/designs/tasks/cockpit-tier-60s.md`; siblings
//! [`super::cockpit_tier_5s`] and
//! [`super::cockpit_tier_600s`]. The decision, the merge and the runners are shared in
//! [`super::cockpit`]; the probes run in-process (`cockpit_collect::tiers`).
//!
//! # Tick
//!
//! Woken as [`super::cockpit_tier_5s`] is, by what its probes read; the cadence key is the least gap between two runs. The probes ride one observe
//! ([`OBSERVE`], input naming [`PROBES`]); each keeps its own timeout (`goodput` 30 s,
//! `inflight`, `well`, `repo_labels`, `strands`, `ratelim` and `view_slow` 90 s) and skip-if-running when it overruns the cadence.
//!
//! # Observe
//!
//! `inflight` reads the round/batch and funnel projections (S7b), with no `queue` exec; an answer
//! showing a live dwarf stands one cadence of this tier.
//!
//! # Decide
//!
//! Pure core reused: `inflight::compose`/`segment`. Carry: per-probe fragment status
//! ([`TRANSITIONS`]).
//!
//! # Act
//!
//! | Effect | Class | Deadline | Idempotency key | Refuses |
//! |---|---|---|---|---|
//! | `cockpit-tier-60s.publish` | host | 1 s | digest of the merged `Kv` | not the supervised instance |
//!
//! `publish` merges into the one snapshot writer shared with the other tiers.
//!
//! The `slots` tsd sample is no effect: the observe runner takes it after every ok `slots`
//! fragment (see [`super::cockpit_tier_5s`]), in place of the `tsd-write --family slots` fork, so an
//! idle tick asks only for its observe. The sampler appends only a changed row. A gate on the snapshot would miss `ready`,
//! which moves no key of it, and the first pass after a restart.
//!
//! # Silence
//!
//! Unchanged snapshot: no `publish`; unchanged `slots` fields: no row.
//!
//! # Replaces
//!
//! The `inflight` row and its chain; per minute `bash lib.sh`, `spira-lc` ×4 or more, `tsd-write`
//! ×1. Pinned config: [`KEYS`]; the lanes cap has no key of its own today.
//!
//! # Reverse
//!
//! Observe mode shadows the publish.

use std::collections::BTreeMap;

use runtime::event::*;

use super::cockpit::{
    decide_tier, Carry, FragmentState, Snapshot, FRAGMENT_TRANSITIONS, WRITE_KEY,
};
use task_kernel::flow::Transition;
use task_kernel::flow::Cycle;

pub const NAME: &str = "cockpit-tier-60s";
pub const STREAM: &str = "task.cockpit-tier-60s";
pub const TICK: EventKindTag = "cockpit-tier-60s.tick";
pub const STATE: EventKindTag = "cockpit-tier-60s.state";

pub const OBSERVE: &str = "cockpit-tier-60s.observe";
pub const PUBLISH: &str = "cockpit-tier-60s.publish";
pub const EFFECTS: &[&str] = &[OBSERVE, PUBLISH];

/// The sub-probes [`OBSERVE`] runs, each with its own timeout.
pub const PROBES: &[(&str, u64)] = &[
    ("cockpit.inflight", 60_000),
    ("cockpit.well", 90_000),
    ("cockpit.repo_labels", 90_000),
    ("cockpit.strands", 90_000),
    ("cockpit.ratelim", 90_000),
    ("cockpit.goodput", 30_000),
    ("cockpit.view_slow", 90_000),
];

pub const CADENCE_KEY: &str = task_kernel::world::SLOTS_CADENCE_KEY;
pub const KEYS: &[&str] = &[
    CADENCE_KEY,
    WRITE_KEY,
    "SPIRA_LC_TIMEOUT",
    "SPIRA_BDQ_CONN_RETRIES",
];

pub const OBSERVE_DEADLINE_MS: u64 = 120_000;
const CYCLE: Cycle = Cycle {
    stream: STREAM,
    tick: TICK,
    observe: OBSERVE,
    deadline_ms: OBSERVE_DEADLINE_MS,
};

pub const TRANSITIONS: &[Transition<FragmentState>] = FRAGMENT_TRANSITIONS;

/// A fragment's next status on `on`, or a refusal naming the status it is in.
pub fn step(from: FragmentState, on: &str) -> Result<FragmentState, String> {
    super::cockpit::step(from, on)
}

/// The pure decision: the next carry and the publish when the merged `Kv` changed; a refusal
/// naming `may_write` when this is not the supervised instance.
pub fn decide(carry: &Carry, snap: &Snapshot) -> Result<(Carry, Vec<EffectSpec>), String> {
    decide_tier(carry, snap, PUBLISH)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CockpitTier60s {
    pub interval_ms: u64,
    pub config: BTreeMap<String, String>,
}

impl CockpitTier60s {
    pub fn from_settings(settings: &impl task_kernel::Settings) -> Result<Self, String> {
        Ok(CockpitTier60s {
            interval_ms: task_kernel::flow::cadence_ms(settings, CADENCE_KEY)?,
            config: task_kernel::flow::pinned(settings, KEYS)?,
        })
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("cockpit-tier-60s/boot", STREAM, EventKind::new(TICK, ""))
    }

    pub fn registration(self) -> Registration {
        Registration::new(NAME, self).with_rows(runtime::row_codec!(
            STREAM,
            STATE,
            super::cockpit::ROW_PARTS
        ))
    }
}

impl Handler for CockpitTier60s {
    fn interests(&self) -> &[EventKindTag] {
        &[TICK, EFFECT_SUCCEEDED, EFFECT_FAILED, EFFECT_TIMED_OUT]
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        if let Some(retry) = super::cockpit::forget_failed_publish(view, ev, STATE, PUBLISH) {
            return retry;
        }
        CYCLE.handle_due(
            self.interval_ms,
            view,
            ev,
            || super::cockpit::probe_input(PROBES, &self.config),
            |body| super::cockpit::answer(ctx, view, ev, STATE, body, decide),
            |body| super::cockpit::due_after(ev.at, body),
        )
    }
}

// ---- the task's row ----

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: crate::Host> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::Looks {
            wakes: &[
                "lifecycle/",
                "readiness/",
                "batches/",
                "planning/",
                "asks/",
                "edges/",
                "stays/",
                "telemetry/sections/",
                "deliveries/",
            ],
            looks: &["locks/lifecycle/"],
        },
        plane: runtime::Plane::Work,
        signal: &[],
        boot: CockpitTier60s::boot,
        cadence_ms: |s| task_kernel::flow::cadence(s, CADENCE_KEY),
        files: |s| crate::cockpit::tier_files(PROBES, s),
        units: |_| vec![crate::cockpit::ANY_UNIT.to_string()],
        forge: &[],
        topics: task_kernel::topics::HEARS_WORLD,
        period: None,
        effects: EFFECTS,
        runners: &[
            (OBSERVE, |e, _, s| crate::cockpit::observe(e, s, CADENCE_KEY)),
            (PUBLISH, |e, _, s| crate::cockpit::publish(e, s, false)),
        ],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: |s| task_kernel::flow::refuse(NAME, CockpitTier60s::from_settings(s)).registration(),
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    ("cockpit-tier-60s.observe", runtime::pools::EffectClass::Host),
    ("cockpit-tier-60s.publish", runtime::pools::EffectClass::Host),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tier_testing::*;

    fn tier() -> Tier {
        Tier {
            reg: |interval_ms, config| CockpitTier60s { interval_ms, config }.registration(),
            stream: STREAM,
            tick: TICK,
            observe: OBSERVE,
            publish: PUBLISH,
            probes: PROBES,
        }
    }

    #[test_id(tnn7v2y)]
    #[test]
    fn a_tick_asks_one_observe_naming_the_probes_and_the_pinned_config() {
        tick_asks_one_observe_naming_the_probes_and_the_pinned_config(&tier());
    }

    #[test_id(trdhcpm)]
    #[test]
    fn a_changed_snapshot_is_published_and_an_unchanged_one_is_not() {
        a_changed_snapshot_is_published_and_an_unchanged_one_is_not(&tier());
    }

    #[test_id(t5jp58l)]
    #[test]
    fn an_instance_that_is_not_supervised_publishes_nothing_and_says_why() {
        an_instance_that_is_not_supervised_publishes_nothing_and_says_why(&tier());
    }

    #[test_id(t3mvhw4)]
    #[test]
    fn a_failed_publish_is_asked_again_though_the_snapshot_is_unchanged() {
        a_failed_publish_is_asked_again_though_the_snapshot_is_unchanged(&tier());
    }
}
