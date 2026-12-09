//! The cockpit and Concierge tasks: `cockpit.ensure`, the cockpit tiers at 5 s, 60 s and 600 s,
//! `concierge.ensure` and `mail.wake`, with the event shapes of the `mail.arrived`, `submission`
//! and `unit.ran` sources. A host lists the rows through [`Cockpit::TASKS`], naming its own
//! settings and effects; the sources' I/O stays with the host.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

use std::marker::PhantomData;
use std::path::Path;
use std::sync::Arc;

use task_kernel::flow::{cadence, refuse};
pub use task_kernel::flow::{cadence_ms, pinned, Transition};
use task_kernel::topics::{ALL_REF_TOPICS, HEARS_WORLD};
use task_kernel::{Reads, Settings, Task};

pub mod cockpit_ensure;
pub mod cockpit_tier_5s;
pub mod cockpit_tier_600s;
pub mod cockpit_tier_60s;
pub mod concierge_ensure;
pub use task_kernel::mail_arrived;
pub use task_kernel::submission;
pub mod mail_wake;
pub use task_kernel::unit_ran;

/// What the cockpit and Concierge tasks ask of the host's effects.
pub trait Host: 'static {
    fn run_dir(&self) -> &Path;
    /// Where the cockpit ops document is kept; empty without a runtime directory.
    fn cockpit_view_dir(&self) -> &Path;
    /// The store's socket; empty when none is configured.
    fn lc_socket(&self) -> &Path;
    fn snapshot_broker(&self) -> Option<std::path::PathBuf>;
    fn units(&self) -> Option<Arc<dyn runtime::units::Units>>;
    fn vm_pool(&self) -> Option<Arc<round_vm::pool::Pool>>;
    /// One retained snapshot topic, handed to the broker when it is reachable.
    fn cockpit_send(&self, topic: &str, payload: &serde_json::Value) -> Result<(), String>;
    /// Sends the mail an [`task_kernel::alert::Alert`] describes.
    fn send_alert(&self, input: &str) -> Result<String, String>;
}

/// The class each of this group's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = {
    use runtime::pools::EffectClass::*;
    &[
        ("cockpit.ensure.observe", Host),
        ("cockpit-tier-5s.observe", Host),
        ("cockpit-tier-5s.publish", Host),
        ("cockpit-tier-600s.observe", Host),
        ("cockpit-tier-600s.publish", Host),
        ("cockpit-tier-60s.observe", Host),
        ("cockpit-tier-60s.publish", Host),
        ("concierge.ensure.alert", Host),
        ("concierge.ensure.observe", Host),
        ("mail.wake.observe", Host),
        ("mail.wake.wake", Host),
    ]
};

/// The rows for a host whose settings are `S` and whose effects are `E`.
pub struct Cockpit<S, E>(PhantomData<(S, E)>);

impl<S: Settings + 'static, E: Host> Cockpit<S, E> {
    pub const TASKS: &'static [Task<S, E>] = &[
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
            wake: task_kernel::wake::keep,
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
            cadence_ms: |s| cadence(s, cockpit_tier_5s::CADENCE_KEY),
            files: |s| cockpit::tier_files(cockpit_tier_5s::PROBES, s),
            units: |_| vec![cockpit::ANY_UNIT.to_string()],
            forge: &[],
            topics: &[
                ALL_REF_TOPICS,
                spira_pub::topics::WORLD_STATE,
                spira_pub::topics::STOPS,
            ],
            period: None,
            effects: cockpit_tier_5s::EFFECTS,
            runners: &[
                (cockpit_tier_5s::OBSERVE, cockpit::run_observe::<E>),
                (cockpit_tier_5s::PUBLISH, cockpit::run_publish::<E>),
            ],
            keys: &[cockpit_tier_5s::KEYS],
            wake: task_kernel::wake::keep,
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
            cadence_ms: |s| cadence(s, cockpit_tier_60s::CADENCE_KEY),
            files: |s| cockpit::tier_files(cockpit_tier_60s::PROBES, s),
            units: |_| vec![cockpit::ANY_UNIT.to_string()],
            forge: &[],
            topics: HEARS_WORLD,
            period: None,
            effects: cockpit_tier_60s::EFFECTS,
            runners: &[
                (cockpit_tier_60s::OBSERVE, cockpit::run_observe::<E>),
                (cockpit_tier_60s::PUBLISH, cockpit::run_publish::<E>),
            ],
            keys: &[cockpit_tier_60s::KEYS],
            wake: task_kernel::wake::keep,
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
            cadence_ms: |s| cadence(s, cockpit_tier_600s::CADENCE_KEY),
            files: |s| cockpit::tier_files(cockpit_tier_600s::PROBES, s),
            units: |_| vec![cockpit::ANY_UNIT.to_string()],
            forge: &[],
            topics: &[ALL_REF_TOPICS],
            period: None,
            effects: cockpit_tier_600s::EFFECTS,
            runners: &[
                (cockpit_tier_600s::OBSERVE, cockpit::run_observe::<E>),
                (cockpit_tier_600s::PUBLISH, cockpit::run_publish::<E>),
            ],
            keys: &[cockpit_tier_600s::KEYS],
            wake: task_kernel::wake::keep,
            build: |s| {
                refuse(
                    cockpit_tier_600s::NAME,
                    cockpit_tier_600s::CockpitTier600s::from_settings(s),
                )
                .registration()
            },
        },
        mail_wake::row(),
        concierge_ensure::row(),
    ];
}

