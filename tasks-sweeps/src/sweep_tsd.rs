//! # sweep.tsd — contract
//!
//! Family C of the scheduler consolidation, ported. The sections below are the contract page `wiki/projects/spira/designs/tasks/sweep-tsd.md`.
//!
//! ## Tick
//!
//! - **Calendar:** `OnCalendar=*-*-* 04:20:00`, `AccuracySec=5min`, `Persistent=true`, no
//!   `RandomizedDelaySec` (unit file). Under S8, `next_after(now)` on the `runtime::calendar`
//!   parser.
//! - **Catch-up:** an overdue tick fires **once** (systemd `Persistent=true` semantics today).
//!   `last_fired` is carried in an emitted `sweep.tsd.state` event, since `Command::Timer` is
//!   memory-only (`runtime/src/event.rs:290-300`); at boot, `next_after(last_fired) <= now` fires
//!   one tick immediately.
//! - **Wakes:** none. **Single-flight:** a tick with a prune in flight re-arms and does nothing.
//! - **Guard:** none. The unit has no `ExecStartPre=world guard`; retention runs while the world
//!   is halted. Kept.
//!
//! ## Observe
//!
//! `sweep.tsd.observe` (probe, deadline 10 s) returns:
//!
//! ```text
//! Snapshot { families: Vec<(family, bytes)>, default_days: u32, overrides: BTreeMap<String,u32> }
//! ```
//!
//! - `families`: every `<family>.jsonl` under `$SPIRA_RUN/tsd/` that passes `tsd::valid_family`
//!   (`tsd/src/prune.rs`, `families`). The tsd directory
//!   **is** the store for this data; the reading component is `tsd::prune`, so this is not a
//!   re-derivation.
//! - `default_days` / `overrides`: pinned config, not read per tick (S10).
//! - No lifecycle-store reads. The unit forks nothing today.
//!
//! ## Decide
//!
//! `decide(carry, snap) -> Vec<(family, keep_days)>`: for each family,
//! `tsd::prune::keep_days(family, default, overrides)` (`tsd/src/prune.rs:57-59`), which floors the
//! bound at `READER_WINDOW_DAYS` (`tsd/src/prune.rs:20-29`; unknown family floors at 1 day,
//! `:37-39`). Pure already. Carry: `{ last_fired, in_flight }`.
//! **Fixtures:** the existing `keep_days`/`parse_overrides` tests in `tsd/src/prune.rs`, plus a
//! snapshot with a family below its floor and a malformed override (refused at config load,
//! `tsd/src/prune.rs:43-54`).
//!
//! ## Act
//!
//! | Effect | Class | Deadline | Idempotency key | Refuses |
//! |---|---|---|---|---|
//! | `sweep.tsd.prune` (one per family) | host | 300 s per family (unit total today 1800 s) | `sweep.tsd/<family>/<cutoff-epoch>` | a family file replaced while pruning (`tsd/src/prune.rs:118-120`, "left for the next pass"); an empty `SPIRA_RUN` |
//!
//! The runner is `tsd::prune::prune_file(path, cutoff)` (`tsd/src/prune.rs:76-135`): stream into
//! `<file>.prune.tmp`, take the appenders' `flock`, copy the tail, rename. Rewrites nothing when no
//! row is old enough (`:109-111`). A row whose `ts` is unreadable is kept (`:100`).
//!
//! **Resource shaping.** The unit runs at `CPUQuota=20%`, `Nice=10`, `IOSchedulingClass=idle`.
//! In-process, the effector thread sets its own nice and `ioprio_set(IOPRIO_CLASS_IDLE)` per TID
//! before the loop; `CPUQuota` cannot be kept per thread (unverified that the host pool permits
//! per-thread priority).
//!
//! ## Silence
//!
//! An idle tick (no family with rows past its cutoff) emits the probe and N `prune` effects whose
//! outcome is `kept k, dropped 0`. To stay silent, the per-family prune is **not** journaled as an
//! effect when `dropped == 0`: the observe returns each family's oldest `ts`, and `decide` emits a
//! `prune` only for a family whose oldest row is older than its cutoff. Idle = nothing journaled.
//! This needs `Snapshot.families` to carry `oldest_ts` (read the first line; files are append-ordered
//! — unverified that every family is strictly time-ordered).
//!
//! ## Replaces
//!
//! - Unit `spira-tsd-prune-prod.service` / `.timer`; output `run/tsd-prune.log`
//!   (`StandardOutput=append:`).
//! - Children: none.
//! - Config keys pinned: `SPIRA_RUN`, `SPIRA_TSD_KEEP_DAYS` (default 30),
//!   `SPIRA_TSD_KEEP_DAYS_BY_FAMILY` (default empty); listed in `spira-config/src/resolve.rs:489-490`.
//!
//! ## Reverse
//!
//! Release rollback restores the unit and timer. Per task: `Observe` mode (S4) journals each
//! `sweep.tsd.prune` as `effect.shadowed` and deletes nothing; a missed day costs one day of extra
//! retention.
//!

