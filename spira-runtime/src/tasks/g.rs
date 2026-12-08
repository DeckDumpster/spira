//! Family G, sources and collector, of the scheduler consolidation design
//! (`wiki/projects/spira/designs/scheduler-consolidation-2026-11-03.md`). Its rows join the
//! service through `tasks::FAMILIES`.
//!
//! Two kinds of thing live here. The cockpit's three tier tasks are P1 rows. The three
//! sources (`mail.arrived`, `unit.ran`, `submission`) are not rows: each is a
//! `runtime::sources::Source` the host registers, declared in its own module with the event it
//! submits and the backend it reads.

pub use super::f::{cadence_ms, pinned, refuse, Transition};

use super::{Reads, Task};
/// The real sources (S9) are `crate::sources`; their event shapes are this family's.
pub use crate::sources;

pub mod cockpit_ensure;
pub mod cockpit_tier_5s;
pub mod cockpit_tier_600s;
pub mod cockpit_tier_60s;
pub mod concierge_ensure;
pub mod mail_arrived;
pub mod mail_wake;
pub mod submission;
pub mod unit_ran;

/// The ported cockpit tiers. Each tier's runners are the shared ones in [`cockpit`].
pub static TASKS: &[Task] = &[
    Task {
        name: cockpit_ensure::NAME,
        reads: Reads::None,
        plane: runtime::Plane::Work,
        signal: &[],
        boot: cockpit_ensure::CockpitEnsure::boot,
        cadence_ms: |_| cockpit_ensure::CADENCE_MS,
        files: cockpit_ensure::files,
        units: |_| vec![cockpit_ensure::UNIT.to_string()],
        forge: &[],
        topics: &[],
        period: None,
        effects: cockpit_ensure::EFFECTS,
        runners: &[(cockpit_ensure::OBSERVE, |_, _, _| cockpit_ensure::observe())],
        keys: &[],
        build: |_| cockpit_ensure::CockpitEnsure.registration(),
    },
    Task {
        name: cockpit_tier_5s::NAME,
        reads: Reads::Looks {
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
        boot: cockpit_tier_5s::CockpitTier5s::boot,
        cadence_ms: |s| super::f::cadence(s, cockpit_tier_5s::CADENCE_KEY),
        files: |s| cockpit::tier_files(cockpit_tier_5s::PROBES, s),
        units: |_| vec![cockpit::ANY_UNIT.to_string()],
        forge: &[],
        topics: &[
            super::ALL_REF_TOPICS,
            spira_pub::topics::WORLD_STATE,
            spira_pub::topics::STOPS,
        ],
        period: None,
        effects: cockpit_tier_5s::EFFECTS,
        runners: &[
            (cockpit_tier_5s::OBSERVE, cockpit::run_observe),
            (cockpit_tier_5s::PUBLISH, cockpit::run_publish),
        ],
        keys: &[cockpit_tier_5s::KEYS],
        build: |s| {
            refuse(
                cockpit_tier_5s::NAME,
                cockpit_tier_5s::CockpitTier5s::from_settings(s),
            )
            .registration()
        },
    },
    Task {
        name: cockpit_tier_60s::NAME,
        reads: Reads::Looks {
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
        boot: cockpit_tier_60s::CockpitTier60s::boot,
        cadence_ms: |s| super::f::cadence(s, cockpit_tier_60s::CADENCE_KEY),
        files: |s| cockpit::tier_files(cockpit_tier_60s::PROBES, s),
        units: |_| vec![cockpit::ANY_UNIT.to_string()],
        forge: &[],
        topics: super::HEARS_WORLD,
        period: None,
        effects: cockpit_tier_60s::EFFECTS,
        runners: &[
            (cockpit_tier_60s::OBSERVE, cockpit::run_observe),
            (cockpit_tier_60s::PUBLISH, cockpit::run_publish),
        ],
        keys: &[cockpit_tier_60s::KEYS],
        build: |s| {
            refuse(
                cockpit_tier_60s::NAME,
                cockpit_tier_60s::CockpitTier60s::from_settings(s),
            )
            .registration()
        },
    },
    Task {
        name: cockpit_tier_600s::NAME,
        reads: Reads::Only(&["lifecycle/", "readiness/", "batches/", "planning/"]),
        plane: runtime::Plane::Work,
        signal: &[],
        boot: cockpit_tier_600s::CockpitTier600s::boot,
        cadence_ms: |s| super::f::cadence(s, cockpit_tier_600s::CADENCE_KEY),
        files: |s| cockpit::tier_files(cockpit_tier_600s::PROBES, s),
        units: |_| vec![cockpit::ANY_UNIT.to_string()],
        forge: &[],
        topics: &[super::ALL_REF_TOPICS],
        period: None,
        effects: cockpit_tier_600s::EFFECTS,
        runners: &[
            (cockpit_tier_600s::OBSERVE, cockpit::run_observe),
            (cockpit_tier_600s::PUBLISH, cockpit::run_publish),
        ],
        keys: &[cockpit_tier_600s::KEYS],
        build: |s| {
            refuse(
                cockpit_tier_600s::NAME,
                cockpit_tier_600s::CockpitTier600s::from_settings(s),
            )
            .registration()
        },
    },
    mail_wake::ROW,
    concierge_ensure::ROW,
];

/// What the three cockpit tiers share: the fragment lifecycle the supervisor carries per probe,
/// the snapshot shape, the decision that merges a tier's fragments into one `Kv`, the answer
/// step, and the runners each tier's observe, publish and slots sample run on.
pub mod cockpit {
    use std::collections::BTreeMap;

    use runtime::event::*;
    use serde::{Deserialize, Serialize};

    use super::Transition;
    use crate::tasks::f::commands;
    use crate::watchers::{answered_effect, carried};
    use cockpit_ops::health::model::Snapshot as Pane;

    /// The supervisor's fragment status (`never/ok/stale/error/timeout`).
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
    pub enum FragmentState {
        #[default]
        Never,
        Ok,
        Stale,
        Error,
        Timeout,
    }

    impl FragmentState {
        /// The status word the supervisor wrote (`_PROBE_STATUS`), which is also the step's `on`.
        pub fn word(self) -> &'static str {
            match self {
                FragmentState::Never => "never",
                FragmentState::Ok => "ok",
                FragmentState::Stale => "stale",
                FragmentState::Error => "error",
                FragmentState::Timeout => "timeout",
            }
        }

        pub fn of_word(w: &str) -> Option<FragmentState> {
            [
                FragmentState::Never,
                FragmentState::Ok,
                FragmentState::Stale,
                FragmentState::Error,
                FragmentState::Timeout,
            ]
            .into_iter()
            .find(|s| s.word() == w)
        }

        /// Whether a fragment in this status contributes its values (the merge's rule).
        pub fn has_values(self) -> bool {
            matches!(self, FragmentState::Ok | FragmentState::Stale)
        }
    }

    pub const FRAGMENT_TRANSITIONS: &[Transition<FragmentState>] = &[
        Transition {
            from: FragmentState::Never,
            on: "ok",
            to: FragmentState::Ok,
            effects: &[],
        },
        Transition {
            from: FragmentState::Never,
            on: "error",
            to: FragmentState::Error,
            effects: &[],
        },
        Transition {
            from: FragmentState::Never,
            on: "timeout",
            to: FragmentState::Timeout,
            effects: &[],
        },
        Transition {
            from: FragmentState::Ok,
            on: "ok",
            to: FragmentState::Ok,
            effects: &[],
        },
        Transition {
            from: FragmentState::Ok,
            on: "stale",
            to: FragmentState::Stale,
            effects: &[],
        },
        Transition {
            from: FragmentState::Ok,
            on: "error",
            to: FragmentState::Error,
            effects: &[],
        },
        Transition {
            from: FragmentState::Ok,
            on: "timeout",
            to: FragmentState::Timeout,
            effects: &[],
        },
        Transition {
            from: FragmentState::Stale,
            on: "ok",
            to: FragmentState::Ok,
            effects: &[],
        },
        Transition {
            from: FragmentState::Error,
            on: "ok",
            to: FragmentState::Ok,
            effects: &[],
        },
        Transition {
            from: FragmentState::Timeout,
            on: "ok",
            to: FragmentState::Ok,
            effects: &[],
        },
    ];

    /// A fragment's next status on `on`, or a refusal naming the status it is in.
    pub fn step(from: FragmentState, on: &str) -> Result<FragmentState, String> {
        FRAGMENT_TRANSITIONS
            .iter()
            .find(|t| t.from == from && t.on == on)
            .map(|t| t.to)
            .ok_or_else(|| format!("a fragment in {from:?} cannot take {on:?}"))
    }

    /// One sub-probe's answer: its status, when it was read, whether it was killed, its keys.
    #[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
    pub struct Fragment {
        pub status: FragmentState,
        pub at: u64,
        pub killed: bool,
        pub kv: BTreeMap<String, String>,
    }

    /// A tier's observe answer: whether this is the supervised instance (`may_write`) and each
    /// sub-probe's fragment by probe name.
    #[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
    pub struct Snapshot {
        pub supervised: bool,
        /// Whether the tier's file is missing or this process has sent no snapshot yet.
        #[serde(default)]
        pub unpublished: bool,
        pub fragments: BTreeMap<String, Fragment>,
        /// Ms from this pass until an answer it holds stops standing; none off the supervised instance.
        #[serde(default)]
        pub read_again_in_ms: Option<u64>,
    }

    #[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(default)]
    pub struct FragmentCarry {
        pub at: u64,
        pub status: FragmentState,
        pub killed: bool,
    }

    /// `<tier>.state`: each probe's fragment status and the digest of the last published `Kv`.
    #[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(default)]
    pub struct Carry {
        pub fragments: BTreeMap<String, FragmentCarry>,
        pub digest: Option<String>,
    }

    /// What every tier keeps: the digest that stops a republish, and each fragment's time and status.
    pub const ROW_PARTS: &[runtime::rows::Part] = &[
        runtime::rows::Part::Field("digest"),
        runtime::rows::Part::Map {
            name: "fragments",
            drop: &[],
        },
    ];

    pub type Decide = fn(&Carry, &Snapshot) -> Result<(Carry, Vec<EffectSpec>), String>;

    /// The pinned key that names which scheduler instance is the cockpit snapshot's one
    /// writer.
    pub const WRITE_KEY: &str = "SPIRA_RUNTIME_COCKPIT_TIER_WRITE";

    /// A unit pattern that matches every unit the manager reports ended.
    pub const ANY_UNIT: &str = "*";

    /// The files and directories whose change can change an answer of `probes`: what their keys stat.
    pub fn tier_files(probes: &[(&str, u64)], s: &crate::Settings) -> Vec<std::path::PathBuf> {
        let names: Vec<&str> = probes.iter().map(|(n, _)| registry_name(n)).collect();
        let library: Vec<&str> = names
            .iter()
            .copied()
            .filter(|n| !view::is_view_probe(n))
            .collect();
        let mut all = cockpit_collect::probes::inputs::watched_paths(&library);
        if names.contains(&view::FAST) {
            all.extend(view::fast_paths(s));
        }
        let published = crate::tasks::published_files(s);
        all.retain(|p| !published.contains(p));
        all.sort();
        all.dedup();
        all
    }

    /// Ms from `now` until the earliest answer in `fragments` is read again: one with no values at
    /// once, one with them when it stops standing, and each answer about units when the settle
    /// after a started dwarf ends. `None` when there is no answer.
    pub fn read_again_in_ms(
        fragments: &BTreeMap<String, Fragment>,
        now: i64,
        settle_until: i64,
        live_hold: i64,
    ) -> Option<u64> {
        use cockpit_collect::probes::inputs;
        let again = |(name, f): (&String, &Fragment)| {
            let n = registry_name(name);
            if !f.status.has_values() {
                now
            } else if view::is_view_probe(n) {
                view::read_again_at(n, f.at as i64, live_hold)
            } else {
                inputs::read_again_at(
                    n,
                    &f.kv.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
                    f.at as i64,
                    live_hold,
                )
            }
        };
        let at = fragments.iter().map(again).min()?;
        let at = if settle_until > now {
            at.min(settle_until)
        } else {
            at
        };
        Some(u64::try_from(at.max(now) - now).unwrap_or(0) * 1000)
    }

    /// The time a tier's next run is due, from its observe's answer `body`.
    pub fn due_after(at_ms: u64, body: &str) -> Option<u64> {
        serde_json::from_str::<Snapshot>(body)
            .ok()?
            .read_again_in_ms
            .map(|ms| at_ms + ms)
    }

    /// The probe's name as the registry and the pane's meta keys spell it: `cockpit.now` is `now`.
    pub fn registry_name(probe: &str) -> &str {
        probe.strip_prefix("cockpit.").unwrap_or(probe)
    }

    /// The tier's merged `Kv`: per probe in name order its meta keys, then every value key, the
    /// first probe's value winning. A fragment with no values (`never`, `error`, `timeout`)
    /// reads `?` for each key it names, never 0. `_PROBE_AT_` is when the status in `carried`
    /// last moved, not when the probe was last read.
    pub fn merged(
        snap: &Snapshot,
        carried: &BTreeMap<String, FragmentCarry>,
    ) -> Vec<(String, String)> {
        let mut out = vec![];
        for (name, f) in &snap.fragments {
            let n = registry_name(name);
            out.push((
                format!("_PROBE_AT_{n}"),
                carried.get(name).map_or(0, |c| c.at).to_string(),
            ));
            out.push((format!("_PROBE_STATUS_{n}"), f.status.word().to_string()));
            out.push((
                format!("SP_PROBE_KILLED_{n}"),
                u8::from(f.killed).to_string(),
            ));
        }
        let mut seen = std::collections::BTreeSet::new();
        for f in snap.fragments.values() {
            for (k, v) in &f.kv {
                if seen.insert(k.clone()) {
                    out.push((
                        k.clone(),
                        if f.status.has_values() {
                            v.clone()
                        } else {
                            "?".into()
                        },
                    ));
                }
            }
        }
        out
    }

    /// `KEY=value` lines, unquoted: the publish writer quotes.
    pub fn render(kv: &[(String, String)]) -> String {
        kv.iter().map(|(k, v)| format!("{k}={v}\n")).collect()
    }

    /// The pass's own time: it is published with a change and never makes one, as are the
    /// probes' [`cockpit_collect::probes::COMPUTED_AT_KEYS`].
    const PASS_TIME: &str = "SP_AT";

    /// Whether `key` can make a snapshot new. The pane draws a probe only while it is stalled
    /// (`timeout`, `error`), so its status and kill flag count only then. `_PROBE_AT_` moves
    /// only with the status, and every move the pane draws shows in the status line.
    fn in_digest(kv: &[(String, String)], key: &str, value: &str) -> bool {
        if let Some(probe) = key.strip_prefix("SP_PROBE_KILLED_") {
            let status = format!("_PROBE_STATUS_{probe}");
            return kv.iter().any(|(k, v)| *k == status && Pane::is_stalled(v));
        }
        if key.starts_with("_PROBE_STATUS_") {
            return Pane::is_stalled(value);
        }
        key != PASS_TIME
            && !key.starts_with("_PROBE_AT_")
            && !cockpit_collect::probes::COMPUTED_AT_KEYS.contains(&key)
    }

    /// The digest of the keys [`in_digest`] keeps: what makes a snapshot new. A probe moving
    /// among `ok`, `stale` and `never` leaves it where it was.
    pub fn digest(kv: &[(String, String)]) -> String {
        let stable: String = kv
            .iter()
            .filter(|(k, v)| in_digest(kv, k, v))
            .map(|(k, v)| format!("{k}={v}\n"))
            .collect();
        let d = ring::digest::digest(&ring::digest::SHA256, stable.as_bytes());
        d.as_ref()
            .iter()
            .take(16)
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    /// Each probe's carried status after this read. A status moves only along
    /// [`FRAGMENT_TRANSITIONS`]; its `at` is the time it moved, so an idle read changes
    /// nothing. A move the table does not have keeps the carried status.
    pub fn carry_fragments(carry: &Carry, snap: &Snapshot) -> BTreeMap<String, FragmentCarry> {
        snap.fragments
            .iter()
            .map(|(name, f)| {
                let was = carry.fragments.get(name).cloned().unwrap_or_default();
                let next = if was.status == f.status {
                    FragmentCarry {
                        killed: f.killed,
                        ..was
                    }
                } else {
                    match step(was.status, f.status.word()) {
                        Ok(to) => FragmentCarry {
                            at: f.at,
                            status: to,
                            killed: f.killed,
                        },
                        Err(_) => was,
                    }
                };
                (name.clone(), next)
            })
            .collect()
    }

    /// The tier decision: refuse naming `may_write` off the supervised instance; carry each
    /// fragment's status; publish the merged `Kv` as `publish` when its digest moved or the
    /// published files are gone. A pass that read the same values does nothing.
    pub fn decide_tier(
        carry: &Carry,
        snap: &Snapshot,
        publish: &str,
    ) -> Result<(Carry, Vec<EffectSpec>), String> {
        if !snap.supervised {
            return Err(format!(
                "may_write: not the supervised instance; {WRITE_KEY} names the one writer"
            ));
        }
        let fragments = carry_fragments(carry, snap);
        let kv = merged(snap, &fragments);
        let d = digest(&kv);
        let changed = carry.digest.as_deref() != Some(d.as_str());
        let acts = if changed || snap.unpublished {
            vec![EffectSpec::keyed(
                publish,
                format!("{publish}/{d}"),
                render(&kv),
                1_000,
            )]
        } else {
            vec![]
        };
        Ok((
            Carry {
                fragments,
                digest: Some(d),
            },
            acts,
        ))
    }

    /// For the outcome of a `publish` that failed or timed out: drops the carried digest, so the
    /// next pass publishes again. `None` for any other event.
    pub fn forget_failed_publish(
        view: &Projection,
        ev: &Event,
        state: EventKindTag,
        publish: &str,
    ) -> Option<Vec<Command>> {
        if !matches!(ev.kind.tag.as_str(), EFFECT_FAILED | EFFECT_TIMED_OUT)
            || answered_effect(view, ev).as_deref() != Some(publish)
        {
            return None;
        }
        let carry = carried::<Carry>(view, &ev.stream, state);
        Some(commands(
            &carry,
            &Carry {
                digest: None,
                ..carry.clone()
            },
            state,
            vec![],
        ))
    }

    /// Seconds an answer showing something live stands: the cadence of the tier that observes it, 0 for no known tier.
    fn live_hold(tier: Option<&str>, config: &BTreeMap<String, String>) -> i64 {
        let key = match tier {
            Some(super::cockpit_tier_5s::NAME) => super::cockpit_tier_5s::CADENCE_KEY,
            Some(super::cockpit_tier_60s::NAME) => super::cockpit_tier_60s::CADENCE_KEY,
            Some(super::cockpit_tier_600s::NAME) => super::cockpit_tier_600s::CADENCE_KEY,
            _ => return 0,
        };
        config.get(key).and_then(|v| v.parse().ok()).unwrap_or(0)
    }

    /// The observe's input: each sub-probe with its timeout, and the pinned config, as JSON.
    pub fn probe_input(probes: &[(&str, u64)], config: &BTreeMap<String, String>) -> String {
        serde_json::json!({ "probes": probes.iter().map(|(n, t)| serde_json::json!({ "name": n, "timeout_ms": t })).collect::<Vec<_>>(), "config": config }).to_string()
    }

    /// The observe's answer through `decide`: a refusal is a wide-event field, never a write.
    pub fn answer(
        ctx: &Ctx,
        view: &Projection,
        ev: &Event,
        state: EventKindTag,
        body: &str,
        decide: Decide,
    ) -> Vec<Command> {
        let Ok(snap) = serde_json::from_str::<Snapshot>(body) else {
            return vec![];
        };
        let carry = carried::<Carry>(view, &ev.stream, state);
        match decide(&carry, &snap) {
            Ok((next, acts)) => commands(&carry, &next, state, acts),
            Err(refusal) => {
                ctx.event().set("cockpit.refused", refusal.as_str());
                vec![]
            }
        }
    }

    #[derive(Deserialize)]
    struct ProbeArg {
        name: String,
        timeout_ms: u64,
    }

    #[derive(Deserialize)]
    struct ObserveInput {
        probes: Vec<ProbeArg>,
        #[serde(default)]
        config: BTreeMap<String, String>,
    }

    /// The observe runner: the tier's probes in-process through `cockpit_collect::tiers`, each
    /// under its own timeout, as a [`Snapshot`].
    pub fn run_observe(e: &crate::Effects, _: &str, s: &EffectSpec) -> Result<String, String> {
        let input: ObserveInput =
            serde_json::from_str(&s.input).map_err(|e| format!("{}: input: {e}", s.name))?;
        let probes: Vec<(String, std::time::Duration)> = input
            .probes
            .iter()
            .map(|p| {
                (
                    registry_name(&p.name).to_string(),
                    std::time::Duration::from_millis(p.timeout_ms),
                )
            })
            .collect();
        let supervised = input
            .config
            .get(WRITE_KEY)
            .is_some_and(|v| matches!(v.as_str(), "1" | "true"));
        view::set_context(e, supervised);
        let live_hold = live_hold(s.name.strip_suffix(".observe"), &input.config);
        let got = cockpit_collect::tiers::observe_gated(
            &probes,
            view::probe,
            &|name| view::key_of(name, live_hold),
            live_hold,
        );
        let fragments = input
            .probes
            .iter()
            .zip(got)
            .map(|(p, f)| {
                (
                    p.name.clone(),
                    Fragment {
                        status: FragmentState::of_word(f.status).unwrap_or(FragmentState::Error),
                        at: f.at.max(0) as u64,
                        killed: f.killed,
                        kv: f.kv.into_iter().collect(),
                    },
                )
            })
            .collect();
        let tier = s.name.strip_suffix(".observe");
        let run_dir = &e.world.run_dir;
        let unpublished = supervised
            && !run_dir.as_os_str().is_empty()
            && tier.is_some_and(|t| !cockpit_collect::tiers::published(run_dir, t));
        let read_again_in_ms = if supervised {
            read_again_in_ms(
                &fragments,
                cockpit_collect::io::now(),
                cockpit_collect::probes::inputs::settle_until(),
                live_hold,
            )
        } else {
            None
        };
        let mut snap = Snapshot {
            supervised,
            unpublished,
            fragments,
            read_again_in_ms,
        };
        if supervised {
            every_pass(e, tier, &mut snap);
        }
        serde_json::to_string(&snap).map_err(|e| e.to_string())
    }

    /// `wait_ms` from `now`, or the shorter wait until `due`.
    fn no_later_than(wait_ms: Option<u64>, due: Option<i64>, now: i64) -> Option<u64> {
        let due = due.map(|at| u64::try_from(at - now).unwrap_or(0) * 1000);
        wait_ms.into_iter().chain(due).min()
    }

    /// What every pass does whether or not it publishes: the ops document, written only when it
    /// shows something new, and the in-flight segment on the status line files. A document that
    /// must be written again though nothing moves shortens the tier's wait to then.
    fn every_pass(e: &crate::Effects, tier: Option<&str>, snap: &mut Snapshot) {
        if snap.fragments.contains_key(view::FAST_PROBE)
            && !e.world.cockpit_view_dir.as_os_str().is_empty()
        {
            match view::publish(&e.world.cockpit_view_dir) {
                Ok(due) => {
                    snap.read_again_in_ms =
                        no_later_than(snap.read_again_in_ms, due, cockpit_collect::io::now())
                }
                Err(why) => eprintln!("cockpit: the ops document was not written: {why}"),
            }
        }
        if e.world.run_dir.as_os_str().is_empty() {
            return;
        }
        if tier == Some(super::cockpit_tier_5s::NAME) {
            cockpit_collect::tiers::apply_inflight(&e.world.run_dir, &e.world.ctx_status_dir);
        }
        if let Some(slots) = snap
            .fragments
            .get("cockpit.slots")
            .filter(|f| f.status == FragmentState::Ok)
        {
            if let Err(why) = sample_slots(e, &slots.kv) {
                eprintln!("cockpit: the slots sample was not written: {why}");
            }
        }
    }

    /// The tier a `<tier>.publish` effect belongs to.
    fn tier_of(effect: &str) -> &str {
        effect.rsplit_once('.').map_or(effect, |(t, _)| t)
    }

    /// The publish runner: the tier's merged `Kv`, with every other tier's, onto `cockpit/snapshot`.
    pub fn run_publish(e: &crate::Effects, _: &str, s: &EffectSpec) -> Result<String, String> {
        if e.world.run_dir.as_os_str().is_empty() {
            return Err("no run dir configured".into());
        }
        if tier_of(&s.name) == super::cockpit_tier_5s::NAME
            && e.world.cockpit_view_dir.as_os_str().is_empty()
        {
            return Err(view::NO_RUNTIME_DIR.into());
        }
        cockpit_collect::tiers::publish(
            &e.world.run_dir,
            &e.world.ctx_status_dir,
            tier_of(&s.name),
            &s.input,
            &|topic, payload| e.cockpit_send(topic, payload),
        )
    }

    /// The cockpit ops document: the two groups of reads the scheduler keeps in process, written
    /// to the memory-backed runtime directory only when what they show changes.
    pub mod view {
        use std::path::{Path, PathBuf};
        use std::sync::{Arc, Mutex, MutexGuard};

        use cockpit_collect::probes::inputs::{self, Inputs, Key};
        use cockpit_ops::lcgather::{self, Held};
        use spira_store::lc_call::{LcClient, LcError};

        pub const FAST: &str = "view";
        /// [`FAST`] as a tier names it among its probes.
        pub const FAST_PROBE: &str = "cockpit.view";
        pub const SLOW: &str = "view_slow";
        pub const NO_RUNTIME_DIR: &str = "XDG_RUNTIME_DIR is unset: the cockpit document has no runtime directory to be written to";

        /// Whether `name` (a registry name) is one of the view's groups, which [`probe`] answers
        /// and the probe library does not dispatch.
        pub fn is_view_probe(name: &str) -> bool {
            name == FAST || name == SLOW
        }

        struct Context {
            supervised: bool,
            run_dir: PathBuf,
            broker: Option<PathBuf>,
            lc: Option<LcClient>,
            units: Option<Arc<dyn runtime::units::Units>>,
            pool: Option<Arc<round_vm::pool::Pool>>,
            resolved: Arc<Resolved>,
        }

        /// What a pass resolves from the config layers, held while their stamp is unmoved.
        struct Resolved {
            digest: Option<u64>,
            release: Option<PathBuf>,
            repos: spira_config::repos::Registry,
        }

        impl Resolved {
            fn read(digest: Option<u64>) -> Resolved {
                let home = spira_config::resolve::locate_home_for_process().unwrap_or_default();
                Resolved {
                    digest,
                    release: spira_config::release_env::release_root_for_process().ok(),
                    repos: spira_config::repos::Registry::from_env_checkout(
                        std::env::vars().collect(),
                        &home,
                    ),
                }
            }
        }

        static CONTEXT: Mutex<Option<Context>> = Mutex::new(None);
        static FAST_HELD: Mutex<Option<Held>> = Mutex::new(None);
        static SLOW_HELD: Mutex<Option<Held>> = Mutex::new(None);

        fn held(m: &'static Mutex<Option<Held>>) -> MutexGuard<'static, Option<Held>> {
            m.lock().unwrap_or_else(|p| p.into_inner())
        }

        /// What the next probe reads through. A different run directory starts the groups afresh.
        pub fn set_context(e: &crate::Effects, supervised: bool) {
            cockpit_collect::probes::set_units(e.units.clone());
            let mut ctx = CONTEXT.lock().unwrap_or_else(|p| p.into_inner());
            if ctx.as_ref().is_some_and(|c| c.run_dir != e.world.run_dir) {
                *held(&FAST_HELD) = None;
                *held(&SLOW_HELD) = None;
            }
            let digest = Inputs::config_digest();
            let resolved = match ctx
                .as_ref()
                .map(|c| c.resolved.clone())
                .filter(|r| digest.is_some() && r.digest == digest)
            {
                Some(held) => held,
                None => Arc::new(Resolved::read(digest)),
            };
            *ctx = Some(Context {
                resolved,
                supervised,
                run_dir: e.world.run_dir.clone(),
                broker: e.snapshot_broker.clone(),
                lc: (!e.world.lc_socket.as_os_str().is_empty())
                    .then(|| LcClient::socket(e.world.lc_socket.clone())),
                units: e.units.clone(),
                pool: e.vm_pool.clone(),
            });
        }

        fn now() -> i64 {
            spira_config::vtime::now_epoch() as i64
        }

        /// The snapshot the broker retains; none when it cannot be read.
        fn retained_snapshot() -> Option<String> {
            let broker = CONTEXT
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .as_ref()
                .and_then(|c| c.broker.clone());
            match broker {
                Some(socket) => spira_pub::cockpit::read(&socket),
                None => spira_pub::cockpit::read_configured(&spira_config::process::cfg),
            }
            .ok()
        }

        /// The probe function of the two view groups; any other name is the probe library's.
        pub fn probe(name: &str) -> Option<cockpit_collect::probes::Kv> {
            let (slot, fast) = match name {
                FAST => (&FAST_HELD, true),
                SLOW => (&SLOW_HELD, false),
                _ => {
                    return cockpit_collect::probes::run(
                        name,
                        cockpit_collect::probes::Cfg::pinned().ok()?,
                    )
                }
            };
            let (run_dir, lc, units, pool, resolved) = {
                let ctx = CONTEXT.lock().unwrap_or_else(|p| p.into_inner());
                let c = ctx.as_ref()?;
                if !c.supervised {
                    return Some(Vec::new());
                }
                (
                    c.run_dir.clone(),
                    c.lc.clone(),
                    c.units.clone(),
                    c.pool.clone(),
                    c.resolved.clone(),
                )
            };
            let read = |args: &[&str]| -> Result<String, LcError> {
                match store_view::held_read(args) {
                    Some(held) => held,
                    None => cockpit_ops::lcio::answer(
                        lc.as_ref().ok_or_else(|| {
                            LcError::Fault("no store socket is configured".into())
                        })?,
                        args,
                    ),
                }
            };
            let status = || {
                pool.as_ref()
                    .ok_or_else(|| "round-vm status: no pool configured".to_string())?
                    .status_json()
            };
            let cfg = spira_config::process::cfg;
            let logs = || lcgather::victorialogs(&cfg);
            let env = lcgather::Env {
                run_dir: &run_dir,
                lc: &read,
                units: units.as_deref(),
                vm_status: Some(&status),
                cfg: &cfg,
                release: resolved.release.as_deref(),
                repos: &resolved.repos,
                config_digest: resolved.digest,
                logs: &logs,
                snapshot: &retained_snapshot,
            };
            let mut next = held(slot).clone().unwrap_or_default();
            if fast {
                lcgather::gather_fast(&env, now(), &mut next);
                next.set_collect_cpu_ms_s(cockpit_collect::tiers::collect_cpu_ms_per_s(now()));
            } else {
                lcgather::gather_slow(&env, now(), &mut next);
            }
            *held(slot) = Some(next);
            Some(Vec::new())
        }

        /// The key of the probe `name`: [`inputs::key_of`] for the library's, and for the two
        /// groups here what their gather reads. `None` runs it.
        pub fn key_of(name: &str, live_hold: i64) -> Option<Key> {
            let fast = match name {
                FAST => true,
                SLOW => false,
                _ => return inputs::key_of(name, live_hold),
            };
            let mut i = Inputs::watched()?;
            let (supervised, run, pool) = {
                let ctx = CONTEXT.lock().unwrap_or_else(|p| p.into_inner());
                let c = ctx.as_ref()?;
                (
                    c.supervised,
                    c.run_dir.clone(),
                    c.pool.as_ref().map(|p| p.state_dir.clone()),
                )
            };
            i.value((name, supervised, &run));
            i.store();
            let group = held(if fast { &FAST_HELD } else { &SLOW_HELD }).clone();
            if fast {
                // A live dwarf's trace and a leased VM move with nothing here to say so; nor does the
                // scheduler taking a pending ceiling: the key moves once per `live_hold` instead.
                if group.as_ref().and_then(Held::fast).is_some_and(shows_live) {
                    i.value(now().div_euclid(live_hold.max(1)));
                    return Some(i.key(hold_secs(fast, group.as_ref())));
                }
                fast_inputs(&mut i, &run, pool.as_deref(), live_hold);
                i.value(retained_snapshot());
            }
            Some(i.key(hold_secs(fast, group.as_ref())))
        }

        fn shows_live(doc: &cockpit_ops::lcview::Snapshot) -> bool {
            doc.live.as_ref().is_some_and(|l| !l.is_empty())
                || !doc.vm_runs.is_empty()
                || !doc.ceiling_pending.is_empty()
        }

        /// The slow group counts over trailing windows of its sources' own.
        fn hold_secs(fast: bool, group: Option<&Held>) -> i64 {
            if !fast || group.is_some_and(Held::unsure) {
                inputs::UNSURE_HOLD_SECS
            } else {
                inputs::MAX_HOLD_SECS
            }
        }

        /// What the fast group reads besides the store.
        fn fast_inputs(i: &mut Inputs, run: &Path, pool: Option<&Path>, live_hold: i64) {
            i.units(live_hold);
            i.config();
            i.file(&run.join("concierge-session"));
            i.file(&spira_world::halt_stamp_in(run));
            i.file(&tsd::family_path(run, "gate-run"));
            if let Some(state) = pool {
                i.tree(state, 1);
            }
            i.home_refs();
        }

        /// The files and directories the fast group's key stats, and the status line files it keeps the in-flight segment on.
        pub fn fast_paths(s: &crate::Settings) -> Vec<PathBuf> {
            let mut i = Inputs::recording();
            let pool = round_vm::config::Config::load()
                .ok()
                .map(|c| round_vm::cli::pool_for(&c).state_dir);
            fast_inputs(&mut i, &s.world.run_dir, pool.as_deref(), 0);
            if !s.world.ctx_status_dir.as_os_str().is_empty() {
                i.file(&ctx_meter::status::status_dir(&s.world.ctx_status_dir));
            }
            i.into_paths()
        }

        /// When the answer of view group `name`, read at `at`, is read again whatever its inputs say.
        pub fn read_again_at(name: &str, at: i64, live_hold: i64) -> i64 {
            let fast = name == FAST;
            let group = held(if fast { &FAST_HELD } else { &SLOW_HELD }).clone();
            if fast && group.as_ref().and_then(Held::fast).is_some_and(shows_live) {
                return at + live_hold;
            }
            at + hold_secs(fast, group.as_ref())
        }

        /// Tells the probes that read unit states that the effect `name` moved a unit.
        pub fn unit_effect(name: &str, input: &str) {
            use runtime::units::{
                UNIT_RESTART, UNIT_RUN_SCOPE, UNIT_START, UNIT_START_INSTALLED, UNIT_STOP,
            };
            if ![
                UNIT_START,
                UNIT_START_INSTALLED,
                UNIT_STOP,
                UNIT_RESTART,
                UNIT_RUN_SCOPE,
            ]
            .contains(&name)
            {
                return;
            }
            if input.contains(runtime::units::DWARF_TASK)
                || input.contains(runtime::units::DWARF_PREFIX)
            {
                inputs::dwarf_started(now());
            } else {
                inputs::units_moved();
            }
        }

        /// The claim view as the document in memory holds it; none until both groups have read.
        pub fn claim(now: i64) -> Option<cockpit_ops::lcview::Snapshot> {
            let (fast, slow) = (held(&FAST_HELD), held(&SLOW_HELD));
            let mut doc = Held::document(fast.as_ref()?, slow.as_ref()?)?;
            doc.now = now;
            Some(doc)
        }

        /// The tiers' two groups, written by [`lcgather::write_document`].
        pub fn publish(dir: &Path) -> Result<Option<i64>, String> {
            if dir.as_os_str().is_empty() {
                return Err(NO_RUNTIME_DIR.into());
            }
            let (fast, slow) = (held(&FAST_HELD), held(&SLOW_HELD));
            let (Some(fast), Some(slow)) = (fast.as_ref(), slow.as_ref()) else {
                return Ok(None);
            };
            lcgather::write_document(dir, fast, slow, now())
        }

        #[cfg(test)]
        mod tests {
            use super::*;

            #[test_id(t8pp0x7)]
            #[test]
            fn a_pass_that_holds_a_heartbeat_back_is_run_again_before_the_written_lease_runs_out() {
                let dir = testkit::TempDir::new("g-held-heartbeat");
                let repos =
                    spira_config::repos::Registry::new(None, &Default::default(), dir.path());
                let gather = |beat: i64| {
                    let lc = |args: &[&str]| -> Result<String, LcError> {
                        Ok(match args {
                            ["list", "--live"] => serde_json::json!([{"bead_id": "sp-w", "state": "WORKING", "holder": "dwarf-x@7.1", "repo": "spira", "updated_at": beat, "since": 1, "lease_until": beat + 600}]).to_string(),
                            _ => "[]".into(),
                        })
                    };
                    let env = lcgather::Env {
                        run_dir: dir.path(),
                        lc: &lc,
                        units: None,
                        vm_status: None,
                        cfg: &|k| Err(k.into()),
                        release: None,
                        repos: &repos,
                        config_digest: None,
                        logs: &|| Err("no logs".into()),
                        snapshot: &|| None,
                    };
                    let mut group = Held::default();
                    lcgather::gather_fast(&env, beat, &mut group);
                    lcgather::gather_slow(&env, beat, &mut group);
                    *held(&FAST_HELD) = Some(group.clone());
                    *held(&SLOW_HELD) = Some(group);
                };
                let mut effects = crate::Effects::default();
                effects.world.cockpit_view_dir = dir.path().join("view");
                let pass = || {
                    let fragments = [(
                        FAST_PROBE.to_string(),
                        crate::tasks::g::cockpit::Fragment {
                            status: crate::tasks::g::cockpit::FragmentState::Ok,
                            at: 0,
                            killed: false,
                            kv: Default::default(),
                        },
                    )]
                    .into();
                    let mut snap = crate::tasks::g::cockpit::Snapshot {
                        supervised: true,
                        unpublished: false,
                        read_again_in_ms: Some(3_600_000),
                        fragments,
                    };
                    crate::tasks::g::cockpit::every_pass(&effects, None, &mut snap);
                    snap.read_again_in_ms.unwrap()
                };
                let beat = now();
                gather(beat);
                assert_eq!(pass(), 3_600_000, "the first write holds nothing back");
                gather(beat + 1);
                let wait = pass();
                assert!(
                    wait <= 301_000,
                    "run again with half the written lease left: {wait}"
                );
            }
        }
    }

    /// The `slots` tsd fields an ok `slots` fragment carries, by the field names `tsd-write`
    /// wrote; `ready` is not among them, it is read from the claim view.
    const SAMPLED: &[(&str, &str)] = &[
        ("live", "SP_SLOTS_LIVE"),
        ("ceiling", "SP_SLOTS_CEILING"),
        ("capacity_paused", "SP_SLOTS_CAPACITY_PAUSED"),
    ];

    fn sampled(slots: &BTreeMap<String, String>) -> String {
        SAMPLED
            .iter()
            .map(|(field, key)| {
                format!("{field}={}\n", slots.get(*key).map_or("?", String::as_str))
            })
            .collect()
    }

    /// One `slots` tsd row under the run dir, if a field changed.
    fn sample_slots(
        e: &crate::Effects,
        slots: &BTreeMap<String, String>,
    ) -> Result<String, String> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        let claim = view::claim(now);
        cockpit_collect::tiers::slots_sample(
            &e.world.run_dir,
            &with_ready(&sampled(slots), claim.as_ref()),
        )
    }

    /// `input` plus the `ready` field as the claim view counts it; no claim view leaves it unwritten, which the row reads as `?`.
    fn with_ready(input: &str, claim: Option<&cockpit_ops::lcview::Snapshot>) -> String {
        let ready = claim
            .and_then(|c| {
                cockpit_ops::lcview::claim_keys(c)
                    .into_iter()
                    .find(|(k, _)| k == "SP_READY")
            })
            .map(|(_, v)| v);
        match ready {
            Some(n) => format!("{input}ready={n}\n"),
            None => input.to_string(),
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test_id(tlz8woy)]
        #[test]
        fn the_now_probe_is_handed_the_unit_manager_with_the_view_context() {
            let units = runtime::units::unreachable("unused");
            view::set_context(
                &crate::Effects {
                    units: Some(units.clone()),
                    ..crate::Effects::default()
                },
                false,
            );
            assert!(cockpit_collect::probes::units()
                .is_some_and(|u| std::sync::Arc::ptr_eq(&u, &units)));
        }

        fn frag(status: FragmentState, at: u64, kv: &[(&str, &str)]) -> Fragment {
            Fragment {
                status,
                at,
                killed: false,
                kv: kv
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect(),
            }
        }

        fn snap(at: u64, round: &str) -> Snapshot {
            Snapshot {
                supervised: true,
                unpublished: false,
                read_again_in_ms: None,
                fragments: [
                    (
                        "cockpit.now".to_string(),
                        frag(FragmentState::Ok, at, &[("SP_AT", &at.to_string())]),
                    ),
                    (
                        "cockpit.inflight".to_string(),
                        frag(FragmentState::Ok, at, &[("SP_INFLIGHT", round)]),
                    ),
                ]
                .into(),
            }
        }

        #[test_id(teop35r)]
        #[test]
        fn the_slots_sample_counts_ready_from_the_claim_view_and_leaves_it_unknown_without_one() {
            let claim = cockpit_ops::lcview::Snapshot {
                claimable: Some(vec!["sp-a".into(), "sp-b".into()]),
                rows: ["sp-a", "sp-b"]
                    .iter()
                    .map(|id| cockpit_ops::lcview::Row {
                        id: id.to_string(),
                        state: "READY".into(),
                        claim: Some(cockpit_ops::lcview::ClaimView {
                            verdict: cockpit_ops::lcview::Kind::Claimable,
                            blocker: None,
                            runes: vec!["builder".into()],
                        }),
                        ..Default::default()
                    })
                    .collect(),
                ..Default::default()
            };
            assert_eq!(with_ready("live=1\n", Some(&claim)), "live=1\nready=2\n");
            assert_eq!(with_ready("live=1\n", None), "live=1\n");
        }

        #[test_id(txq02y8)]
        #[test]
        fn t5_parity_an_ok_slots_fragment_samples_live_and_ceiling() {
            let kv = [("SP_SLOTS_LIVE", "3"), ("SP_SLOTS_CEILING", "4")]
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .into();
            assert_eq!(
                sampled(&kv),
                "live=3\nceiling=4\ncapacity_paused=?\n",
                "ready is the claim view's, read when the sample runs"
            );
        }

        #[test_id(tmj0lmp)]
        #[test]
        fn a_document_that_must_be_written_again_shortens_the_wait_and_never_lengthens_it() {
            assert_eq!(
                no_later_than(Some(3_600_000), Some(1_300), 1_000),
                Some(300_000)
            );
            assert_eq!(no_later_than(Some(5_000), Some(1_300), 1_000), Some(5_000));
            assert_eq!(no_later_than(Some(5_000), None, 1_000), Some(5_000));
            assert_eq!(no_later_than(None, Some(990), 1_000), Some(0));
        }

        #[test_id(ttkswdi)]
        #[test]
        fn the_digest_ignores_the_pass_time_and_sees_every_other_key() {
            let kv = |extra: &[(&str, &str)]| -> Vec<(String, String)> {
                extra
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect()
            };
            let base = kv(&[("SP_AT", "10"), ("SP_SWEEP_AGE", "1800000000")]);
            assert_eq!(
                digest(&base),
                digest(&kv(&[("SP_AT", "70"), ("SP_SWEEP_AGE", "1800000000")]))
            );
            assert_ne!(
                digest(&base),
                digest(&kv(&[("SP_AT", "10"), ("SP_SWEEP_AGE", "1800000060")]))
            );
        }

        struct Answers(String);

        impl spira_store::lc_call::Transport for Answers {
            fn exchange(
                &self,
                _: &[String],
                _: Option<&str>,
                _: std::time::Duration,
            ) -> Result<spira_store::lc_call::Reply, String> {
                Ok(spira_store::lc_call::Reply {
                    code: 0,
                    out: self.0.clone(),
                    err: String::new(),
                    read_ended: false,
                })
            }
        }

        fn goodput_rows(observed_at: &str, _now_ms: u64) -> Vec<(String, String)> {
            let section = serde_json::json!({ "key": "telemetry/sections/Lifecycle/all", "freshness": { "state": "Fresh" }, "section": { "apiVersion": "spira/v1", "kind": "Lifecycle", "metadata": { "name": "all", "owner": "o", "observedAt": observed_at, "target_latency": "5m", "max_age": "15m" }, "status": {}, "actions": [] } });
            let snapshot =
                serde_json::json!({ "list_rev": 9, "undecodable": [], "sections": [section] });
            let client = spira_store::lc_call::LcClient::over(
                std::sync::Arc::new(Answers(snapshot.to_string())),
                true,
            );
            cockpit_collect::probes::goodput::keys_at(&client)
        }

        #[test_id(t8nq2qg)]
        #[test]
        fn the_goodput_rows_read_a_minute_apart_over_an_unchanged_section_are_one_digest_and_a_new_observation_is_another(
        ) {
            let first = goodput_rows("2026-11-12T14:09:48Z", 1_794_492_600_000);
            assert!(
                first.iter().any(|(k, _)| k.starts_with("SP_GP_SEC0_")),
                "{first:?}"
            );
            assert_eq!(
                digest(&first),
                digest(&goodput_rows("2026-11-12T14:09:48Z", 1_794_492_660_000)),
                "time passing made a new snapshot"
            );
            assert_ne!(
                digest(&first),
                digest(&goodput_rows("2026-11-12T14:09:50Z", 1_794_492_660_000))
            );
        }

        fn hel(status: FragmentState, at: u64, killed: bool, kv: &[(&str, &str)]) -> Snapshot {
            Snapshot {
                supervised: true,
                unpublished: false,
                read_again_in_ms: None,
                fragments: [(
                    "cockpit.hel".to_string(),
                    Fragment {
                        killed,
                        ..frag(status, at, kv)
                    },
                )]
                .into(),
            }
        }

        const DIRTY: &[(&str, &str)] = &[("SP_SENT_FAILED", "1")];

        // covers: UC-cockpit-observability-01
        #[test_id(tknr8sn)]
        #[test]
        fn a_probe_going_stale_and_back_with_unchanged_values_publishes_nothing() {
            let (ok, acts) = decide_tier(
                &Carry::default(),
                &hel(FragmentState::Ok, 10, false, DIRTY),
                "t.publish",
            )
            .unwrap();
            assert_eq!(acts.len(), 1);
            let (stale, acts) = decide_tier(
                &ok,
                &hel(FragmentState::Stale, 10, true, DIRTY),
                "t.publish",
            )
            .unwrap();
            assert!(acts.is_empty(), "{acts:?}");
            assert_eq!(
                stale.fragments["cockpit.hel"].status,
                FragmentState::Stale,
                "the carry records the move"
            );
            let (_, acts) = decide_tier(
                &stale,
                &hel(FragmentState::Ok, 20, false, DIRTY),
                "t.publish",
            )
            .unwrap();
            assert!(acts.is_empty(), "{acts:?}");
        }

        // covers: UC-cockpit-observability-01
        #[test_id(tjiozhd)]
        #[test]
        fn a_probe_entering_or_leaving_a_stalled_status_publishes_with_its_status_keys() {
            for stalled in [FragmentState::Timeout, FragmentState::Error] {
                let (ok, _) = decide_tier(
                    &Carry::default(),
                    &hel(FragmentState::Ok, 10, false, DIRTY),
                    "t.publish",
                )
                .unwrap();
                let (out, acts) =
                    decide_tier(&ok, &hel(stalled, 15, true, &[]), "t.publish").unwrap();
                assert_eq!(acts.len(), 1, "{stalled:?}");
                assert!(
                    acts[0].input.contains(&format!(
                        "_PROBE_STATUS_hel={}\nSP_PROBE_KILLED_hel=1\n",
                        stalled.word()
                    )),
                    "{}",
                    acts[0].input
                );
                let (_, acts) =
                    decide_tier(&out, &hel(FragmentState::Ok, 20, false, DIRTY), "t.publish")
                        .unwrap();
                assert_eq!(acts.len(), 1, "leaving {stalled:?}");
            }
        }

        // covers: UC-cockpit-observability-01
        #[test_id(tcnj3h9)]
        #[test]
        fn the_digest_sees_a_probes_status_and_kill_flag_only_while_it_is_stalled() {
            let of = |status: &str, killed: &str| {
                digest(&[
                    ("_PROBE_STATUS_p".to_string(), status.to_string()),
                    ("SP_PROBE_KILLED_p".to_string(), killed.to_string()),
                ])
            };
            assert_ne!(of("timeout", "0"), of("timeout", "1"));
            assert_ne!(of("error", "0"), of("error", "1"));
            assert_ne!(of("timeout", "1"), of("error", "1"));
            assert_ne!(of("timeout", "1"), of("ok", "1"));
            assert_eq!(of("ok", "0"), of("stale", "1"));
            assert_eq!(of("ok", "0"), of("never", "1"));
        }

        // covers: UC-cockpit-observability-01
        #[test_id(twee3q0)]
        #[test]
        fn an_instance_that_is_not_the_supervised_writer_refuses_to_publish() {
            let mut unsupervised = snap(10, "r1");
            unsupervised.supervised = false;
            let refusal = decide_tier(&Carry::default(), &unsupervised, "t.publish").unwrap_err();
            assert!(refusal.contains(WRITE_KEY), "{refusal}");
            assert!(decide_tier(&Carry::default(), &snap(10, "r1"), "t.publish").is_ok());
        }

        #[test_id(tp7t9po)]
        #[test]
        fn a_pass_where_only_probe_read_times_and_the_clock_moved_does_nothing_and_a_moved_value_publishes_once(
        ) {
            let (first, acts) =
                decide_tier(&Carry::default(), &snap(10, "r1"), "t.publish").unwrap();
            assert_eq!(acts.len(), 1);
            let (second, acts) = decide_tier(&first, &snap(15, "r1"), "t.publish").unwrap();
            assert_eq!(second, first, "an idle read carries nothing new");
            assert!(acts.is_empty(), "{acts:?}");
            let (third, acts) = decide_tier(&second, &snap(20, "r2"), "t.publish").unwrap();
            assert_ne!(third.digest, second.digest);
            assert_eq!(acts.len(), 1);
            assert!(
                acts[0].input.contains("_PROBE_AT_inflight=10\n")
                    && acts[0].input.contains("SP_AT=20\n"),
                "a probe's time is its status's last move, the pass's is the publish's: {}",
                acts[0].input
            );
        }

        #[test_id(tgdxt9r)]
        #[test]
        fn published_files_that_are_gone_are_published_again_though_no_value_moved() {
            let (first, _) = decide_tier(&Carry::default(), &snap(10, "r1"), "t.publish").unwrap();
            let gone = Snapshot {
                unpublished: true,
                ..snap(15, "r1")
            };
            assert_eq!(decide_tier(&first, &gone, "t.publish").unwrap().1.len(), 1);
        }

        #[test_id(tdmjsl2)]
        #[test]
        fn a_status_moves_only_along_the_table_and_its_at_is_the_move() {
            let c = Carry {
                fragments: [(
                    "p".to_string(),
                    FragmentCarry {
                        at: 5,
                        status: FragmentState::Error,
                        killed: true,
                    },
                )]
                .into(),
                digest: None,
            };
            let s = Snapshot {
                supervised: true,
                unpublished: false,
                read_again_in_ms: None,
                fragments: [("p".to_string(), frag(FragmentState::Timeout, 9, &[]))].into(),
            };
            assert_eq!(
                carry_fragments(&c, &s)["p"].status,
                FragmentState::Error,
                "error to timeout is not a move the table has"
            );
            let s = Snapshot {
                supervised: true,
                unpublished: false,
                read_again_in_ms: None,
                fragments: [("p".to_string(), frag(FragmentState::Ok, 9, &[]))].into(),
            };
            assert_eq!(
                carry_fragments(&c, &s)["p"],
                FragmentCarry {
                    at: 9,
                    status: FragmentState::Ok,
                    killed: false
                }
            );
            assert_eq!(
                merged(
                    &Snapshot {
                        supervised: true,
                        unpublished: false,
                        read_again_in_ms: None,
                        fragments: [(
                            "cockpit.x".to_string(),
                            frag(FragmentState::Error, 0, &[("SP_X", "0")])
                        )]
                        .into()
                    },
                    &BTreeMap::new()
                )
                .last(),
                Some(&("SP_X".to_string(), "?".to_string()))
            );
        }

        #[test_id(tm3q3f1)]
        #[test]
        fn an_idle_minute_of_the_five_second_tier_starts_no_child_process_and_asks_for_no_observe()
        {
            use crate::tasks::g::cockpit_tier_5s;
            let dir = testkit::TempDir::new("idle-tier");
            let run = testkit::TempDir::new("idle-tier-run");
            let _env = testkit::env(
                &spira_config::process::fixture_world_env(dir.path(), run.path(), &["spira"])
                    .iter()
                    .map(|(k, v)| (*k, v.as_deref()))
                    .collect::<Vec<_>>(),
            );
            let fx = std::sync::Arc::new(crate::Effects {
                world: crate::world::World {
                    run_dir: run.path().to_path_buf(),
                    ..Default::default()
                },
                ..Default::default()
            });
            let task = crate::tasks::all()
                .find(|t| t.name == cockpit_tier_5s::NAME)
                .unwrap();
            let runner =
                |name: &'static str| task.runners.iter().find(|(n, _)| *n == name).unwrap().1;
            let double = |name: &'static str| {
                let (fx, run) = (fx.clone(), runner(name));
                move |input: &str| run(&fx, "k", &EffectSpec::keyed(name, name, input, 1))
            };
            let settings = crate::fixture::fixture();
            let mut rig = runtime::taskrig::TaskRig::new(
                1,
                crate::waking(task, &settings, (task.build)(&settings)),
            )
            .unwrap()
            .with_sweep()
            .double(cockpit_tier_5s::OBSERVE, double(cockpit_tier_5s::OBSERVE))
            .double(cockpit_tier_5s::PUBLISH, double(cockpit_tier_5s::PUBLISH));
            let (_, stream, kind) = (task.boot)();
            let before = spira_config::bounded::started();
            rig.tick(stream, kind).unwrap();
            let count = |rig: &runtime::taskrig::TaskRig, name: &str| {
                rig.requested().iter().filter(|r| r.name == name).count()
            };
            assert!(
                count(&rig, cockpit_tier_5s::PUBLISH) > 0,
                "the first pass publishes"
            );
            rig.advance(60_000).unwrap();
            assert_eq!(
                count(&rig, cockpit_tier_5s::OBSERVE),
                1,
                "an idle minute asks for no observe after the first pass"
            );
            assert_eq!(
                spira_config::bounded::started(),
                before,
                "an idle tick starts no child"
            );
        }

        #[test_id(txfnl3s)]
        #[test]
        fn the_observe_input_names_every_probe_and_the_writer_key() {
            let cfg: BTreeMap<String, String> = [(WRITE_KEY.to_string(), "1".to_string())].into();
            let input: ObserveInput =
                serde_json::from_str(&probe_input(&[("cockpit.now", 30_000)], &cfg)).unwrap();
            assert_eq!(
                (
                    input.probes[0].name.as_str(),
                    input.probes[0].timeout_ms,
                    input.config[WRITE_KEY].as_str()
                ),
                ("cockpit.now", 30_000, "1")
            );
            assert_eq!(tier_of("cockpit-tier-60s.publish"), "cockpit-tier-60s");
        }
    }
}

/// What the composition requires of the snapshot's publisher.
pub fn declared() -> Vec<crate::compose::Declared> {
    use crate::compose::{Declared, Delivery};
    vec![Declared {
        delivers: Delivery::Topic {
            family: spira_pub::topics::COCKPIT_SNAPSHOT,
            sample: spira_pub::topics::COCKPIT_SNAPSHOT,
        },
        drive: |h, _| {
            h.run(cockpit_tier_60s::PUBLISH, "SP_PROBE=1\n")
                .map(|_| ())
        },
    }]
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::sync::Arc;

    use runtime::taskrig::TaskRig;
    use runtime::units::{Exit, UnitHandle, UnitRan};
    use runtime::{EventKind, Executor};

    use super::*;

    struct Planted {
        _dir: testkit::TempDir,
        _env: testkit::EnvGuard,
        s: crate::Settings,
        run: PathBuf,
    }

    /// The fixture settings, its world on the run directory the test process's config door names (where the probes look), a release directory, and two registered mailboxes.
    fn planted() -> Planted {
        let dir = testkit::TempDir::new("g-rows");
        let release = dir.join("release");
        std::fs::create_dir_all(release.join("bin")).unwrap();
        let env = testkit::env(&[("SPIRA_RELEASE", Some(release.to_str().unwrap()))]);
        let mut s = crate::fixture::fixture();
        let run = cockpit_collect::io::try_run_dir().unwrap();
        s.world.run_dir = run.clone();
        s.world.mail = dir.join("mail");
        s.world.ctx_status_dir = dir.join("ctx");
        s.task_config
            .insert("SPIRA_MAIL".into(), s.world.mail.display().to_string());
        s.task_config.insert(
            "SPIRA_MAIL_READERS".into(),
            "concierge=wake-concierge\nops=wake-ops\n".into(),
        );
        Planted {
            _dir: dir,
            _env: env,
            s,
            run,
        }
    }

    fn row(name: &str) -> &'static Task {
        TASKS.iter().find(|t| t.name == name).unwrap()
    }

    fn runs(e: &runtime::Engine) -> u64 {
        e.status()
            .tasks
            .iter()
            .flat_map(|t| t.runs_by_wake.values())
            .sum()
    }

    /// `row` alone as production wakes it, each of its effects answered by `answer`; booted.
    fn rig_with(
        row: &Task,
        s: &crate::Settings,
        answer: impl Fn(&str) -> Result<String, String> + Clone + Send + Sync + 'static,
    ) -> TaskRig {
        booted(row, crate::waking(row, s, (row.build)(s)), answer)
    }

    fn booted(
        row: &Task,
        reg: runtime::Registration,
        answer: impl Fn(&str) -> Result<String, String> + Clone + Send + Sync + 'static,
    ) -> TaskRig {
        let mut r = row
            .effects
            .iter()
            .fold(TaskRig::new(1, reg).unwrap().with_sweep(), |r, e| {
                r.double(e, answer.clone())
            });
        let (_, stream, kind) = (row.boot)();
        r.tick(stream, kind).unwrap();
        r
    }

    fn asked(r: &TaskRig, effect: &str) -> usize {
        r.requested().iter().filter(|q| q.name == effect).count()
    }

    #[test_id(tbnu4ye)]
    #[test]
    fn an_idle_hour_of_family_g_runs_none_of_its_observes() {
        let w = planted();
        assert_eq!(TASKS.len(), 6);
        let regs: Vec<runtime::Registration> = TASKS
            .iter()
            .map(|row| crate::waking(row, &w.s, (row.build)(&w.s)))
            .collect();
        let clock = runtime::ports::VirtualClock::new(0);
        let changes = Arc::new(runtime::changes::ScriptedChanges::default());
        let mut e =
            runtime::Engine::open(runtime::MemJournal::new(), Arc::new(clock.clone()), regs, 1)
                .unwrap()
                .with_sweep(60_000, changes.clone());
        changes.set(1);
        for row in TASKS {
            assert!(row.period.is_none(), "{} still has a period", row.name);
            let (_, stream, kind) = (row.boot)();
            e.start(stream, kind);
        }
        let answer = |e: &mut runtime::Engine, asked: &mut u64| {
            for p in e.pending_effects() {
                *asked += 1;
                e.complete(&p.key, runtime::Outcome::Succeeded(String::new()))
                    .unwrap();
            }
            e.run_until_idle().unwrap();
        };
        let mut asked = 0;
        e.run_until_idle().unwrap();
        answer(&mut e, &mut asked);
        assert!(
            asked > 0,
            "the boot ticks asked for nothing, so the quiet below proves nothing"
        );
        for _ in 0..3 {
            clock.advance(60_000);
            e.run_until_idle().unwrap();
            answer(&mut e, &mut asked);
        }
        let before = runs(&e);
        asked = 0;
        for _ in 0..61 {
            clock.advance(60_000);
            e.run_until_idle().unwrap();
            answer(&mut e, &mut asked);
        }
        assert_eq!(
            (asked, runs(&e)),
            (0, before),
            "a family g row ran in an idle hour"
        );
    }

    /// The `unit.ran` of `unit`, as the manager reports an end.
    fn ended(unit: &str) -> EventKind {
        let handle = if unit == cockpit::ANY_UNIT {
            UnitHandle::of("planted.unit", "k").unwrap()
        } else {
            UnitHandle::named(unit)
        };
        UnitRan {
            handle,
            exit: Exit::Code(0),
            duration_ms: 1,
        }
        .event_kind()
    }

    #[test_id(t5qgm0d)]
    #[test]
    fn every_declared_cause_of_a_family_g_row_wakes_it_once() {
        let w = planted();
        for row in TASKS {
            // A tier's files cost a probe-input walk; resolved once per row, not once per cause.
            let wake = crate::wake(row, &w.s);
            let causes: Vec<(String, u8)> = wake
                .reads
                .iter()
                .map(|p| (format!("{p}x"), 0))
                .chain(wake.files.iter().map(|f| (f.display().to_string(), 1)))
                .chain(wake.units.iter().map(|u| (u.clone(), 2)))
                .collect();
            assert!(!causes.is_empty(), "{} declares no cause at all", row.name);
            for (cause, kind) in causes {
                let mut r = booted(row, (row.build)(&w.s).with_wake(wake.clone()), |_| {
                    Ok(String::new())
                });
                r.advance(600_000).unwrap();
                let before = asked(&r, row.effects[0]);
                match kind {
                    0 => r
                        .deliver(
                            runtime::event::STORE_STREAM,
                            runtime::event::StoreChanged {
                                rev: 5,
                                keys: vec![cause.clone()],
                                reload: false,
                                ..Default::default()
                            }
                            .kind(),
                        )
                        .unwrap(),
                    1 => r.deliver_files(&[&cause]).unwrap(),
                    _ => r
                        .deliver(runtime::sources::UNITS_STREAM, ended(&cause))
                        .unwrap(),
                }
                r.advance((row.cadence_ms)(&w.s) * 2).unwrap();
                let looks = if row.name == mail_wake::NAME { 2 } else { 1 };
                assert_eq!(
                    asked(&r, row.effects[0]) - before,
                    looks,
                    "{}: {cause} must wake the row exactly once",
                    row.name
                );
            }
        }
    }

    #[test_id(tha0vlu)]
    #[test]
    fn a_tier_hears_the_topic_of_each_stop_file_its_probes_read() {
        use cockpit_collect::probes::inputs::watched_paths;
        let w = planted();
        let published = crate::tasks::published_files(&w.s);
        let (mut worlds, mut stops) = (0, 0);
        for (name, probes) in [
            (cockpit_tier_5s::NAME, cockpit_tier_5s::PROBES),
            (cockpit_tier_60s::NAME, cockpit_tier_60s::PROBES),
            (cockpit_tier_600s::NAME, cockpit_tier_600s::PROBES),
        ] {
            let names: Vec<&str> = probes
                .iter()
                .map(|(n, _)| cockpit::registry_name(n))
                .collect();
            let library: Vec<&str> = names
                .iter()
                .copied()
                .filter(|n| !cockpit::view::is_view_probe(n))
                .collect();
            let mut read = watched_paths(&library);
            if names.contains(&cockpit::view::FAST) {
                read.extend(cockpit::view::fast_paths(&w.s));
            }
            for file in read.iter().filter(|p| published.contains(p)) {
                let leaf = file.file_name().unwrap().to_string_lossy();
                let topic = if leaf.starts_with("world.") {
                    worlds += 1;
                    spira_pub::topics::WORLD_STATE
                } else {
                    stops += 1;
                    spira_pub::topics::STOPS
                };
                assert!(
                    row(name).topics.contains(&topic),
                    "{name} reads {leaf} and does not hear {topic}"
                );
            }
        }
        assert!(worlds > 0 && stops > 0, "positive control");
    }

    #[test_id(tcgr49e)]
    #[test]
    fn each_tiers_files_are_what_its_probes_key_on() {
        use cockpit_collect::probes::inputs::watched_paths;
        let w = planted();
        let tiers: [(&str, &[(&str, u64)]); 3] = [
            (cockpit_tier_5s::NAME, cockpit_tier_5s::PROBES),
            (cockpit_tier_60s::NAME, cockpit_tier_60s::PROBES),
            (cockpit_tier_600s::NAME, cockpit_tier_600s::PROBES),
        ];
        for (name, probes) in tiers {
            let library: Vec<&str> = probes
                .iter()
                .map(|(n, _)| cockpit::registry_name(n))
                .filter(|n| !cockpit::view::is_view_probe(n))
                .collect();
            let mut want = watched_paths(&library);
            if probes
                .iter()
                .any(|(n, _)| cockpit::registry_name(n) == cockpit::view::FAST)
            {
                want.extend(cockpit::view::fast_paths(&w.s));
            }
            let published = crate::tasks::published_files(&w.s);
            want.retain(|p| !published.contains(p));
            want.sort();
            want.dedup();
            let got = (row(name).files)(&w.s);
            assert_eq!(got, want, "{name}");
            assert!(
                !got.is_empty(),
                "{name}: positive control, a tier keys on files"
            );
        }
        let run = &w.run;
        let declared = |name: &str, file: PathBuf| {
            assert!(
                (row(name).files)(&w.s).contains(&file),
                "{name} does not declare {} in {:?}",
                file.display(),
                (row(name).files)(&w.s)
            )
        };
        declared(cockpit_tier_60s::NAME, run.join("strands.json"));
        declared(cockpit_tier_600s::NAME, run.join("reap.log"));
        declared(cockpit_tier_600s::NAME, run.join("gate-worker"));
    }

    fn fragment(name: &str, at: u64, kv: &[(&str, &str)]) -> (String, cockpit::Fragment) {
        (
            name.to_string(),
            cockpit::Fragment {
                status: cockpit::FragmentState::Ok,
                at,
                killed: false,
                kv: kv
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect(),
            },
        )
    }

    #[test_id(tsr7zc3)]
    #[test]
    fn a_tier_reads_again_when_its_earliest_answer_stops_standing_and_at_once_for_a_live_or_missing_one(
    ) {
        use cockpit_collect::probes::inputs::{MAX_HOLD_SECS, UNSURE_HOLD_SECS};
        let ms = |secs: i64| Some(secs as u64 * 1000);
        let frags =
            |items: Vec<(String, cockpit::Fragment)>| items.into_iter().collect::<BTreeMap<_, _>>();
        let quiet = frags(vec![
            fragment("cockpit.now", 1_000, &[("SP_DWARF_N", "0")]),
            fragment("cockpit.inflight", 1_000, &[("SP_INFLIGHT", "x")]),
        ]);
        assert_eq!(
            cockpit::read_again_in_ms(&quiet, 1_100, 0, 15),
            ms(UNSURE_HOLD_SECS - 100),
            "`now` is held for its unsure window, the earliest of the two"
        );
        let rate = frags(vec![
            fragment("cockpit.ratelim", 1_000, &[("SP_RATELIM_7D_MIN", "1500")]),
            fragment("cockpit.hel", 1_000, &[]),
        ]);
        assert_eq!(
            cockpit::read_again_in_ms(&rate, 1_000, 0, 15),
            ms(500),
            "a rate-limit window empties at its reset"
        );
        let held = frags(vec![fragment("cockpit.well", 1_000, &[])]);
        assert_eq!(
            cockpit::read_again_in_ms(&held, 1_000, 0, 15),
            ms(MAX_HOLD_SECS)
        );
        let live = frags(vec![fragment("cockpit.now", 1_000, &[("SP_DWARF_N", "2")])]);
        assert_eq!(
            cockpit::read_again_in_ms(&live, 1_005, 0, 15),
            ms(10),
            "a live answer stands for its tier's cadence"
        );
        assert_eq!(cockpit::read_again_in_ms(&live, 1_020, 0, 15), Some(0));
        let mut failed = quiet.clone();
        failed.get_mut("cockpit.inflight").unwrap().status = cockpit::FragmentState::Error;
        assert_eq!(
            cockpit::read_again_in_ms(&failed, 1_100, 0, 15),
            Some(0),
            "an answer that failed is asked for again"
        );
        assert_eq!(
            cockpit::read_again_in_ms(&quiet, 1_100, 1_130, 15),
            ms(30),
            "the settle after a started dwarf ends before any hold"
        );
        assert_eq!(
            cockpit::read_again_in_ms(&quiet, 1_200, 1_130, 15),
            ms(UNSURE_HOLD_SECS - 200),
            "a settle that has ended counts for nothing"
        );
        assert_eq!(
            cockpit::read_again_in_ms(&BTreeMap::new(), 1_000, 0, 15),
            None
        );
    }

    /// An answer for each tier's observe that holds one answer to be read again `after_ms` on.
    fn standing_for(
        after_ms: u64,
    ) -> impl Fn(&str) -> Result<String, String> + Clone + Send + Sync + 'static {
        move |_| {
            let snap = cockpit::Snapshot {
                supervised: true,
                unpublished: false,
                fragments: BTreeMap::new(),
                read_again_in_ms: Some(after_ms),
            };
            Ok(serde_json::to_string(&snap).unwrap())
        }
    }

    #[test_id(tm74pvu)]
    #[test]
    fn each_cockpit_tier_runs_again_when_its_answer_stops_standing_and_not_before() {
        let w = planted();
        let after_ms = 1_234_000;
        for name in [
            cockpit_tier_5s::NAME,
            cockpit_tier_60s::NAME,
            cockpit_tier_600s::NAME,
        ] {
            let row = row(name);
            let observe = format!("{name}.observe");
            let mut r = rig_with(row, &w.s, standing_for(after_ms));
            assert_eq!(asked(&r, &observe), 1, "{name}: the boot look");
            r.advance(after_ms - 1).unwrap();
            assert_eq!(
                asked(&r, &observe),
                1,
                "{name}: not before its answer stops standing"
            );
            r.advance(1).unwrap();
            assert_eq!(asked(&r, &observe), 2, "{name}: when it does");
            r.advance(after_ms - 1).unwrap();
            assert_eq!(
                asked(&r, &observe),
                2,
                "{name}: and again one answer later, not earlier"
            );
            r.advance(1).unwrap();
            assert_eq!(asked(&r, &observe), 3, "{name}: one answer later");
        }
    }

    fn observation_with_idle(idle_secs: i64) -> String {
        let obs = cockpit_ensure::Observation {
            conf: cockpit_ensure::Conf {
                idle_secs,
                ..Default::default()
            },
            ..Default::default()
        };
        serde_json::to_string(&obs).unwrap()
    }

    #[test_id(tj4hv83)]
    #[test]
    fn cockpit_ensure_looks_first_at_boot_plus_its_delay_and_not_before() {
        let w = planted();
        let r = row(cockpit_ensure::NAME);
        let mut rig = rig_with(r, &w.s, |_| Ok(observation_with_idle(0)));
        assert_eq!(asked(&rig, cockpit_ensure::OBSERVE), 0, "nothing at boot");
        rig.advance(cockpit_ensure::BOOT_DELAY_MS - 1).unwrap();
        assert_eq!(asked(&rig, cockpit_ensure::OBSERVE), 0);
        rig.advance(1).unwrap();
        assert_eq!(asked(&rig, cockpit_ensure::OBSERVE), 1);
        rig.advance(3_600_000).unwrap();
        assert_eq!(
            (
                asked(&rig, cockpit_ensure::OBSERVE),
                asked(&rig, runtime::units::UNIT_START_INSTALLED)
            ),
            (1, 1),
            "an hour with nothing moved asks for nothing more"
        );
    }

    #[test_id(t8dw2fj)]
    #[test]
    fn cockpit_ensure_detaches_an_idle_client_when_its_last_start_turns_the_limit_old_and_not_before(
    ) {
        let w = planted();
        let r = row(cockpit_ensure::NAME);
        let idle_secs = 7_200;
        let mut rig = rig_with(r, &w.s, move |_| Ok(observation_with_idle(idle_secs)));
        rig.advance(cockpit_ensure::BOOT_DELAY_MS).unwrap();
        assert_eq!(
            asked(&rig, runtime::units::UNIT_START_INSTALLED),
            1,
            "the first look starts the unit"
        );
        let started = rig.now();
        rig.advance(idle_secs as u64 * 1000 - 1).unwrap();
        assert_eq!(
            (
                asked(&rig, cockpit_ensure::OBSERVE),
                asked(&rig, runtime::units::UNIT_START_INSTALLED)
            ),
            (1, 1),
            "nothing before the limit"
        );
        rig.advance(1).unwrap();
        assert_eq!(rig.now(), started + idle_secs as u64 * 1000);
        assert_eq!(
            (
                asked(&rig, cockpit_ensure::OBSERVE),
                asked(&rig, runtime::units::UNIT_START_INSTALLED)
            ),
            (2, 2),
            "the limit starts it again"
        );
    }

    #[test_id(tku3p2s)]
    #[test]
    fn cockpit_ensure_declares_its_unit_the_down_marker_the_hook_stamp_and_the_release_bin() {
        let w = planted();
        let conf = cockpit_ops::layout::Conf::from_env().unwrap();
        let files = (row(cockpit_ensure::NAME).files)(&w.s);
        for want in [
            conf.down_marker(),
            std::path::Path::new(&conf.spira_release).join("bin"),
            spira_config::cockpit_hooks::stamp(&conf.run),
            spira_config::cockpit_hooks::socket_dir(),
        ] {
            assert!(
                files.contains(&want),
                "{} is not declared in {files:?}",
                want.display()
            );
        }
        assert_eq!(
            (row(cockpit_ensure::NAME).units)(&w.s),
            [cockpit_ensure::UNIT]
        );
    }

    fn concierge_answer(
        reading: spira_sub::protocol::ReadingState,
    ) -> impl Fn(&str) -> Result<String, String> + Clone + Send + Sync + 'static {
        move |input| {
            let look: concierge_ensure::Look =
                serde_json::from_str(input).map_err(|e| e.to_string())?;
            let holder = Some(concierge_ensure::Holder {
                invocation: "aaa".into(),
            });
            let obs = concierge_ensure::Observation {
                holder,
                ..concierge_ensure::observe_at(&look)
            };
            let reading = spira_sub::protocol::Reading {
                state: reading,
                since_ms: 1,
                last_ack_ms: Some(5),
                unacked: 1,
            };
            Ok(serde_json::to_string(&concierge_ensure::Snapshot {
                obs,
                unit_result: Some("success".into()),
                reading: Some(reading),
                run_down: false,
            })
            .unwrap())
        }
    }

    #[test_id(tzp6h1q)]
    #[test]
    fn concierge_ensure_looks_first_at_boot_plus_its_first_tick_and_not_before() {
        let w = planted();
        let mut rig = rig_with(
            row(concierge_ensure::NAME),
            &w.s,
            concierge_answer(spira_sub::protocol::ReadingState::Reading),
        );
        rig.advance(concierge_ensure::FIRST_TICK_MS - 1).unwrap();
        assert_eq!(asked(&rig, concierge_ensure::OBSERVE), 0);
        rig.advance(1).unwrap();
        assert_eq!(asked(&rig, concierge_ensure::OBSERVE), 1);
        rig.advance(3_600_000).unwrap();
        assert_eq!(
            asked(&rig, concierge_ensure::OBSERVE),
            1,
            "a session that reads is not asked about again"
        );
    }

    #[test_id(tv5n8ax)]
    #[test]
    fn concierge_ensure_looks_again_a_cadence_after_a_look_that_finds_the_session_unconfirmed_and_stops_when_it_reads(
    ) {
        use spira_sub::protocol::ReadingState;
        let w = planted();
        let state = Arc::new(std::sync::Mutex::new(ReadingState::Unconfirmed));
        let seen = state.clone();
        let mut rig = rig_with(row(concierge_ensure::NAME), &w.s, move |input| {
            concierge_answer(*seen.lock().unwrap())(input)
        });
        rig.advance(concierge_ensure::FIRST_TICK_MS).unwrap();
        assert_eq!(asked(&rig, concierge_ensure::OBSERVE), 1);
        rig.advance(concierge_ensure::CADENCE_MS - 1).unwrap();
        assert_eq!(
            asked(&rig, concierge_ensure::OBSERVE),
            1,
            "not before the cadence"
        );
        rig.advance(1).unwrap();
        assert_eq!(asked(&rig, concierge_ensure::OBSERVE), 2);
        *state.lock().unwrap() = ReadingState::Reading;
        rig.advance(concierge_ensure::CADENCE_MS).unwrap();
        assert_eq!(
            asked(&rig, concierge_ensure::OBSERVE),
            3,
            "the look that finds it reading is the last"
        );
        rig.advance(3_600_000).unwrap();
        assert_eq!(asked(&rig, concierge_ensure::OBSERVE), 3);
    }

    #[test_id(tfx0d5r)]
    #[test]
    fn concierge_ensure_declares_the_session_record_the_client_settings_the_releases_and_its_unit()
    {
        let w = planted();
        let config = concierge_ensure::Config::pinned().unwrap();
        let files = (row(concierge_ensure::NAME).files)(&w.s);
        assert_eq!(
            files,
            [
                config.run.join("concierge-session"),
                config.run.join(concierge_ensure::CLAUDE_EXITED),
                config.settings.clone(),
                config.releases.clone()
            ]
        );
        assert!((row(concierge_ensure::NAME).units)(&w.s)
            .contains(&concierge_ensure::SERVICE.to_string()));
    }

    #[test_id(tr2k4hn)]
    #[test]
    fn mail_wake_sweeps_once_at_boot_and_never_again_because_time_passed() {
        let w = planted();
        let mut rig = rig_with(row(mail_wake::NAME), &w.s, |_| {
            Ok(serde_json::to_string(&mail_wake::Unread::default()).unwrap())
        });
        assert_eq!(
            asked(&rig, mail_wake::OBSERVE),
            2,
            "one look at each registered mailbox at boot"
        );
        rig.advance(3_600_000).unwrap();
        assert_eq!(asked(&rig, mail_wake::OBSERVE), 2);
    }

    #[test_id(tpd9b6w)]
    #[test]
    fn a_change_in_a_registered_mailbox_looks_at_the_mailboxes_and_one_in_another_is_not_heard() {
        let w = planted();
        let mut rig = rig_with(row(mail_wake::NAME), &w.s, |_| {
            Ok(serde_json::to_string(&mail_wake::Unread::default()).unwrap())
        });
        rig.advance(600_000).unwrap();
        let before = asked(&rig, mail_wake::OBSERVE);
        rig.deliver_files(&[w.s.world.mail.join("stranger/new").to_str().unwrap()])
            .unwrap();
        rig.advance(600_000).unwrap();
        assert_eq!(
            asked(&rig, mail_wake::OBSERVE),
            before,
            "a mailbox with no reader is not a cause"
        );
        rig.deliver_files(&[w.s.world.mail.join("ops/new").to_str().unwrap()])
            .unwrap();
        rig.advance(600_000).unwrap();
        assert_eq!(asked(&rig, mail_wake::OBSERVE), before + 2);
    }
}