/// What the three cockpit tiers share: the fragment lifecycle the supervisor carries per probe,
/// the snapshot shape, the decision that merges a tier's fragments into one `Kv`, the answer
/// step, and the runners each tier's observe, publish and slots sample run on.
pub mod cockpit {
    use std::collections::BTreeMap;

    use runtime::event::*;
    use serde::{Deserialize, Serialize};

    use super::{published_files, Host, Settings, Transition};
    use cockpit_ops::health::model::Snapshot as Pane;
    use task_kernel::answers::{answered_effect, carried};
    use task_kernel::flow::commands;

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
    pub fn tier_files(probes: &[(&str, u64)], s: &impl Settings) -> Vec<std::path::PathBuf> {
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
        let published = published_files(s);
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
    pub fn run_observe<E: Host>(e: &E, _: &str, s: &EffectSpec) -> Result<String, String> {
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
        let run_dir = e.run_dir();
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
            every_pass(e, &mut snap);
        }
        serde_json::to_string(&snap).map_err(|e| e.to_string())
    }

    /// `wait_ms` from `now`, or the shorter wait until `due`.
    fn no_later_than(wait_ms: Option<u64>, due: Option<i64>, now: i64) -> Option<u64> {
        let due = due.map(|at| u64::try_from(at - now).unwrap_or(0) * 1000);
        wait_ms.into_iter().chain(due).min()
    }