use std::collections::BTreeMap;

use runtime::event::EventKindTag;
use serde::{Deserialize, Serialize};

use task_kernel::kit::{Act, Cadence, Cfg, Decision, Input, Spec};

pub const NAME: &str = "sweep.tsd";
pub const STREAM: &str = "task.sweep.tsd";
pub const TICK: EventKindTag = "sweep.tsd.tick";
pub const STATE: EventKindTag = "sweep.tsd.state";

pub const OBSERVE: &str = "sweep.tsd.observe";
pub const PRUNE: &str = "sweep.tsd.prune";
pub const EFFECTS: &[&str] = &[OBSERVE, PRUNE];

/// `OnCalendar=*-*-* 04:20:00`, no jitter.
pub const CADENCE_KEY: &str = "SPIRA_RUNTIME_SWEEP_TSD_CALENDAR";
pub const KEEP_DAYS_KEY: &str = "SPIRA_TSD_KEEP_DAYS";
pub const BY_FAMILY_KEY: &str = "SPIRA_TSD_KEEP_DAYS_BY_FAMILY";
pub const KEYS: &[&str] = &[CADENCE_KEY, "SPIRA_RUN", KEEP_DAYS_KEY, BY_FAMILY_KEY];

pub const SPEC: Spec = Spec {
    name: NAME,
    stream: STREAM,
    tick: TICK,
    state: STATE,
    probe: OBSERVE,
    probe_deadline_ms: 10_000,
    cadence_key: CADENCE_KEY,
    calendar: true,
    effects: EFFECTS,
    keys: KEYS,
    probe_input_key: None,
    jitter_key: None,
};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Family {
    pub family: String,
    pub bytes: u64,
    /// The first row's `ts` (epoch ms): files are append-ordered.
    pub oldest_ts: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Snapshot {
    pub families: Vec<Family>,
    pub default_days: u32,
    pub overrides: BTreeMap<String, u32>,
}

/// T3.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    #[default]
    Idle,
    Pruning,
}

/// `state × event → state`. A `prune` outcome while `idle` is refused naming `idle`.
pub const TRANSITIONS: &[(Phase, &str, Phase)] = &[
    (Phase::Idle, "observed:old", Phase::Pruning),
    (Phase::Idle, "observed:idle", Phase::Idle),
    (Phase::Pruning, "prune:outcome", Phase::Pruning),
    (Phase::Pruning, "done", Phase::Idle),
];

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub phase: Phase,
    pub last_fired: Option<u64>,
    /// Families with a prune in flight.
    pub in_flight: Vec<String>,
}

pub struct SweepTsd {
    pub cadence: Cadence,
    pub cfg: Cfg,
}

/// One family's prune, as the `sweep.tsd.prune` effect's input.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Prune {
    pub family: String,
    pub keep_days: u32,
    /// Rows stamped before this (epoch seconds) are dropped.
    pub cutoff: u64,
}

const DAY_SECS: u64 = 86_400;

fn phase_name(p: Phase) -> &'static str {
    match p {
        Phase::Idle => "idle",
        Phase::Pruning => "pruning",
    }
}

