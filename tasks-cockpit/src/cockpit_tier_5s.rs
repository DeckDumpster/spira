//! `cockpit-tier-5s`: the pane's fast tier, probes `now`, `slots` and the pane's `view`. Pattern P1.
//! Contract: `wiki/projects/spira/designs/tasks/cockpit-tier-5s.md`; siblings
//! [`super::cockpit_tier_60s`] and [`super::cockpit_tier_600s`]. The decision, the merge and the
//! runners are shared in [`super::cockpit`]; the probes run in-process (`cockpit_collect::tiers`).
//!
//! # Tick
//!
//! Runs when a store prefix it reads moves, a file or directory its probes key on changes, any
//! unit ends (`unit.ran`), or an answer it holds stops standing (the `Due` the observe's answer
//! carries, [`super::cockpit::due_after`]); never because time passed. The probes ride one observe ([`OBSERVE`], its input
//! naming [`PROBES`]), so an idle tick asks for one probe; each sub-probe keeps its own timeout
//! (`now` 30 s, `slots` 20 s, `view` 60 s) and its skip-if-running inside the runner.
//!
//! # Observe
//!
//! The snapshot is each sub-probe's `Kv` fragment with its status. After the move: `now` reads the
//! `sentinel` task's carried dwarves, timer liveness from `scheduler status` (S13), the `release`
//! library, the hosted `overrides` carry, the `gate.worker` state and `dwarf::capacity`; `slots`
//! reads live dwarves and lanes from the `sentinel` task's carry, and holds and states from the
//! lifecycle projection (S7). An answer showing a live dwarf stands one cadence of this tier
//! (`SPIRA_RUNTIME_COCKPIT_TIER_5S_SECS`, 15 s by default), whatever moves meanwhile. The
//! shared read cache keyed by `SPIRA_PANE_READ_TTL` and the last-good fallback go.
//!
//! # Decide
//!
//! The probes' pure cores (the slots arithmetic) over the snapshot,
//! plus the supervisor's fragment lifecycle (`never/ok/stale/error/timeout`) carried per probe as
//! `{at, status, killed}` ([`TRANSITIONS`]). Fixtures: the `inflight.rs` tests.
//!
//! # Act
//!
//! | Effect | Class | Deadline | Idempotency key | Refuses |
//! |---|---|---|---|---|
//! | `cockpit-tier-5s.publish` | host | 1 s | digest of the merged `Kv` | not the supervised instance (`may_write`) |
//!
//! One effect: the merged snapshot published retained on `cockpit/snapshot`,
//! the readers' contract. The three tiers publish into one `Kv` and one writer merges.
//! `publish` is skipped when the digest is unchanged, and asked again after it fails, its
//! tier file is gone or the process has restarted. The snapshot stores the times ages count from; readers compute the ages.
//! The ops document is kept up by the observe, on every pass.
//!
//! # Silence
//!
//! Snapshot unchanged since the last publish: no effect, no journal. The observe is a probe, never
//! journaled.
//!
//! # Replaces
//!
//! The 5 s rows of `PROBES` and their child chain (supervisor re-exec, `timeout`, `cockpit-collect
//! probe`); per tick `spira-lc` ×2–3, `queue batch show` per repo, `systemctl` ×3, `release`,
//! `overrides.sh`, `git` per dwarf, `date`. Pinned config: [`KEYS`].
//!
//! # Reverse
//!
//! Observe mode shadows `publish`; `SPIRA_RUNTIME_COCKPIT_TIER_WRITE` names the one writer.

use std::collections::BTreeMap;

use runtime::event::*;

use super::cockpit::{
    decide_tier, Carry, FragmentState, Snapshot, FRAGMENT_TRANSITIONS, WRITE_KEY,
};
use task_kernel::flow::Transition;
use task_kernel::flow::Cycle;

pub const NAME: &str = "cockpit-tier-5s";
pub const STREAM: &str = "task.cockpit-tier-5s";
pub const TICK: EventKindTag = "cockpit-tier-5s.tick";
pub const STATE: EventKindTag = "cockpit-tier-5s.state";

pub const OBSERVE: &str = "cockpit-tier-5s.observe";
pub const PUBLISH: &str = "cockpit-tier-5s.publish";
pub const EFFECTS: &[&str] = &[OBSERVE, PUBLISH];