    /// What every pass does whether or not it publishes: the ops document, written only when it
    /// shows something new. A document that
    /// must be written again though nothing moves shortens the tier's wait to then.
    fn every_pass<E: Host>(e: &E, snap: &mut Snapshot) {
        if snap.fragments.contains_key(view::FAST_PROBE)
            && !e.cockpit_view_dir().as_os_str().is_empty()
        {
            match view::publish(e.cockpit_view_dir()) {
                Ok(due) => {
                    snap.read_again_in_ms =
                        no_later_than(snap.read_again_in_ms, due, cockpit_collect::io::now())
                }
                Err(why) => eprintln!("cockpit: the ops document was not written: {why}"),
            }
        }
        if e.run_dir().as_os_str().is_empty() {
            return;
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
    pub fn run_publish<E: Host>(e: &E, _: &str, s: &EffectSpec) -> Result<String, String> {
        if e.run_dir().as_os_str().is_empty() {
            return Err("no run dir configured".into());
        }
        if tier_of(&s.name) == super::cockpit_tier_5s::NAME
            && e.cockpit_view_dir().as_os_str().is_empty()
        {
            return Err(view::NO_RUNTIME_DIR.into());
        }
        cockpit_collect::tiers::publish(
            e.run_dir(),
            tier_of(&s.name),
            &s.input,
            &|topic, payload| e.cockpit_send(topic, payload),
        )
    }

    /// The cockpit ops document: the two groups of reads the scheduler keeps in process, written
    /// to the memory-backed runtime directory only when what they show changes.
    pub mod view {
        use crate::{Host, Settings};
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
        pub fn set_context<E: Host>(e: &E, supervised: bool) {
            cockpit_collect::probes::set_units(e.units());
            let mut ctx = CONTEXT.lock().unwrap_or_else(|p| p.into_inner());
            if ctx.as_ref().is_some_and(|c| c.run_dir != e.run_dir()) {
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
                run_dir: e.run_dir().to_path_buf(),
                broker: e.snapshot_broker(),
                lc: (!e.lc_socket().as_os_str().is_empty())
                    .then(|| LcClient::socket(e.lc_socket().to_path_buf())),
                units: e.units(),
                pool: e.vm_pool(),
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

        /// The files and directories the fast group's key stats.
        pub fn fast_paths(s: &impl Settings) -> Vec<PathBuf> {
            let mut i = Inputs::recording();
            let pool = round_vm::config::Config::load()
                .ok()
                .map(|c| round_vm::cli::pool_for(&c).state_dir);
            fast_inputs(&mut i, s.run_dir(), pool.as_deref(), 0);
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
    fn sample_slots<E: Host>(e: &E, slots: &BTreeMap<String, String>) -> Result<String, String> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        let claim = view::claim(now);
        cockpit_collect::tiers::slots_sample(
            e.run_dir(),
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
}

/// The files a host publishes under the run directory, which the cockpit tiers do not watch.
pub fn published_files(s: &impl Settings) -> Vec<std::path::PathBuf> {
    let run = s.run_dir();
    let mut files = vec![spira_world::halt_stamp_in(run)];
    files.extend(
        spira_world::sysctl::PLANES
            .iter()
            .map(|p| run.join(format!("world.halted.{}", p.name()))),
    );
    files.extend(
        [
            "world.draining",
            "world.reboot-drain",
            "capacity-pause",
            "capacity-pause.d",
            "holds",
            "scoped-stops",
            "gate-yield",
            "noverdict",
            "queue-throttled",
            "lapsed",
        ]
        .map(|f| run.join(f)),
    );
    files
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::cockpit::FragmentState::{Error, Never, Ok as Good, Stale, Timeout};
    use super::cockpit::{
        carry_fragments, decide_tier, digest, due_after, merged, probe_input, read_again_in_ms,
        registry_name, render, step, Carry, Fragment, FragmentCarry, FragmentState, Snapshot,
    };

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

    fn snap(supervised: bool, fragments: &[(&str, Fragment)]) -> Snapshot {
        Snapshot {
            supervised,
            unpublished: false,
            fragments: fragments
                .iter()
                .map(|(n, f)| (n.to_string(), f.clone()))
                .collect(),
            read_again_in_ms: None,
        }
    }

    fn kv(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test_id(t3v52ey)]
    #[test]
    fn a_snapshot_is_new_when_a_value_moves_and_not_when_only_the_pass_time_does() {
        let a = digest(&kv(&[("SP_AT", "1"), ("SP_READY", "4")]));
        assert_eq!(a, digest(&kv(&[("SP_AT", "2"), ("SP_READY", "4")])));
        assert_ne!(a, digest(&kv(&[("SP_AT", "1"), ("SP_READY", "5")])));
    }

    #[test_id(tq8huwu)]
    #[test]
    fn a_probe_moving_among_ok_and_stale_leaves_the_digest_but_a_timeout_does_not() {
        let at = |status| kv(&[("_PROBE_STATUS_p", status), ("SP_X", "1")]);
        assert_eq!(digest(&at("ok")), digest(&at("stale")));
        assert_ne!(digest(&at("ok")), digest(&at("timeout")));
    }

    #[test_id(tclj7qv)]
    #[test]
    fn a_fragment_moves_only_along_the_table_and_a_refusal_names_where_it_is() {
        assert_eq!(step(Never, "ok"), Ok(Good));
        assert_eq!(step(Good, "stale"), Ok(Stale));
        assert_eq!(step(Good, "timeout"), Ok(Timeout));
        assert_eq!(step(Error, "ok"), Ok(Good));
        assert_eq!(step(Timeout, "ok"), Ok(Good));
        assert_eq!(step(Stale, "ok"), Ok(Good));
        let refused = step(Stale, "error").expect_err("stale cannot go to error");
        assert!(
            refused.contains("Stale") && refused.contains("error"),
            "{refused}"
        );
        assert!(step(Error, "stale").is_err());
        assert!(step(Never, "stale").is_err());
    }

    #[test_id(txdx4zp)]
    #[test]
    fn a_status_word_reads_back_and_only_ok_and_stale_carry_values() {
        for s in [Never, Good, Stale, Error, Timeout] {
            assert_eq!(FragmentState::of_word(s.word()), Some(s));
        }
        assert_eq!(FragmentState::of_word("weird"), None);
        let with: Vec<_> = [Never, Good, Stale, Error, Timeout]
            .into_iter()
            .filter(|s| s.has_values())
            .collect();
        assert_eq!(with, [Good, Stale]);
    }

    #[test_id(t7k4yzt)]
    #[test]
    fn a_probe_is_named_without_its_cockpit_prefix() {
        assert_eq!(registry_name("cockpit.now"), "now");
        assert_eq!(registry_name("slots"), "slots");
    }

    #[test_id(t13bvx5)]
    #[test]
    fn the_next_run_is_due_at_the_pass_time_plus_the_answers_read_again_wait() {
        let mut s = snap(true, &[]);
        s.read_again_in_ms = Some(2_500);
        let body = serde_json::to_string(&s).expect("json");
        assert_eq!(due_after(10_000, &body), Some(12_500));
        s.read_again_in_ms = None;
        let body = serde_json::to_string(&s).expect("json");
        assert_eq!(due_after(10_000, &body), None);
        assert_eq!(due_after(10_000, "not json"), None);
    }

    #[test_id(typ66a4)]
    #[test]
    fn an_answer_with_no_fragments_is_never_read_again_and_one_with_no_values_at_once() {
        assert_eq!(read_again_in_ms(&BTreeMap::new(), 100, 0, 15), None);
        let failed = BTreeMap::from([("cockpit.now".to_string(), frag(Error, 90, &[]))]);
        assert_eq!(read_again_in_ms(&failed, 100, 0, 15), Some(0));
    }

    #[test_id(tyf8wnu)]
    #[test]
    fn a_fragment_with_no_values_reads_question_marks_and_the_first_probe_wins_a_shared_key() {
        let s = snap(
            true,
            &[
                ("cockpit.a", frag(Good, 5, &[("K", "first")])),
                ("cockpit.b", frag(Good, 5, &[("K", "second"), ("L", "x")])),
                ("cockpit.c", frag(Timeout, 5, &[("M", "lost")])),
            ],
        );
        let kv = merged(&s, &BTreeMap::new());
        let get = |k: &str| kv.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
        assert_eq!(get("K"), Some("first"));
        assert_eq!(get("L"), Some("x"));
        assert_eq!(get("M"), Some("?"));
        assert_eq!(get("_PROBE_STATUS_c"), Some("timeout"));
        assert_eq!(get("SP_PROBE_KILLED_a"), Some("0"));
        assert_eq!(
            get("_PROBE_AT_a"),
            Some("0"),
            "the time comes from the carry"
        );
    }

    #[test_id(t5qld30)]
    #[test]
    fn the_probe_time_is_the_time_the_status_moved_as_the_carry_holds_it() {
        let s = snap(true, &[("cockpit.a", frag(Good, 5, &[]))]);
        let carried = BTreeMap::from([(
            "cockpit.a".to_string(),
            FragmentCarry {
                at: 77,
                status: Good,
                killed: false,
            },
        )]);
        let kv = merged(&s, &carried);
        assert!(kv.contains(&("_PROBE_AT_a".to_string(), "77".to_string())));
    }

    #[test_id(tvcrnv8)]
    #[test]
    fn a_kv_renders_one_unquoted_line_per_key() {
        assert_eq!(render(&kv(&[("A", "1"), ("B", "x y")])), "A=1\nB=x y\n");
    }

    #[test_id(t0e1nmp)]
    #[test]
    fn a_status_carried_moves_with_its_time_and_an_idle_read_changes_nothing() {
        let carry = Carry::default();
        let first = carry_fragments(&carry, &snap(true, &[("p", frag(Good, 40, &[]))]));
        assert_eq!(
            first["p"],
            FragmentCarry {
                at: 40,
                status: Good,
                killed: false
            }
        );
        let held = Carry {
            fragments: first,
            digest: None,
        };
        let idle = carry_fragments(&held, &snap(true, &[("p", frag(Good, 99, &[]))]));
        assert_eq!(idle["p"].at, 40);
        let went = carry_fragments(&held, &snap(true, &[("p", frag(Timeout, 120, &[]))]));
        assert_eq!(went["p"].at, 120);
        assert_eq!(went["p"].status, Timeout);
    }

    #[test_id(tfj1zj6)]
    #[test]
    fn a_move_the_table_lacks_keeps_the_status_carried() {
        let held = Carry {
            fragments: BTreeMap::from([(
                "p".to_string(),
                FragmentCarry {
                    at: 10,
                    status: Stale,
                    killed: false,
                },
            )]),
            digest: None,
        };
        let next = carry_fragments(&held, &snap(true, &[("p", frag(Error, 50, &[]))]));
        assert_eq!(
            next["p"],
            FragmentCarry {
                at: 10,
                status: Stale,
                killed: false
            }
        );
    }

    #[test_id(twdigg1)]
    #[test]
    fn an_instance_that_is_not_the_supervised_one_is_refused_naming_may_write() {
        let refused =
            decide_tier(&Carry::default(), &snap(false, &[]), "t.publish").expect_err("refused");
        assert!(refused.starts_with("may_write"), "{refused}");
        assert!(refused.contains(crate::cockpit::WRITE_KEY));
    }

    #[test_id(t908my1)]
    #[test]
    fn a_changed_digest_publishes_under_a_key_naming_it_and_the_same_one_does_not() {
        let s = snap(true, &[("cockpit.a", frag(Good, 5, &[("K", "1")]))]);
        let (next, acts) = decide_tier(&Carry::default(), &s, "t.publish").expect("decided");
        assert_eq!(acts.len(), 1);
        assert_eq!(acts[0].name, "t.publish");
        let d = next.digest.clone().expect("digest");
        assert_eq!(acts[0].key, format!("t.publish/{d}"));
        assert_eq!(acts[0].deadline_ms, 1_000);
        assert!(acts[0].input.contains("K=1\n"));
        let (_, again) = decide_tier(&next, &s, "t.publish").expect("decided");
        assert!(again.is_empty());
    }

    #[test_id(tc4kwzp)]
    #[test]
    fn a_snapshot_whose_files_are_gone_is_published_though_its_digest_stands() {
        let mut s = snap(true, &[("cockpit.a", frag(Good, 5, &[("K", "1")]))]);
        let (next, _) = decide_tier(&Carry::default(), &s, "t.publish").expect("decided");
        s.unpublished = true;
        let (_, acts) = decide_tier(&next, &s, "t.publish").expect("decided");
        assert_eq!(acts.len(), 1);
    }

    #[test_id(t2lxcoe)]
    #[test]
    fn the_observe_input_names_each_probe_with_its_timeout_and_the_pinned_config() {
        let config = BTreeMap::from([("A".to_string(), "b".to_string())]);
        let v: serde_json::Value =
            serde_json::from_str(&probe_input(&[("cockpit.now", 30)], &config)).expect("json");
        assert_eq!(v["probes"][0]["name"], "cockpit.now");
        assert_eq!(v["probes"][0]["timeout_ms"], 30);
        assert_eq!(v["config"]["A"], "b");
    }
}

#[cfg(test)]
pub(crate) mod tier_testing {
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    use crate::cockpit::{Fragment, FragmentState, Snapshot};
    use runtime::event::{EventKind, Registration};
    use runtime::taskrig::TaskRig;

    pub struct Tier {
        pub reg: fn(u64, BTreeMap<String, String>) -> Registration,
        pub stream: &'static str,
        pub tick: &'static str,
        pub observe: &'static str,
        pub publish: &'static str,
        pub probes: &'static [(&'static str, u64)],
    }

    pub const EVERY_MS: u64 = 7_000;

    pub fn answer(t: &Tier, supervised: bool, value: &str) -> String {
        let fragments = t
            .probes
            .iter()
            .map(|(name, _)| {
                let kv = BTreeMap::from([("SP_X".to_string(), value.to_string())]);
                (
                    name.to_string(),
                    Fragment {
                        status: FragmentState::Ok,
                        at: 5,
                        killed: false,
                        kv,
                    },
                )
            })
            .collect();
        serde_json::to_string(&Snapshot {
            supervised,
            unpublished: false,
            fragments,
            read_again_in_ms: None,
        })
        .expect("snapshot")
    }

    pub fn rig(t: &Tier, answers: &Arc<Mutex<String>>) -> TaskRig {
        rig_publishing(t, answers, &Arc::new(Mutex::new(true)))
    }

    pub fn rig_publishing(
        t: &Tier,
        answers: &Arc<Mutex<String>>,
        publish_ok: &Arc<Mutex<bool>>,
    ) -> TaskRig {
        let config = BTreeMap::from([("PINNED".to_string(), "v".to_string())]);
        let (a, ok) = (answers.clone(), publish_ok.clone());
        let mut r = TaskRig::new(1, (t.reg)(EVERY_MS, config))
            .expect("rig")
            .double(t.observe, move |_| Ok(a.lock().expect("lock").clone()))
            .double(t.publish, move |_| {
                if *ok.lock().expect("lock") {
                    Ok(String::new())
                } else {
                    Err("broker down".into())
                }
            });
        r.tick(t.stream, EventKind::new(t.tick, "")).expect("tick");
        r
    }

    pub fn asked(r: &TaskRig, name: &str) -> usize {
        r.requested().iter().filter(|q| q.name == name).count()
    }

    pub fn tick_asks_one_observe_naming_the_probes_and_the_pinned_config(t: &Tier) {
        let a = Arc::new(Mutex::new(answer(t, true, "1")));
        let r = rig(t, &a);
        let obs: Vec<_> = r
            .requested()
            .iter()
            .filter(|q| q.name == t.observe)
            .collect();
        assert_eq!(obs.len(), 1);
        let input: serde_json::Value = serde_json::from_str(&obs[0].input).expect("json");
        let named: Vec<(String, u64)> = input["probes"]
            .as_array()
            .expect("probes")
            .iter()
            .map(|p| {
                (
                    p["name"].as_str().expect("name").to_string(),
                    p["timeout_ms"].as_u64().expect("ms"),
                )
            })
            .collect();
        let want: Vec<(String, u64)> = t
            .probes
            .iter()
            .map(|(n, ms)| (n.to_string(), *ms))
            .collect();
        assert_eq!(named, want);
        assert_eq!(input["config"]["PINNED"], "v");
    }

    pub fn a_changed_snapshot_is_published_and_an_unchanged_one_is_not(t: &Tier) {
        let a = Arc::new(Mutex::new(answer(t, true, "1")));
        let mut r = rig(t, &a);
        assert_eq!(asked(&r, t.publish), 1);
        let p = r
            .requested()
            .iter()
            .find(|q| q.name == t.publish)
            .expect("publish");
        assert!(p.input.contains("SP_X=1"), "{}", p.input);
        assert!(p.key.starts_with(&format!("{}/", t.publish)), "{}", p.key);
        r.advance(EVERY_MS).expect("advance");
        assert_eq!(asked(&r, t.observe), 2, "the cadence asks again");
        assert_eq!(
            asked(&r, t.publish),
            1,
            "an unchanged snapshot is not published again"
        );
        *a.lock().expect("lock") = answer(t, true, "2");
        r.advance(EVERY_MS).expect("advance");
        assert_eq!(asked(&r, t.publish), 2);
    }

    pub fn an_instance_that_is_not_supervised_publishes_nothing_and_says_why(t: &Tier) {
        let a = Arc::new(Mutex::new(answer(t, false, "1")));
        let r = rig(t, &a);
        assert_eq!(asked(&r, t.observe), 1);
        assert_eq!(asked(&r, t.publish), 0);
        assert!(r.wide_set("cockpit.refused"));
    }

    pub fn a_failed_publish_is_asked_again_though_the_snapshot_is_unchanged(t: &Tier) {
        let a = Arc::new(Mutex::new(answer(t, true, "1")));
        let ok = Arc::new(Mutex::new(false));
        let mut r = rig_publishing(t, &a, &ok);
        assert_eq!(asked(&r, t.publish), 1);
        *ok.lock().expect("lock") = true;
        r.advance(EVERY_MS).expect("advance");
        assert_eq!(asked(&r, t.publish), 2, "the failed digest was forgotten");
        r.advance(EVERY_MS).expect("advance");
        assert_eq!(
            asked(&r, t.publish),
            2,
            "a publish that succeeded is not repeated"
        );
    }
}
