//! `cockpit-tier-600s`: the pane's slow tier, probes `livelock`, `drift`,
//! `core_detail`, `sops`, `dup_refs`, `unsent`, `statute`, `czar_triggers` and `hel`. Pattern P1.
//! Contract: `wiki/projects/spira/designs/tasks/cockpit-tier-600s.md`; siblings
//! [`super::cockpit_tier_5s`] and [`super::cockpit_tier_60s`]. The decision, the merge and the
//! runners are shared in [`super::cockpit`]; the probes run in-process (`cockpit_collect::tiers`).
//!
//! # Tick
//!
//! Woken as [`super::cockpit_tier_5s`] is, by what its probes read; the cadence key is the least gap between two runs. The `unsent` probe asks no remote: it reads the remote-tracking refs as the last push or fetch left them. The nine probes ride one observe
//! ([`OBSERVE`], input naming [`PROBES`]), timeout 300 s each except `core_detail`, which gets the
//! tier deadline. They start together, as `tiers::observe` starts every probe of a tier.
//!
//! # Observe
//!
//! `livelock`: `strand::detectors::detect_livelocked` and `detect_invalid_closed` with bead lists
//! from the content verb over `LcClient` and states from the lifecycle projection, `git rev-list`
//! per ref (git stays a class B child), the allow file `run/invalid-closed.allow`, and the
//! emptiness positive control, in-process. `drift`: `install::checkout_drift` (a git status of the
//! prod checkout, run only when its worktree digest moved) and `install::unit_drift` (the user
//! unit directory against the install manifest), in-process.
//!
//! # Decide
//!
//! Pure cores: `drift_value(code, out, dirty_word, prefix)` and the LIVELOCK / INVALID-CLOSED /
//! UNFILED-FOLLOW / ALLOWED-IC row classification (LIVELOCK capped at 20 rows). A detector
//! answering empty while the store does not answer is `?`, never 0. Carry: fragment status per
//! probe ([`TRANSITIONS`]). Fixtures: the `drift_value` tests and the strand detector tests.
//!
//! # Act
//!
//! | Effect | Class | Deadline | Idempotency key | Refuses |
//! |---|---|---|---|---|
//! | `cockpit-tier-600s.publish` | host | 1 s | digest of the merged `Kv` | not the supervised instance |
//!
//! Nothing else: neither probe writes. Whether a drift finding should page is a separate decision.
//!
//! # Silence
//!
//! No change in the drift words or the livelock and invalid-closed rows: no publish, no journal.
//!
//! # Replaces
//!
//! The `livelock` and `drift` rows and their chain; per 10 min their shell children,
//! `spira-lc content` ×2–4, the `bd`-via-strand list reads, `git rev-list` per ref.
//! Pinned config: [`KEYS`]; the strand `Config` resolves from `strand::config::Live`.
//!
//! # Reverse
//!
//! Observe mode shadows `publish`.

use std::collections::BTreeMap;

use runtime::event::*;

use super::cockpit::{decide_tier, Carry, FragmentState, Snapshot, FRAGMENT_TRANSITIONS, WRITE_KEY};
use super::Transition;
use crate::tasks::f::Cycle;

pub const NAME: &str = "cockpit-tier-600s";
pub const STREAM: &str = "task.cockpit-tier-600s";
pub const TICK: EventKindTag = "cockpit-tier-600s.tick";
pub const STATE: EventKindTag = "cockpit-tier-600s.state";

pub const OBSERVE: &str = "cockpit-tier-600s.observe";
pub const PUBLISH: &str = "cockpit-tier-600s.publish";
pub const EFFECTS: &[&str] = &[OBSERVE, PUBLISH];

/// The sub-probes [`OBSERVE`] runs, each with its own timeout.
pub const PROBES: &[(&str, u64)] = &[
    ("cockpit.livelock", 300_000),
    ("cockpit.drift", 300_000),
    ("cockpit.core_detail", OBSERVE_DEADLINE_MS),
    ("cockpit.sops", 300_000),
    ("cockpit.dup_refs", 300_000),
    ("cockpit.unsent", 300_000),
    ("cockpit.statute", 300_000),
    ("cockpit.czar_triggers", 300_000),
    ("cockpit.hel", 300_000),
];

pub const CADENCE_KEY: &str = "SPIRA_RUNTIME_COCKPIT_TIER_600S_SECS";
pub const KEYS: &[&str] = &[CADENCE_KEY, WRITE_KEY, "SPIRA_LOCAL_UNITS", "SPIRA_RUN", "SPIRA_TOKEN_PROJECTS", "SPIRA_TOKEN_WINDOW_H"];

pub const OBSERVE_DEADLINE_MS: u64 = 600_000;
const CYCLE: Cycle = Cycle { stream: STREAM, tick: TICK, observe: OBSERVE, deadline_ms: OBSERVE_DEADLINE_MS };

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
    pub fn from_settings(settings: &crate::Settings) -> Result<Self, String> {
        Ok(CockpitTier600s { interval_ms: super::cadence_ms(settings, CADENCE_KEY)?, config: super::pinned(settings, KEYS)? })
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("cockpit-tier-600s/boot", STREAM, EventKind::new(TICK, ""))
    }

    pub fn registration(self) -> Registration {
        Registration::new(NAME, self).with_rows(runtime::row_codec!(STREAM, STATE, super::cockpit::ROW_PARTS))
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
        CYCLE.handle_due(self.interval_ms, view, ev, || super::cockpit::probe_input(PROBES, &self.config), |body| super::cockpit::answer(ctx, view, ev, STATE, body, decide), |body| super::cockpit::due_after(ev.at, body))
    }
}