/// The sub-probes [`OBSERVE`] runs, each with its own timeout.
pub const PROBES: &[(&str, u64)] = &[
    ("cockpit.now", 30_000),
    ("cockpit.slots", 20_000),
    ("cockpit.view", 60_000),
];

pub const CADENCE_KEY: &str = "SPIRA_RUNTIME_COCKPIT_TIER_5S_SECS";
pub const KEYS: &[&str] = &[
    CADENCE_KEY,
    WRITE_KEY,
    "SPIRA_SNAP_STALE_S",
    "SPIRA_PANE_READ_TTL",
    "SPIRA_LC_TIMEOUT",
    "SPIRA_TRACE_MARK",
];

pub const OBSERVE_DEADLINE_MS: u64 = 60_000;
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

/// The pure decision: the next carry and the acts (the publish, when the merged `Kv` changed); a refusal
/// naming `may_write` when this is not the supervised instance.
pub fn decide(carry: &Carry, snap: &Snapshot) -> Result<(Carry, Vec<EffectSpec>), String> {
    decide_tier(carry, snap, PUBLISH)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CockpitTier5s {
    pub interval_ms: u64,
    pub config: BTreeMap<String, String>,
}

impl CockpitTier5s {
    pub fn from_settings(settings: &impl task_kernel::Settings) -> Result<Self, String> {
        Ok(CockpitTier5s {
            interval_ms: task_kernel::flow::cadence_ms(settings, CADENCE_KEY)?,
            config: task_kernel::flow::pinned(settings, KEYS)?,
        })
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("cockpit-tier-5s/boot", STREAM, EventKind::new(TICK, ""))
    }

    pub fn registration(self) -> Registration {
        Registration::new(NAME, self).with_rows(runtime::row_codec!(
            STREAM,
            STATE,
            super::cockpit::ROW_PARTS
        ))
    }
}

impl Handler for CockpitTier5s {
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
                "conditions/",
                "asks/",
                "mendings/",
                "landed/",
                "deliveries/",
            ],
            looks: &["locks/lifecycle/"],
        },
        plane: runtime::Plane::Work,
        signal: &[],
        boot: CockpitTier5s::boot,
        cadence_ms: |s| task_kernel::flow::cadence(s, CADENCE_KEY),
        files: |s| crate::cockpit::tier_files(PROBES, s),
        units: |_| vec![crate::cockpit::ANY_UNIT.to_string()],
        forge: &[],
        topics: &[
            task_kernel::topics::ALL_REF_TOPICS,
            spira_pub::topics::WORLD_STATE,
            spira_pub::topics::STOPS,
        ],
        period: None,
        effects: EFFECTS,
        runners: &[
            (OBSERVE, |e, _, s| crate::cockpit::observe(e, s, CADENCE_KEY)),
            (PUBLISH, |e, _, s| crate::cockpit::publish(e, s, true)),
        ],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: |s| task_kernel::flow::refuse(NAME, CockpitTier5s::from_settings(s)).registration(),
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    ("cockpit-tier-5s.observe", runtime::pools::EffectClass::Host),
    ("cockpit-tier-5s.publish", runtime::pools::EffectClass::Host),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tier_testing::*;

    fn tier() -> Tier {
        Tier {
            reg: |interval_ms, config| CockpitTier5s { interval_ms, config }.registration(),
            stream: STREAM,
            tick: TICK,
            observe: OBSERVE,
            publish: PUBLISH,
            probes: PROBES,
        }
    }

    #[test_id(ttwyop5)]

    #[test]
    fn a_tick_asks_one_observe_naming_the_probes_and_the_pinned_config() {
        tick_asks_one_observe_naming_the_probes_and_the_pinned_config(&tier());
    }

    #[test_id(t4qo790)]
    #[test]
    fn a_changed_snapshot_is_published_and_an_unchanged_one_is_not() {
        a_changed_snapshot_is_published_and_an_unchanged_one_is_not(&tier());
    }

    #[test_id(tc4p63t)]
    #[test]
    fn an_instance_that_is_not_supervised_publishes_nothing_and_says_why() {
        an_instance_that_is_not_supervised_publishes_nothing_and_says_why(&tier());
    }

    #[test_id(ttawa7b)]
    #[test]
    fn a_failed_publish_is_asked_again_though_the_snapshot_is_unchanged() {
        a_failed_publish_is_asked_again_though_the_snapshot_is_unchanged(&tier());
    }
}
