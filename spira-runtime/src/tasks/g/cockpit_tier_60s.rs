//! `cockpit-tier-60s`: the pane's minute tier, probes `slots`, `reachable`, `tsd`,
//! `admission`, `well`, `repo_labels`, `strands`, `ratelim`, `core`, `queue`, `mail` and `goodput`. Pattern P1.
//! Contract: `wiki/projects/spira/designs/tasks/cockpit-tier-60s.md`; siblings
//! [`super::cockpit_tier_5s`] and
//! [`super::cockpit_tier_600s`]. The decision, the merge and the runners are shared in
//! [`super::cockpit`]; the probes run in-process (`cockpit_collect::tiers`).
//!
//! # Tick
//!
//! Woken as [`super::cockpit_tier_5s`] is, by what its probes read; the cadence key is the least gap between two runs. The twelve probes ride one observe
//! ([`OBSERVE`], input naming [`PROBES`]); each keeps its own timeout (`slots` and `admission` 20 s,
//! `tsd` 30 s, `well`, `repo_labels`, `strands`, `ratelim`, `queue` and `mail` 90 s, `reachable` and
//! `core` 120 s, the tier deadline) and skip-if-running when it overruns the cadence.
//!
//! # Observe
//!
//! `slots`: live dwarves and lanes from the `sentinel` task's carry, the ready count from the
//! `spira-claim` library (not the pane's own last output, which is a self-loop today), holds and
//! states from the lifecycle projection (S7). `reachable`: the content verb over the in-process
//! `LcClient`, runes from pinned settings, the ctrl file read stays a host read. `tsd`: the metrics
//! store's query API in-process (unverified that `tsd` exposes `where`/`rework` as library calls).
//!
//! # Decide
//!
//! Pure cores reused: `reachable_bfs`, `tsd_keys_with` (`where_line`/`rework_line`) and the slots
//! arithmetic (ceiling, free, pool). Carry: per-probe fragment status ([`TRANSITIONS`]). Fixtures:
//! the `reachable.rs` and `tsd.rs` unit tests.
//!
//! # Act
//!
//! | Effect | Class | Deadline | Idempotency key | Refuses |
//! |---|---|---|---|---|
//! | `cockpit-tier-60s.publish` | host | 1 s | digest of the merged `Kv` | not the supervised instance |
//!
//! `publish` merges into the one `cockpit.env` writer shared with the other tiers.
//!
//! The `slots` tsd sample is no effect: the observe runner takes it after every ok `slots`
//! fragment, in place of the `tsd-write --family slots` fork, so an idle tick asks only for its
//! observe. The sampler appends only a changed row. A gate on the snapshot would miss `ready`,
//! which moves no key of it, and the first pass after a restart.
//!
//! # Silence
//!
//! Unchanged snapshot: no `publish`; unchanged `slots` fields: no row.
//!
//! # Replaces
//!
//! The `slots`, `reachable` and `tsd` rows and their chain; per minute `bash lib.sh`
//! ×(2 + 1 + runes), `spira-lc` ×4 or more, `tsd-query.sh` ×2, `tsd-write` ×1. Pinned config:
//! [`KEYS`]; the lanes cap and the ctrl path have no key of their own today.
//!
//! # Reverse
//!
//! Observe mode shadows the publish.

use std::collections::BTreeMap;

use runtime::event::*;

use super::cockpit::{decide_tier, Carry, FragmentState, Snapshot, FRAGMENT_TRANSITIONS, WRITE_KEY};
use super::Transition;
use crate::tasks::f::Cycle;

pub const NAME: &str = "cockpit-tier-60s";
pub const STREAM: &str = "task.cockpit-tier-60s";
pub const TICK: EventKindTag = "cockpit-tier-60s.tick";
pub const STATE: EventKindTag = "cockpit-tier-60s.state";

pub const OBSERVE: &str = "cockpit-tier-60s.observe";
pub const PUBLISH: &str = "cockpit-tier-60s.publish";
pub const EFFECTS: &[&str] = &[OBSERVE, PUBLISH];

/// The sub-probes [`OBSERVE`] runs, each with its own timeout.
pub const PROBES: &[(&str, u64)] = &[
    ("cockpit.slots", 20_000),
    ("cockpit.reachable", 120_000),
    ("cockpit.tsd", 30_000),
    ("cockpit.admission", 20_000),
    ("cockpit.well", 90_000),
    ("cockpit.repo_labels", 90_000),
    ("cockpit.strands", 90_000),
    ("cockpit.ratelim", 90_000),
    ("cockpit.core", OBSERVE_DEADLINE_MS),
    ("cockpit.queue", 90_000),
    ("cockpit.mail", 90_000),
    ("cockpit.goodput", 30_000),
    ("cockpit.view_slow", 90_000),
];

pub const CADENCE_KEY: &str = "SPIRA_RUNTIME_COCKPIT_TIER_60S_SECS";
pub const KEYS: &[&str] = &[CADENCE_KEY, WRITE_KEY, "SPIRA_LC_TIMEOUT", "SPIRA_BDQ_CONN_RETRIES"];

pub const OBSERVE_DEADLINE_MS: u64 = 120_000;
const CYCLE: Cycle = Cycle { stream: STREAM, tick: TICK, observe: OBSERVE, deadline_ms: OBSERVE_DEADLINE_MS };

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
    pub fn from_settings(settings: &crate::Settings) -> Result<Self, String> {
        Ok(CockpitTier60s { interval_ms: super::cadence_ms(settings, CADENCE_KEY)?, config: super::pinned(settings, KEYS)? })
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("cockpit-tier-60s/boot", STREAM, EventKind::new(TICK, ""))
    }

    pub fn registration(self) -> Registration {
        Registration::new(NAME, self).with_rows(runtime::row_codec!(STREAM, STATE, super::cockpit::ROW_PARTS))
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
        CYCLE.handle_due(self.interval_ms, view, ev, || super::cockpit::probe_input(PROBES, &self.config), |body| super::cockpit::answer(ctx, view, ev, STATE, body, decide), |body| super::cockpit::due_after(ev.at, body))
    }
}
