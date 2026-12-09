//! `cockpit-tier-600s`: the pane's slow tier, probes `core_detail`,
//! `dup_refs`, `unsent`, `czar_triggers` and `hel`. Pattern P1.
//! Contract: `wiki/projects/spira/designs/tasks/cockpit-tier-600s.md`; siblings
//! [`super::cockpit_tier_5s`] and [`super::cockpit_tier_60s`]. The decision, the merge and the
//! runners are shared in [`super::cockpit`]; the probes run in-process (`cockpit_collect::tiers`).
//!
//! # Tick
//!
//! Woken as [`super::cockpit_tier_5s`] is, by what its probes read; the cadence key is the least gap between two runs. The `unsent` probe asks no remote: it reads the remote-tracking refs as the last push or fetch left them. The probes ride one observe
//! ([`OBSERVE`], input naming [`PROBES`]), timeout 300 s each except `core_detail`, which gets the
//! tier deadline. They start together, as `tiers::observe` starts every probe of a tier.
//!
//! # Observe
//!
//! The counts the watchtower sweep reads: the branch backlog and landing funnel of `unsent`, the
//! gate parks of `core_detail`, the duplicate incident refs, the czar trigger classes and the
//! reap log's failed deletes, from the store's projections, the registered repositories' refs and
//! the run directory.
//!
//! # Decide
//!
//! No pure core of its own. A detector answering empty while the store does not answer is `?`,
//! never 0. Carry: fragment status per probe ([`TRANSITIONS`]).
//!
//! # Act
//!
//! | Effect | Class | Deadline | Idempotency key | Refuses |
//! |---|---|---|---|---|
//! | `cockpit-tier-600s.publish` | host | 1 s | digest of the merged `Kv` | not the supervised instance |
//!
//! Nothing else: no probe writes.
//!
//! # Silence
//!
//! No change in the merged `Kv`: no publish, no journal.
//!
//! # Replaces
//!
//! The 600 s rows of `PROBES` and their chain; per 10 min their shell children, `spira-lc content`
//! ×2–4, `git rev-list` per ref. Pinned config: [`KEYS`].
//!
//! # Reverse
//!
//! Observe mode shadows `publish`.

use std::collections::BTreeMap;

use runtime::event::*;

use super::cockpit::{
    decide_tier, Carry, FragmentState, Snapshot, FRAGMENT_TRANSITIONS, WRITE_KEY,
};
use task_kernel::flow::Transition;
use task_kernel::flow::Cycle;

pub const NAME: &str = "cockpit-tier-600s";
pub const STREAM: &str = "task.cockpit-tier-600s";
pub const TICK: EventKindTag = "cockpit-tier-600s.tick";
pub const STATE: EventKindTag = "cockpit-tier-600s.state";

pub const OBSERVE: &str = "cockpit-tier-600s.observe";
pub const PUBLISH: &str = "cockpit-tier-600s.publish";
pub const EFFECTS: &[&str] = &[OBSERVE, PUBLISH];

/// The sub-probes [`OBSERVE`] runs, each with its own timeout.
pub const PROBES: &[(&str, u64)] = &[
    ("cockpit.core_detail", OBSERVE_DEADLINE_MS),
    ("cockpit.dup_refs", 300_000),
    ("cockpit.unsent", 300_000),
    ("cockpit.czar_triggers", 300_000),
    ("cockpit.hel", 300_000),
];

pub const CADENCE_KEY: &str = "SPIRA_RUNTIME_COCKPIT_TIER_600S_SECS";
pub const KEYS: &[&str] = &[CADENCE_KEY, WRITE_KEY, "SPIRA_RUN"];

pub const OBSERVE_DEADLINE_MS: u64 = 600_000;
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

/// The pure decision: the next carry and the acts (the publish when the merged `Kv` changed); a
/// refusal naming `may_write` when this is not the supervised instance.
pub fn decide(carry: &Carry, snap: &Snapshot) -> Result<(Carry, Vec<EffectSpec>), String> {
    decide_tier(carry, snap, PUBLISH)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CockpitTier600s {
    pub interval_ms: u64,
    pub config: BTreeMap<String, String>,
}

impl CockpitTier600s {
    pub fn from_settings(settings: &impl task_kernel::Settings) -> Result<Self, String> {
        Ok(CockpitTier600s {
            interval_ms: task_kernel::flow::cadence_ms(settings, CADENCE_KEY)?,
            config: task_kernel::flow::pinned(settings, KEYS)?,
        })
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("cockpit-tier-600s/boot", STREAM, EventKind::new(TICK, ""))
    }

    pub fn registration(self) -> Registration {
        Registration::new(NAME, self).with_rows(runtime::row_codec!(
            STREAM,
            STATE,
            super::cockpit::ROW_PARTS
        ))
    }
}

impl Handler for CockpitTier600s {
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
        reads: task_kernel::Reads::Only(&["lifecycle/", "readiness/", "batches/", "planning/"]),
        plane: runtime::Plane::Work,
        signal: &[],
        boot: CockpitTier600s::boot,
        cadence_ms: |s| task_kernel::flow::cadence(s, CADENCE_KEY),
        files: |s| crate::cockpit::tier_files(PROBES, s),
        units: |_| vec![crate::cockpit::ANY_UNIT.to_string()],
        forge: &[],
        topics: &[task_kernel::topics::ALL_REF_TOPICS],
        period: None,
        effects: EFFECTS,
        runners: &[
            (OBSERVE, |e, _, s| crate::cockpit::observe(e, s, CADENCE_KEY)),
            (PUBLISH, |e, _, s| crate::cockpit::publish(e, s, false)),
        ],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: |s| task_kernel::flow::refuse(NAME, CockpitTier600s::from_settings(s)).registration(),
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    ("cockpit-tier-600s.observe", runtime::pools::EffectClass::Host),
    ("cockpit-tier-600s.publish", runtime::pools::EffectClass::Host),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tier_testing::*;

    fn tier() -> Tier {
        Tier {
            reg: |interval_ms, config| CockpitTier600s { interval_ms, config }.registration(),
            stream: STREAM,
            tick: TICK,
            observe: OBSERVE,
            publish: PUBLISH,
            probes: PROBES,
        }
    }

    #[test_id(t2vahqp)]
    #[test]
    fn a_tick_asks_one_observe_naming_the_probes_and_the_pinned_config() {
        tick_asks_one_observe_naming_the_probes_and_the_pinned_config(&tier());
    }

    #[test_id(tkquhh0)]
    #[test]
    fn a_changed_snapshot_is_published_and_an_unchanged_one_is_not() {
        a_changed_snapshot_is_published_and_an_unchanged_one_is_not(&tier());
    }

    #[test_id(tfvwust)]
    #[test]
    fn an_instance_that_is_not_supervised_publishes_nothing_and_says_why() {
        an_instance_that_is_not_supervised_publishes_nothing_and_says_why(&tier());
    }

    #[test_id(tp67u7l)]
    #[test]
    fn a_failed_publish_is_asked_again_though_the_snapshot_is_unchanged() {
        a_failed_publish_is_asked_again_though_the_snapshot_is_unchanged(&tier());
    }
}