/// `tsd::prune::keep_days` per family; a prune only for a family whose oldest row is past it.
pub fn decide(cfg: &Cfg, carry: &Carry, input: &Input<Snapshot>, now_ms: u64) -> Decision<Carry> {
    match input {
        Input::Fire => Ok((carry.clone(), vec![])),
        // Single-flight: a pass with a prune in flight does nothing.
        Input::Observed(_) if carry.phase == Phase::Pruning => Ok((carry.clone(), vec![])),
        Input::Observed(snap) => {
            let now = now_ms / 1000;
            let mut acts = vec![];
            let mut in_flight = vec![];
            for f in &snap.families {
                let days = tsd::prune::keep_days(&f.family, snap.default_days, &snap.overrides);
                let cutoff = now.saturating_sub(u64::from(days) * DAY_SECS);
                if f.oldest_ts.is_some_and(|ts| ts / 1000 < cutoff) {
                    let p = Prune {
                        family: f.family.clone(),
                        keep_days: days,
                        cutoff,
                    };
                    acts.push(Act {
                        name: PRUNE.into(),
                        key: format!("sweep.tsd/{}/{}", p.family, p.cutoff),
                        input: serde_json::to_string(&p).map_err(|e| e.to_string())?,
                        deadline_ms: 300_000,
                        probe: false,
                    });
                    in_flight.push(f.family.clone());
                }
            }
            if acts.is_empty() {
                return Ok((carry.clone(), vec![]));
            }
            Ok((
                Carry {
                    phase: Phase::Pruning,
                    last_fired: Some(now_ms),
                    in_flight,
                },
                acts,
            ))
        }
        Input::Outcome { effect, body, .. } if effect == PRUNE && carry.phase == Phase::Pruning => {
            let mut next = carry.clone();
            let named = body
                .split_once(':')
                .map(|(f, _)| f.trim().to_string())
                .filter(|f| next.in_flight.contains(f));
            match named {
                Some(f) => next.in_flight.retain(|x| *x != f),
                None if !next.in_flight.is_empty() => {
                    next.in_flight.remove(0);
                }
                None => {}
            }
            if next.in_flight.is_empty() {
                next.phase = Phase::Idle;
            }
            Ok((next, vec![]))
        }
        Input::Outcome { effect, .. } => Err(format!(
            "{NAME}: in state {} an outcome of {effect} is not expected",
            phase_name(carry.phase)
        )),
        Input::Lost(lost) => lost.as_failure(decide, cfg, carry, now_ms),
        Input::Ran(r) => Err(format!(
            "{NAME}: in state {} no unit is expected, got {:?}",
            phase_name(carry.phase),
            r.handle
        )),
    }
}

/// The directory of family files the observe reads.
pub fn files(s: &impl task_kernel::Settings) -> Vec<std::path::PathBuf> {
    vec![s.run_dir().join("tsd")]
}

/// The first moment a family's oldest row is past its retention: a second after `oldest_ts + keep_days`, the bound `decide` prunes strictly past.
pub fn due(snap: &Snapshot, now_ms: u64) -> Option<u64> {
    snap.families
        .iter()
        .filter_map(|f| {
            Some(
                f.oldest_ts?
                    + u64::from(tsd::prune::keep_days(
                        &f.family,
                        snap.default_days,
                        &snap.overrides,
                    )) * DAY_SECS
                        * 1000
                    + 1000,
            )
        })
        .filter(|at| *at > now_ms)
        .min()
}

/// The runner of [`OBSERVE`]: every family under `<run>/tsd/` with its oldest row, and the
/// retention bounds from the pinned config.
pub fn observe(
    run: &std::path::Path,
    default_days: &str,
    by_family: &str,
) -> Result<String, String> {
    if run.as_os_str().is_empty() {
        return Err("SPIRA_RUN is empty — refusing".into());
    }
    let default_days: u32 = default_days
        .trim()
        .parse()
        .map_err(|_| format!("{KEEP_DAYS_KEY} must be a whole number, got {default_days:?}"))?;
    let overrides =
        tsd::prune::parse_overrides(by_family).map_err(|e| format!("{BY_FAMILY_KEY}: {e}"))?;
    let families = tsd::prune::families(run)
        .into_iter()
        .map(|(family, bytes)| Family {
            oldest_ts: tsd::prune::oldest_ts(&tsd::family_path(run, &family)).map(|t| t * 1000),
            family,
            bytes,
        })
        .collect();
    serde_json::to_string(&Snapshot {
        families,
        default_days,
        overrides,
    })
    .map_err(|e| e.to_string())
}

/// The runner of [`PRUNE`]: `tsd::prune::prune_file` on one family's file.
pub fn prune(run: &std::path::Path, input: &str) -> Result<String, String> {
    if run.as_os_str().is_empty() {
        return Err("SPIRA_RUN is empty — refusing".into());
    }
    let p: Prune = serde_json::from_str(input).map_err(|e| e.to_string())?;
    if !tsd::valid_family(&p.family) {
        return Err(format!("{:?} is not a family name — refusing", p.family));
    }
    let done = tsd::prune::prune_file(&tsd::family_path(run, &p.family), p.cutoff)?;
    Ok(format!(
        "{}: kept {}, dropped {}",
        p.family, done.kept, done.dropped
    ))
}

const ROW_PARTS: &[runtime::rows::Part] = &[
    runtime::rows::Part::Field("phase"),
    runtime::rows::Part::Field("last_fired"),
    runtime::rows::Part::Field("in_flight"),
];

task_kernel::hosted!(
    SweepTsd,
    catch_up = task_kernel::kit::catch_up_always,
    extra = {
        fn due_after(_cfg: &Cfg, _carry: &Carry, snapshot: &Snapshot, now_ms: u64) -> Option<u64> {
            due(snapshot, now_ms)
        }
    }
);

// ---- the task's row ----

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: crate::Host> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::None,
        plane: runtime::Plane::Work,
        signal: &[],
        boot: SweepTsd::boot,
        cadence_ms: task_kernel::kit::cadence_ms::<SweepTsd, S>,
        files,
        units: |_| vec![],
        forge: &[],
        topics: &[],
        period: None,
        effects: EFFECTS,
        runners: &[
            (OBSERVE, |e, _, _| {
                observe(
                    e.run_dir(),
                    &crate::pinned(KEEP_DAYS_KEY)?,
                    &crate::pinned(BY_FAMILY_KEY)?,
                )
            }),
            (PRUNE, |e, _, s| prune(e.run_dir(), &s.input)),
        ],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: task_kernel::kit::build::<SweepTsd, S>,
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    ("sweep.tsd.observe", runtime::pools::EffectClass::Host),
    ("sweep.tsd.prune", runtime::pools::EffectClass::Host),
];

#[cfg(test)]
mod tests {
    use super::*;

    const DAY_MS: u64 = DAY_SECS * 1000;
    const NOW: u64 = 100 * DAY_MS;

    fn family(name: &str, age_days: Option<u64>) -> Family {
        Family {
            family: name.into(),
            bytes: 1,
            oldest_ts: age_days.map(|d| NOW - d * DAY_MS),
        }
    }

    fn snap(families: Vec<Family>) -> Snapshot {
        Snapshot {
            families,
            default_days: 3,
            overrides: BTreeMap::new(),
        }
    }

    fn observed(carry: &Carry, s: Snapshot) -> (Carry, Vec<Act>) {
        decide(&Cfg::new(), carry, &Input::Observed(s), NOW).unwrap()
    }

    fn pruning(in_flight: &[&str]) -> Carry {
        Carry {
            phase: Phase::Pruning,
            last_fired: Some(1),
            in_flight: in_flight.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn answered(carry: &Carry, body: &str) -> Carry {
        let input = Input::Outcome {
            effect: PRUNE.into(),
            ok: true,
            body: body.into(),
        };
        decide(&Cfg::new(), carry, &input, NOW).unwrap().0
    }

    #[test_id(txrfy6s)]
    #[test]
    fn a_family_with_rows_past_its_retention_is_pruned_to_the_cutoff_and_a_younger_one_is_not() {
        let (c, acts) = observed(
            &Carry::default(),
            snap(vec![
                family("zz-old", Some(4)),
                family("zz-young", Some(2)),
                family("zz-empty", None),
            ]),
        );
        assert_eq!(acts.len(), 1);
        let a = &acts[0];
        let cutoff = NOW / 1000 - 3 * DAY_SECS;
        assert_eq!(a.key, format!("sweep.tsd/zz-old/{cutoff}"));
        assert_eq!(
            (a.name.as_str(), a.deadline_ms, a.probe),
            (PRUNE, 300_000, false)
        );
        let p: Prune = serde_json::from_str(&a.input).unwrap();
        assert_eq!(
            (p.family.as_str(), p.keep_days, p.cutoff),
            ("zz-old", 3, cutoff)
        );
        assert_eq!(c, pruning(&["zz-old"]).with_fired(NOW));
    }

    impl Carry {
        fn with_fired(mut self, at: u64) -> Carry {
            self.last_fired = Some(at);
            self
        }
    }

    #[test_id(tyjchfq)]
    #[test]
    fn a_family_a_reader_needs_is_kept_past_a_shorter_configured_retention() {
        let (_, acts) = observed(&Carry::default(), snap(vec![family("cert-pass", Some(20))]));
        assert!(acts.is_empty());
        let (_, acts) = observed(&Carry::default(), snap(vec![family("cert-pass", Some(31))]));
        assert_eq!(acts.len(), 1);
    }

    #[test_id(tptu830)]
    #[test]
    fn a_per_family_override_moves_the_cutoff() {
        let mut s = snap(vec![family("zz", Some(5))]);
        s.overrides.insert("zz".into(), 10);
        assert!(observed(&Carry::default(), s).1.is_empty());
    }

    #[test_id(tlmyra9)]
    #[test]
    fn an_idle_pass_leaves_the_carry_alone_so_nothing_is_journaled() {
        let carry = Carry {
            last_fired: Some(5),
            ..Carry::default()
        };
        let (c, acts) = observed(&carry, snap(vec![family("zz", Some(1))]));
        assert_eq!((c, acts.len()), (carry, 0));
    }

    #[test_id(tbdksu7)]
    #[test]
    fn an_observe_while_a_prune_is_in_flight_asks_for_nothing() {
        let busy = pruning(&["zz"]);
        let (c, acts) = observed(&busy, snap(vec![family("zz", Some(9))]));
        assert_eq!((c, acts.len()), (busy, 0));
    }

    #[test_id(tk4msh9)]
    #[test]
    fn each_answered_prune_leaves_the_flight_and_the_last_one_ends_the_pass() {
        let busy = pruning(&["a", "b"]);
        let c = answered(&busy, "b: kept 1, dropped 2");
        assert_eq!(
            (c.phase, c.in_flight.clone()),
            (Phase::Pruning, vec!["a".to_string()])
        );
        let c = answered(&c, "a: kept 0, dropped 0");
        assert_eq!(
            (c.phase, c.in_flight.len(), c.last_fired),
            (Phase::Idle, 0, Some(1))
        );
    }

    #[test_id(twtir0h)]
    #[test]
    fn an_answer_that_names_no_family_in_flight_settles_the_oldest_one() {
        let c = answered(&pruning(&["a", "b"]), "unreadable");
        assert_eq!(c.in_flight, ["b"]);
    }

    #[test_id(tia20a5)]
    #[test]
    fn a_prune_answer_while_idle_is_refused_naming_idle() {
        let input = Input::Outcome {
            effect: PRUNE.into(),
            ok: true,
            body: String::new(),
        };
        let e = decide(&Cfg::new(), &Carry::default(), &input, 0).unwrap_err();
        assert!(e.contains("idle"), "{e}");
    }

    #[test_id(tlpfa5n)]
    #[test]
    fn a_tick_changes_nothing() {
        let busy = pruning(&["a"]);
        assert_eq!(
            decide(&Cfg::new(), &busy, &Input::Fire, 0).unwrap(),
            (busy, vec![])
        );
    }

    #[test_id(thio3qp)]
    #[test]
    fn a_prune_lost_at_restart_is_settled_like_a_failed_one() {
        let lost = Act {
            name: PRUNE.into(),
            input: String::new(),
            deadline_ms: 1,
            key: "k".into(),
            probe: false,
        };
        let (c, _) = decide(&Cfg::new(), &pruning(&["a"]), &Input::Lost(lost), 0).unwrap();
        assert_eq!((c.phase, c.in_flight.len()), (Phase::Idle, 0));
    }

    #[test_id(tag5z48)]
    #[test]
    fn the_next_look_is_the_soonest_family_a_second_past_its_bound_and_never_one_already_past() {
        let s = snap(vec![family("zz-a", Some(1)), family("zz-b", Some(2))]);
        assert_eq!(due(&s, NOW), Some(NOW - 2 * DAY_MS + 3 * DAY_MS + 1_000));
        assert_eq!(due(&snap(vec![family("zz", Some(9))]), NOW), None);
    }

    #[test_id(tglb8de)]
    #[test]
    fn the_files_it_watches_follow_the_settings_run_directory() {
        let s = crate::tests::pins(&[], &[]);
        assert_eq!(files(&s), [std::path::PathBuf::from("run-here/tsd")]);
    }

    #[test_id(tqln66w)]
    #[test]
    fn a_family_is_due_a_second_past_its_retention_and_an_override_moves_it() {
        let day_ms = 86_400_000;
        let snap = |overrides: &[(&str, u32)]| Snapshot {
            families: vec![
                Family {
                    family: "a".into(),
                    bytes: 1,
                    oldest_ts: Some(1_000),
                },
                Family {
                    family: "b".into(),
                    bytes: 1,
                    oldest_ts: None,
                },
            ],
            default_days: 7,
            overrides: overrides.iter().map(|(f, d)| (f.to_string(), *d)).collect(),
        };
        assert_eq!(due(&snap(&[]), 0), Some(1_000 + 7 * day_ms + 1_000));
        assert_eq!(due(&snap(&[("a", 2)]), 0), Some(1_000 + 2 * day_ms + 1_000));
        assert_eq!(
            due(&snap(&[]), 1_000 + 7 * day_ms + 1_000),
            None,
            "a family already past its bound is not due again"
        );
    }

    #[test_id(tuflxbe)]
    #[test]
    fn an_idle_tick_asks_for_the_observe_and_nothing_else_and_journals_nothing() {
        let idle = serde_json::to_string(&Snapshot::default()).unwrap();
        task_kernel::kit::testing::t2_silent::<SweepTsd>(
            &[
                (CADENCE_KEY, "*-*-* 04:20:00"),
                (KEEP_DAYS_KEY, "30"),
                (BY_FAMILY_KEY, ""),
            ],
            &idle,
        );
    }
}
