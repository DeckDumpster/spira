//! # watch.tower — contract
//!
//! Replaces `spira-watchtower-prod` (the bare sweep), pattern P1. It gathers the pipeline's vital signs, writes the ops persona's prompt, and raises the threshold alarms.
//!
//! The sentinel's detectors (`sentinel::tower`) are not on this timer and are out of scope here.
//!
//! ## Tick
//!
//! - No period; single-flight, at most one tick per 30 min. A change under `lifecycle/` or to a file the sweep reads, or a `cockpit/snapshot` publish, wakes it, and so does each time in `next_armed`. The failed-unit list, the CPU throttle counters and disk free have no event: they are read on any woken pass, and a disk filling with nothing else moving is seen late.
//! - Today's `TimeoutStartSec` is 6 min (drop-in `50-timeout.conf`, an interim for load).
//! - `persona.ops` reads what this writes; it does not wake on it today.
//!
//! ## Observe
//!
//! `watch.tower.observe` returns `SweepData` (`watchtower/src/sweep/collect.rs:168-399`). Field sources:
//!
//! | Field | Today | Becomes |
//! |---|---|---|
//! | halt / drain | `run/world.halted`, `run/world.draining` (`collect.rs:143-166,172-173`) | file read (host) |
//! | failed units, CPU throttle | the units port: the failed-unit list; each unit's `control_group` + `cpu.stat` (`cpu_throttle.rs`) | `unit.facts` (S6) + cgroupfs |
//! | pipeline counters `SP_*` | `cockpit/snapshot` (retained) | the cockpit projection (S7b) |
//! | last landing, WORKING / SUBMITTED rows | `spira-lc list --state X` (`lc.rs:48-72`, `collect.rs:220,301`) | `LcClient` list (S7a) |
//! | gate wait / slow / silence | `run/gate.log` (`collect.rs:228-232`) | file read |
//! | yield | `strand::yield_report` over `run/gate-yield/*` and `run/gate.log` | file read, woken by `gate/+/yield/record` |
//! | no-verdict streaks | `run/noverdict/*` (`collect.rs:268-287`) | file read, woken by `gate/+/+/noverdict` |
//! | dwarves live / ready by rune | `strand::probe::dwarf_count`; `spira_claim::cli::bulk_ready_by_rune` when `run/dwarf-ledger.log` exists (`seams.rs`) | ready counts projection (S7b) |
//! | disk / mem / tmp | `df /`, `df /tmp`, `/proc/meminfo` (`collect.rs:313-314,413`) | statvfs + procfs |
//! | throttle stamp | `run/queue-throttled` (`collect.rs:318`) | file read, woken by `throttle/queue` |
//! | lapsed dwarves | `run/lapsed/` against `run/lapsed.swept` (`collect.rs:342`) | file read, woken by `claim/+/lapsed` |
//! | branch guard | `watchtower::branch_guard`, git only for a moved ref | the same |
//! | release status (hotfix) | `release::activate::status` | the same |
//!
//! The CPU throttle sample rides the carry: the tick hands the last pass's samples to the probe and `decide` keeps the new ones, so the probe writes no file.
//!
//! ## Decide
//!
//! `decide(carry, data) -> (Carry, Acts)` is made of:
//!
//! - **`is_nominal`**: lapsed = 0, snapshot fresh, no no-verdict streak at the escalation bar, not draining, not throttled, no disk/mem/CPU breach, no slow probe, failed units known and empty.
//! - **`render::render`** (`render.rs:76…`), which produces the prompt.
//! - **The escalation predicates**: `escalate::thresholds`, the failed-unit rule and the drain check.
//! - **The halt guard**: halted means no acts at all.
//!
//! Carry: `{ lapsed_marker, failed_units rows, cpu_throttle samples }`. Today these are `run/lapsed.swept`, `run/failed-units.state` and `run/cpu-throttle.state` (`cfg.rs:63-71`, `escalate.rs:63-64`). It is emitted as `watch.tower.state`.
//!
//! Fixtures to port:
//!
//! - `sweep/render.rs` (20 tests), `sweep/collect.rs` (18), `sweep/escalate.rs` (9)
//!
//! ## Act
//!
//! | Effect | Class | Deadline | Idempotency key | Refuses |
//! |---|---|---|---|---|
//! | `watch.tower.observe` (probe) | host | 330 s (6 min less 30 s, `main.rs:168-171`) | — | — |
//! | `watch.tower.prompt` | host | 5 s | `watch.tower:prompt:<tick>` | when halted |
//! | `watch.tower.alarm` | store | 30 s | `watch.tower:<reference>:<remind window>` | a cause the control plane suspends (`incident.rs:129-132`, `ctrl_gate.rs:13`); when halted |
//! | `watch.tower.drain_check` | store | 30 s | `watch.tower:drain-check:<tick>` | when not draining |
//! | `watch.tower.log` | host | 5 s | `watch.tower:log:<tick>` | — |
//!
//! - **`watch.tower.prompt`** says the sweep retained on `persona/ops/pass`: `wanted` with the rendered sweep as its prompt, or `nominal` when the line is `SWEEP:NOMINAL`. `persona.ops` is woken by the topic.
//! - **`watch.tower.alarm`** is one per escalation. It is `incident alarm`, run in process through the `incident` library (`watchtower/src/incident.rs`): a deduplicated alarm on `alarm/<reference>`, never a bead. References: `incident:failed-unit-<unit>`, `hel-oldest-unsent`, `hel-unadopted-refs`, `hotfix-<sha>`, `hel-batched-stranded`, `queue-batched-too-long`, `hel-closed-stranded`, `dedup-meter-nonzero`, `gate-silent`, `gate-slow`, `idle-while-ready:<rune>`, and the unreferenced `DRAINING: world.sh calls gated` (`escalate.rs:61-380`).
//!   - Failed-unit alarms first ask `bdq list --external-ref incident:failed-unit-<unit>` plus the lifecycle row (`escalate.rs:46-59`). That becomes the `content` verb plus `LcClient`, read in observe.
//!   - It becomes a library call into `incident` (plan §2), which owns what is published.
//! - **`watch.tower.clear`** is one per ended condition the intake still holds: `incident alarm --clear <reference>`, which clears the retained `alarm/<reference>`. Only a positive reading ends one (`escalate::ended`).
//! - **`watch.tower.drain_check`** is today's `world drain-check` (`escalate.rs:100-108`).
//! - **`watch.tower.log`** keeps `<ISO> spira: watchtower: <msg>` (`log.rs:1-7`) in `run/watchtower.log` (unit stdout) for the swept/nominal/slow-probe lines (`mod.rs:33-77`).
//!
//! **Dropped:** the moot sweep (`escalate.rs:382-399`). An open ask is mooted only by store facts.
//!
//! ## Silence
//!
//! On an idle (nominal) tick, today's code still rewrites the prompt and the lapse marker and logs `nominal`. The task emits the probe and one `watch.tower.prompt`, and only when the `SWEEP:NOMINAL` line changed from the last one. There is no alarm, no log and no state Emit unless the lapse marker moved.
//!
//! ## Replaces
//!
//! - `spira-watchtower-prod.service`, `spira-watchtower-prod.timer` and drop-in `50-timeout.conf`.
//! - Children of the sweep:
//!   - `systemctl` ×2 (`failed_units.rs:33`, `cpu_throttle.rs:105`)
//!   - `spira-lc` (`lc.rs:49`)
//!   - `bdq` (`escalate.rs:47`)
//!   - `bash` ×5: pipeline probe, suites.sh, branch-guard, incident.sh, the moot sweep (`collect.rs:239,454,472`, `seams.rs:53`, `incident.rs:133`, `escalate.rs:388`)
//!   - `testenv` (`collect.rs:457`)
//!   - `release` (`collect.rs:356`)
//!   - `df` ×2 (`collect.rs:413`, `disk_mem.rs:45`)
//!   - `world drain-check` (`escalate.rs:104`)
//! - Keys pinned (`main.rs:167-210`): `SPIRA_WATCHTOWER_START_TIMEOUT_S`, `_PROBE_TIMEOUT_S`, `SPIRA_DB`, `SPIRA_HOME_REPO`, `SPIRA_ASK_LABEL`, `SPIRA_SNAP_STALE_S`, `SPIRA_QUEUE_THROTTLE_OVERRIDE`, plus the ~25 env-only keys read by `getenv` with defaults (`SPIRA_WATCH_GATE_*`, `SPIRA_DISK_WARN_PCT`, `SPIRA_MEM_WARN_MB`, `SPIRA_CPU_THROTTLE_*`, `SPIRA_IDLE_WHILE_READY_N`, …). S10 must register these, because today they bypass the toml (`main.rs:83-96`).
//!
//! Catalogue differs: the timed sweep forks no `gh`. gh is `pr_stall`'s (`pr_stall.rs:79-83`), a sentinel subcommand. `world` is the `drain-check` call, and `bash` ×6 includes the moot sweep, which duplicates the moot-sweep unit.
//!
//! ## Reverse
//!
//! Release rollback restores the unit and timer. Observe mode shadows the prompt, alarm and drain-check. The ops persona then reads a stale prompt, which is acceptable for one flip.

use std::collections::BTreeMap;

use runtime::event::*;
use serde::{Deserialize, Serialize};
use spira_config::process::{cfg, cfg_parse};
use spira_pub::persona::{self, Pass};

use crate::pattern;
use task_kernel::answers::{answered_effect, carried};

pub const NAME: &str = "watch.tower";
pub const STREAM: &str = "watch.tower";
pub const TICK: EventKindTag = "watch.tower.tick";
pub const STATE: EventKindTag = "watch.tower.state";
pub const OBSERVE: &str = "watch.tower.observe";
pub const PROMPT: &str = "watch.tower.prompt";
pub const ALARM: &str = "watch.tower.alarm";
pub const CLEAR: &str = "watch.tower.clear";
pub const DRAIN_CHECK: &str = "watch.tower.drain_check";
pub const LOG: &str = "watch.tower.log";
pub const EFFECTS: &[&str] = &[OBSERVE, PROMPT, ALARM, CLEAR, DRAIN_CHECK, LOG];
/// The toml keys the sweep reads (`main.rs:167-210`). The ~25 env-only `getenv` keys the contract
/// lists (`SPIRA_WATCH_GATE_*`, `SPIRA_DISK_WARN_PCT`, …) are not registered and join when S10
/// registers them.
pub const KEYS: &[&str] = &[
    "SPIRA_WATCHTOWER_START_TIMEOUT_S",
    "SPIRA_WATCHTOWER_PROBE_TIMEOUT_S",
    "SPIRA_DB",
    "SPIRA_HOME_REPO",
    "SPIRA_ASK_LABEL",
    "SPIRA_SNAP_STALE_S",
    "SPIRA_QUEUE_THROTTLE_OVERRIDE",
];
/// `OnUnitActiveSec=30min`.
pub const CADENCE_MS: u64 = 30 * 60_000;
/// 6 min less 30 s (`main.rs:168-171`).
const OBSERVE_DEADLINE_MS: u64 = 330_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub start_timeout_s: u64,
    pub probe_timeout_s: u64,
    pub db: String,
    pub home_repo: String,
    pub ask_label: String,
    pub snap_stale_s: u64,
    pub noverdict_max: u64,
    pub queue_throttle_override: String,
}

impl Config {
    pub fn pinned() -> Result<Config, String> {
        Ok(Config {
            start_timeout_s: cfg_parse("SPIRA_WATCHTOWER_START_TIMEOUT_S")?,
            probe_timeout_s: cfg_parse("SPIRA_WATCHTOWER_PROBE_TIMEOUT_S")?,
            db: cfg("SPIRA_DB")?,
            home_repo: cfg("SPIRA_HOME_REPO")?,
            ask_label: cfg("SPIRA_ASK_LABEL")?,
            snap_stale_s: cfg_parse("SPIRA_SNAP_STALE_S")?,
            noverdict_max: cfg_parse("SPIRA_NOVERDICT_MAX")?,
            queue_throttle_override: cfg("SPIRA_QUEUE_THROTTLE_OVERRIDE")?,
        })
    }
}

/// `SweepData` (`watchtower/src/sweep/collect.rs:168-399`), one field per row of the contract's
/// source table.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub halted: bool,
    pub draining: bool,
    /// `None` when the failed-unit list could not be read.
    pub failed_units: Option<Vec<String>>,
    /// Failed unit → the `InvocationID` of the run that failed.
    #[serde(default)]
    pub failed_invocations: BTreeMap<String, String>,
    pub cpu_throttle: BTreeMap<String, watchtower::cpu_throttle::Sample>,
    /// The cockpit's `SP_*` counters.
    pub counters: BTreeMap<String, String>,
    pub last_landing_at: Option<u64>,
    pub working: Vec<String>,
    pub submitted: Vec<String>,
    pub gate_wait_s: Option<u64>,
    pub gate_slow: bool,
    pub gate_silent_s: Option<u64>,
    pub yield_report: Option<String>,
    /// bead → no-verdict streak.
    pub noverdict: BTreeMap<String, u64>,
    /// rune → (dwarves live, ready).
    pub runes: BTreeMap<String, (u64, u64)>,
    pub disk_pct: Option<u8>,
    pub tmp_pct: Option<u8>,
    pub mem_avail_mb: Option<u64>,
    pub throttled: bool,
    pub lapsed: Vec<String>,
    pub snap_age_s: Option<u64>,
    pub branch_guard: Option<String>,
    pub hotfix: Option<String>,
    /// Failed units whose incident is already filed: unit → bead.
    pub filed_incidents: BTreeMap<String, String>,
    /// The lapsed count could not be read (`Count::Unknown`): never nominal.
    #[serde(default)]
    pub lapsed_unknown: bool,
    /// `DiskMem::{disk_breach, mem_breach}` and `cpu_throttle_breach`, judged by the probe
    /// against the sweep's own thresholds.
    #[serde(default)]
    pub disk_breach: bool,
    #[serde(default)]
    pub mem_breach: bool,
    #[serde(default)]
    pub cpu_breach: bool,
    /// The probes that hit their deadline and rendered `?`.
    #[serde(default)]
    pub slow_probes: Vec<String>,
    /// `lapsed_now`, the marker the prompt write advances.
    #[serde(default)]
    pub lapsed_now: Option<String>,
    /// `render::render` of the gathered data: the prompt of a sweep that is not nominal.
    #[serde(default)]
    pub rendered: Option<String>,
    /// The threshold escalations (`escalate::thresholds`) the gathered data raises.
    #[serde(default)]
    pub escalations: Vec<watchtower::incident::Finding>,
    /// The references the intake holds whose condition this sweep positively read as ended
    /// (`escalate::ended`).
    #[serde(default)]
    pub ended: Vec<String>,
    /// Epoch seconds at which a reading next crosses a threshold with no write.
    #[serde(default)]
    pub due_at: Vec<watchtower::sweep::dues::Due>,
}

/// A failed unit's first-seen second and failing invocation. A carry from before invocations
/// held the bare second; it reads with no invocation, so its age restarts once.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct FailedRow {
    pub first_seen: u64,
    pub invocation: String,
}

impl<'de> Deserialize<'de> for FailedRow {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Wire {
            Old(u64),
            New {
                first_seen: u64,
                #[serde(default)]
                invocation: String,
            },
        }
        Ok(match Wire::deserialize(d)? {
            Wire::Old(first_seen) => FailedRow {
                first_seen,
                invocation: String::new(),
            },
            Wire::New {
                first_seen,
                invocation,
            } => FailedRow {
                first_seen,
                invocation,
            },
        })
    }
}

/// `{ lapsed_marker, failed_units rows, cpu_throttle samples, prompt }`; `prompt` is the last
/// `SWEEP:NOMINAL` line, so an unchanged nominal sweep says nothing again.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub lapsed_marker: Option<String>,
    pub failed_units: BTreeMap<String, FailedRow>,
    pub cpu_throttle: BTreeMap<String, watchtower::cpu_throttle::Sample>,
    pub prompt: Option<String>,
    /// The failed units already escalated (`failed-units.state`'s third column).
    #[serde(default)]
    pub escalated: std::collections::BTreeSet<String>,
    /// Alarm reference → when it was last requested: `incident alarm`'s reminder interval, so a
    /// standing condition is raised once a window, not every tick.
    #[serde(default)]
    pub alarmed: BTreeMap<String, u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Armed {
    pub at_ms: u64,
    pub reading: String,
}

/// `SPIRA_FAILED_UNITS_WARN_MINS`'s default (`main.rs`): env-only, not yet registered.
pub const FAILED_UNITS_WARN_MINS: i64 = 15;
/// `incident::alarm::REMINDER_S`: a condition already noted is silent this long.
pub const REMIND_S: u64 = 86_400;
const ACT_DEADLINE_MS: u64 = 5_000;
const STORE_DEADLINE_MS: u64 = 30_000;

/// How the line of a sweep with nothing to sweep begins.
const NOMINAL: &str = "SWEEP:NOMINAL";

/// What `watch.tower.prompt` is handed: the sweep's text and the lapse marker it advances.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Prompt {
    pub text: String,
    pub lapsed_now: Option<String>,
}

/// Whether the snapshot is nominal: nothing lapsed, a fresh snapshot, no no-verdict
/// streak at the escalation bar, not draining, not throttled, no disk/mem/CPU breach, no slow
/// probe, and the failed units known and empty.
pub fn is_nominal(s: &Snapshot, snap_stale_s: u64, noverdict_max: u64) -> bool {
    !s.lapsed_unknown
        && s.lapsed.is_empty()
        && s.snap_age_s.is_some_and(|a| a < snap_stale_s)
        && s.noverdict.values().all(|n| *n < noverdict_max)
        && !s.draining
        && !s.throttled
        && !s.disk_breach
        && !s.mem_breach
        && !s.cpu_breach
        && s.slow_probes.is_empty()
        && s.failed_units.as_ref().is_some_and(|v| v.is_empty())
}

fn spec(name: &str, key: String, input: String, deadline_ms: u64) -> EffectSpec {
    EffectSpec::keyed(name, key, input, deadline_ms)
}

/// `is_nominal`, `render`, the escalation predicates and the halt guard.
pub fn decide(
    carry: &Carry,
    snap: &Snapshot,
    now_ms: u64,
    cfg: &Config,
) -> (Carry, Vec<EffectSpec>) {
    // A DELIBERATELY STOPPED WORLD MUST NOT FILE: nothing at all.
    if snap.halted {
        return (carry.clone(), vec![]);
    }
    let now = now_ms / 1000;
    let mut next = carry.clone();
    next.cpu_throttle = snap.cpu_throttle.clone();
    let mut acts = vec![];
    // Requested every sweep until the intake has forgotten it, so a clear that failed is sent
    // again. Forgotten here too, so a condition that returns is raised at once.
    for reference in &snap.ended {
        acts.push(spec(
            CLEAR,
            format!("watch.tower:clear:{reference}:{now_ms}"),
            reference.clone(),
            STORE_DEADLINE_MS,
        ));
        next.alarmed.remove(reference);
        // A finding with no reference is carried under its title.
        next.alarmed
            .remove(reference.strip_prefix("incident:").unwrap_or(reference));
    }
    if is_nominal(snap, cfg.snap_stale_s, cfg.noverdict_max) {
        let nv_worst = snap.noverdict.values().max().copied().unwrap_or(0);
        // No age in the line: it moves on every sweep of an unmoved world.
        let line = format!(
            "{NOMINAL} lapsed={} nv_worst={nv_worst}\n",
            snap.lapsed.len()
        );
        if carry.prompt.as_deref() != Some(line.as_str()) {
            acts.push(spec(
                PROMPT,
                format!("watch.tower:prompt:{now_ms}"),
                serde_json::to_string(&Prompt {
                    text: line.clone(),
                    lapsed_now: snap.lapsed_now.clone(),
                })
                .unwrap_or_default(),
                ACT_DEADLINE_MS,
            ));
            next.prompt = Some(line);
        }
        next.failed_units.clear();
        next.escalated.clear();
        next.alarmed
            .retain(|_, at| now.saturating_sub(*at) < REMIND_S);
        return (next, acts);
    }
    let text = snap.rendered.clone().unwrap_or_else(|| {
        format!(
            "## Spira pipeline\n(sweep not rendered: {} failed unit(s), {} lapsed)\n",
            snap.failed_units.as_ref().map_or(0, Vec::len),
            snap.lapsed.len()
        )
    });
    acts.push(spec(
        PROMPT,
        format!("watch.tower:prompt:{now_ms}"),
        serde_json::to_string(&Prompt {
            text,
            lapsed_now: snap.lapsed_now.clone(),
        })
        .unwrap_or_default(),
        ACT_DEADLINE_MS,
    ));
    next.prompt = None;
    let slow = if snap.slow_probes.is_empty() {
        String::new()
    } else {
        format!(" (timed out: {})", snap.slow_probes.join("; "))
    };
    acts.push(spec(
        LOG,
        format!("watch.tower:log:{now_ms}"),
        format!(
            "watchtower: swept — {} lapsed, {} escalation(s){slow}",
            snap.lapsed.len(),
            snap.escalations.len()
        ),
        ACT_DEADLINE_MS,
    ));
    let mut raise = |next: &mut Carry, f: watchtower::incident::Finding| {
        let reference = f.reference.clone().unwrap_or_else(|| f.title.clone());
        if next
            .alarmed
            .get(&reference)
            .is_some_and(|at| now.saturating_sub(*at) < REMIND_S)
        {
            return;
        }
        // By the second it was asked: one that ended and returned inside a window is a new ask.
        let key = format!("watch.tower:{reference}:{now}");
        next.alarmed.insert(reference, now);
        acts.push(spec(
            ALARM,
            key,
            serde_json::to_string(&f).unwrap_or_default(),
            STORE_DEADLINE_MS,
        ));
    };
    // The failed-unit escalation, its first-seen rows carried.
    if let Some(units) = &snap.failed_units {
        let (mut rows, mut escalated) = (BTreeMap::new(), std::collections::BTreeSet::new());
        for unit in units {
            let prev = carry
                .failed_units
                .get(unit)
                .map(|r| watchtower::failed_units::StateRow {
                    unit: unit.clone(),
                    first_seen: r.first_seen as i64,
                    escalated: carry.escalated.contains(unit),
                    invocation: r.invocation.clone(),
                });
            let invocation = snap.failed_invocations.get(unit).map_or("", String::as_str);
            let (row, decided) = watchtower::failed_units::decide(
                now as i64,
                unit,
                invocation,
                prev.as_ref(),
                FAILED_UNITS_WARN_MINS,
            );
            if decided || (row.escalated && !snap.filed_incidents.contains_key(unit)) {
                raise(
                    &mut next,
                    watchtower::sweep::escalate::failed_unit_finding(
                        &cfg.db,
                        &cfg.home_repo,
                        unit,
                        &row.invocation,
                        row.first_seen,
                        now as i64,
                    ),
                );
            }
            if row.escalated {
                escalated.insert(unit.clone());
            }
            rows.insert(
                unit.clone(),
                FailedRow {
                    first_seen: u64::try_from(row.first_seen).unwrap_or(0),
                    invocation: row.invocation,
                },
            );
        }
        next.failed_units = rows;
        next.escalated = escalated;
    }
    for f in &snap.escalations {
        raise(&mut next, f.clone());
    }
    if snap.draining {
        acts.push(spec(
            DRAIN_CHECK,
            format!("watch.tower:drain-check:{now_ms}"),
            String::new(),
            STORE_DEADLINE_MS,
        ));
    }
    next.alarmed
        .retain(|_, at| now.saturating_sub(*at) < REMIND_S);
    (next, acts)
}

/// The probe: the sweep's own gather (`sweep::collect`) and its pure readings, in-process.
/// The children the gather still forks (systemctl, bash seams, df) are the crate's fork edges.
pub fn observe(input: &str) -> Result<String, String> {
    use watchtower::sweep::collect::Drain;
    let mut cfg = watchtower::process::sweep_cfg()?;
    cfg.cpu_throttle_prev = serde_json::from_str(input).unwrap_or_default();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    let d = watchtower::sweep::collect(now, &cfg);
    let mut escalations = vec![];
    watchtower::sweep::escalate::thresholds(&d, &cfg, &mut |f| {
        escalations.push(f.clone());
        watchtower::incident::AlarmOutcome::Noted
    });
    let (lapsed, lapsed_unknown) = match d.lapsed.count {
        watchtower::lapsed::Count::Known(n) => {
            ((0..n).map(|i| format!("lapsed#{i}")).collect(), false)
        }
        watchtower::lapsed::Count::Unknown => (vec![], true),
    };
    let pct = |s: &str| s.trim_end_matches('%').parse::<u8>().ok();
    let snap = Snapshot {
        halted: d.halt.is_some(),
        cpu_throttle: d.cpu_throttle_samples.clone(),
        draining: matches!(d.drain, Drain::Draining { .. }),
        failed_units: d.failed_units.clone(),
        failed_invocations: d.failed_invocations.clone(),
        gate_wait_s: d.gate_wait.oldest_wait.and_then(|w| u64::try_from(w).ok()),
        gate_slow: d.gate_slow.is_some(),
        noverdict: d
            .nv_worst_key
            .clone()
            .map(|k| (k, u64::try_from(d.nv_worst).unwrap_or(0)))
            .into_iter()
            .collect(),
        disk_pct: pct(&d.disk.disk_disp),
        tmp_pct: pct(&d.tmp_pct),
        throttled: d.throttle.since.is_some(),
        lapsed,
        snap_age_s: d.snap_age.and_then(|a| u64::try_from(a).ok()),
        hotfix: d.release_status.clone(),
        lapsed_unknown,
        disk_breach: d.disk.disk_breach,
        mem_breach: d.disk.mem_breach,
        cpu_breach: d.cpu_throttle_breach,
        slow_probes: d.slow_probes.clone(),
        lapsed_now: Some(d.lapsed_now.clone()),
        rendered: Some(watchtower::sweep::render::render(&d)),
        escalations,
        due_at: d.due_at.clone(),
        ended: watchtower::incident::noted(&cfg.spira_run)
            .into_iter()
            .filter(|r| watchtower::sweep::escalate::ended(&d, &cfg, r))
            .collect(),
        ..Snapshot::default()
    };
    serde_json::to_string(&snap).map_err(|e| e.to_string())
}

/// The sweep said on `persona/ops/pass` for `persona.ops`, wanted with its prompt or nominal, then
/// the lapse marker.
pub fn prompt<E: Needs>(host: &E, input: &str) -> Result<String, String> {
    let p: Prompt = serde_json::from_str(input).map_err(|e| format!("{PROMPT}: {e}"))?;
    let at = spira_config::vtime::now_epoch();
    let pass = if p.text.starts_with(NOMINAL) {
        Pass::Nominal { at }
    } else {
        Pass::Wanted { at, prompt: p.text }
    };
    host.publisher(NAME)
        .and_then(|publisher| persona::say(&publisher, persona::OPS, &pass))
        .map_err(|e| format!("{PROMPT}: {e}"))?;
    if let Some(m) = &p.lapsed_now {
        let marker = watchtower::process::sweep_cfg()?.lapsed_marker();
        std::fs::write(&marker, format!("{m}\n"))
            .map_err(|e| format!("{}: {e}", marker.display()))?;
    }
    Ok(persona::OPS_TOPIC.to_string())
}

/// One escalation as `incident alarm`: a deduplicated `alarm/<reference>` condition, never a bead. A
/// cause the control plane suspends is refused there.
pub fn alarm(input: &str) -> Result<String, String> {
    let f: watchtower::incident::Finding =
        serde_json::from_str(input).map_err(|e| format!("{ALARM}: {e}"))?;
    match watchtower::incident::alarm_outcome(&f) {
        watchtower::incident::AlarmOutcome::Noted => Ok(format!("noted {}", f.title)),
        watchtower::incident::AlarmOutcome::Deduped => Ok(format!("deduped {}", f.title)),
        watchtower::incident::AlarmOutcome::Failed => {
            Err(format!("incident alarm failed for {}", f.title))
        }
    }
}

/// `incident alarm --clear`: the sweep saw the reference's condition end.
pub fn clear(reference: &str) -> Result<String, String> {
    watchtower::incident::clear(reference).map(|()| format!("cleared {reference}"))
}

/// `world drain-check`: the drain's own cap and owner checks.
pub fn drain_check() -> Result<String, String> {
    use runtime::ports::Proc;
    let spec = runtime::ports::ProcSpec {
        prog: "world".into(),
        args: vec!["drain-check".into()],
        stdin: vec![],
        deadline: std::time::Duration::from_millis(STORE_DEADLINE_MS),
    };
    match runtime::ports::SysProc.run(&spec)? {
        o if o.code == Some(0) => Ok("drain checked".into()),
        o => Err(format!(
            "world drain-check exited {:?}: {}",
            o.code,
            String::from_utf8_lossy(&o.stderr).trim()
        )),
    }
}

/// `<ISO> spira: <msg>` appended to `run/watchtower.log` (`log.rs:1-7`).
pub fn log(input: &str) -> Result<String, String> {
    use std::io::Write;
    let path = std::path::Path::new(&cfg("SPIRA_RUN")?).join("watchtower.log");
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    writeln!(f, "{} spira: {input}", watchtower::log::now_iso())
        .map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(path.display().to_string())
}

pub struct WatchTower {
    pub config: Result<Config, String>,
}

impl WatchTower {
    pub fn new(config: Config) -> Self {
        WatchTower { config: Ok(config) }
    }

    pub fn pinned() -> Self {
        WatchTower {
            config: Config::pinned(),
        }
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("watch.tower/boot", STREAM, EventKind::new(TICK, ""))
    }

    pub fn registration(self) -> Registration {
        let refused = self.config.as_ref().err().cloned();
        Registration::new(NAME, self)
            .with_refused(refused)
            .with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
    }
}

const ROW_PARTS: &[runtime::rows::Part] = &[
    runtime::rows::Part::Field("prompt"),
    runtime::rows::Part::Map {
        name: "failed_units",
        drop: &[],
    },
    runtime::rows::Part::Field("escalated"),
    runtime::rows::Part::Map {
        name: "alarmed",
        drop: &[],
    },
    runtime::rows::Part::Map {
        name: "cpu_throttle",
        drop: &[],
    },
];

impl Handler for WatchTower {
    fn interests(&self) -> &[EventKindTag] {
        &[TICK, EFFECT_SUCCEEDED, EFFECT_FAILED, EFFECT_TIMED_OUT]
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        if ev.stream.0 != STREAM {
            return vec![];
        }
        if [EFFECT_FAILED, EFFECT_TIMED_OUT].contains(&ev.kind.tag.as_str()) {
            // A nominal line is said once, so one that was not taken is forgotten and said again.
            if answered_effect(view, ev).as_deref() != Some(PROMPT) {
                return vec![];
            }
            let carry = carried::<Carry>(view, &ev.stream, STATE);
            let unsaid = Carry {
                prompt: None,
                ..carry.clone()
            };
            return pattern::commands(STATE, &carry, &unsaid, vec![]);
        }
        if ev.kind.tag == TICK {
            let samples = carried::<Carry>(view, &ev.stream, STATE).cpu_throttle;
            return pattern::tick(
                ev,
                OBSERVE,
                serde_json::to_string(&samples).unwrap_or_default(),
                OBSERVE_DEADLINE_MS,
                ev.at + CADENCE_MS,
            );
        }
        pattern::on_answer_due(
            ctx,
            view,
            ev,
            OBSERVE,
            STATE,
            &self.config,
            decide,
            |carry, snap: &Snapshot, now, _| {
                let armed = next_armed(carry, snap, now)?;
                ctx.event().set("due.reading", armed.reading.as_str());
                Some(armed.at_ms)
            },
        )
    }
}

/// When the verdict next changes with no write, in ms, and the reading that says so: a failed
/// unit reaching the warn age, an alarm's reminder window ending, or a reading the probe says
/// crosses a threshold. A time already past is not one: the pass that read it has acted on it.
pub fn next_armed(carry: &Carry, snap: &Snapshot, now_ms: u64) -> Option<Armed> {
    let failed = carry
        .failed_units
        .iter()
        .filter(|(u, _)| !carry.escalated.contains(*u))
        .map(|(u, r)| {
            (
                r.first_seen
                    .saturating_add(FAILED_UNITS_WARN_MINS as u64 * 60),
                format!("failed unit {u}"),
            )
        });
    let remind = carry
        .alarmed
        .iter()
        .map(|(a, at)| (at.saturating_add(REMIND_S), format!("alarm reminder {a}")));
    let read = snap
        .due_at
        .iter()
        .filter_map(|d| Some((u64::try_from(d.at).ok()?, d.reading.clone())));
    failed
        .chain(remind)
        .chain(read)
        .map(|(s, reading)| Armed {
            at_ms: s.saturating_mul(1000),
            reading,
        })
        .filter(|a| a.at_ms > now_ms)
        .min_by_key(|a| a.at_ms)
}

// ---- the task's row ----

/// What this task needs of the host beyond the group's `Host`.
pub trait Needs: 'static {
    /// A publisher to the broker, named `name`.
    fn publisher(&self, name: &str) -> Result<spira_pub::Publisher, spira_pub::PubError>;
}

/// What this task reads of the host's settings beyond the kernel's.
pub trait SettingsNeeds: task_kernel::Settings {
    fn cockpit_view_dir(&self) -> &std::path::Path;
}

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: SettingsNeeds + 'static, E: Needs> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::Looks {
            wakes: &["lifecycle/", "planning/", "readiness/"],
            looks: &["events/", "locks/lifecycle/"],
        },
        plane: runtime::Plane::Work,
        signal: &[],
        boot: WatchTower::boot,
        cadence_ms: |_| CADENCE_MS,
        files: tower_files::<S>,
        units: |_| vec![],
        forge: &[],
        topics: &[
            spira_pub::topics::GATE_JOBS,
            task_kernel::topics::ALL_REF_TOPICS,
            spira_pub::topics::WORLD_STATE,
            spira_pub::topics::GATE_YIELDS,
            spira_pub::topics::NOVERDICTS,
            spira_pub::topics::QUEUE_THROTTLE,
            spira_pub::topics::LAPSES,
            spira_pub::topics::COCKPIT_SNAPSHOT,
        ],
        period: None,
        effects: EFFECTS,
        runners: &[
            (OBSERVE, |_, _, s| observe(&s.input)),
            (PROMPT, |e, _, s| prompt(e, &s.input)),
            (ALARM, |_, _, s| alarm(&s.input)),
            (CLEAR, |_, _, s| clear(&s.input)),
            (DRAIN_CHECK, |_, _, _| drain_check()),
            (LOG, |_, _, s| log(&s.input)),
        ],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: |_| WatchTower::pinned().registration(),
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    ("watch.tower.alarm", runtime::pools::EffectClass::Store),
    ("watch.tower.clear", runtime::pools::EffectClass::Store),
    (
        "watch.tower.drain_check",
        runtime::pools::EffectClass::Store,
    ),
    ("watch.tower.log", runtime::pools::EffectClass::Host),
    ("watch.tower.observe", runtime::pools::EffectClass::Host),
    ("watch.tower.prompt", runtime::pools::EffectClass::Host),
];

/// The files the sweep gathers from, other than those it writes on every pass.
fn tower_files<S: SettingsNeeds>(s: &S) -> Vec<std::path::PathBuf> {
    let mut files: Vec<std::path::PathBuf> = [
        "gate.log",
        "dwarf-ledger.log",
        "lapsed.swept",
        "incident-alarms.tsv",
    ]
    .iter()
    .map(|f| s.run_dir().join(f))
    .collect();
    files.push(s.cockpit_view_dir().to_path_buf());
    files.extend(task_kernel::dirs::repo_map_files(s));
    files.retain(|f| !f.as_os_str().is_empty());
    files
}

#[cfg(test)]
mod tests {
    use super::*;
    use runtime::taskrig::TaskRig;
    use watchtower::incident::Finding;
    use watchtower::sweep::dues::Due;

    const STALE_S: u64 = 900;
    const NV_MAX: u64 = 5;

    fn config() -> Config {
        Config {
            start_timeout_s: 360,
            probe_timeout_s: 30,
            db: "nowhere/db".into(),
            home_repo: "home-repo".into(),
            ask_label: "ask".into(),
            snap_stale_s: STALE_S,
            noverdict_max: NV_MAX,
            queue_throttle_override: String::new(),
        }
    }

    fn nominal() -> Snapshot {
        Snapshot {
            failed_units: Some(vec![]),
            snap_age_s: Some(10),
            lapsed_now: Some("marker".into()),
            ..Snapshot::default()
        }
    }

    fn finding(reference: Option<&str>, title: &str) -> Finding {
        let mut f = Finding::new("nowhere/db", "home-repo", title, "body");
        f.reference = reference.map(String::from);
        f
    }

    fn named<'a>(acts: &'a [EffectSpec], name: &str) -> Vec<&'a EffectSpec> {
        acts.iter().filter(|a| a.name == name).collect()
    }

    fn unit_down(unit: &str, invocation: &str) -> Snapshot {
        Snapshot {
            failed_units: Some(vec![unit.into()]),
            failed_invocations: [(unit.to_string(), invocation.to_string())].into(),
            ..nominal()
        }
    }

    fn carrying(unit: &str, first_seen: u64, invocation: &str) -> Carry {
        Carry {
            failed_units: [(
                unit.to_string(),
                FailedRow {
                    first_seen,
                    invocation: invocation.into(),
                },
            )]
            .into(),
            ..Carry::default()
        }
    }

    fn rig(s: &Snapshot) -> TaskRig {
        let answer = serde_json::to_string(s).unwrap();
        TaskRig::new(1, WatchTower::new(config()).registration())
            .unwrap()
            .double(OBSERVE, move |_| Ok(answer.clone()))
            .double(PROMPT, |_| Ok("said".into()))
            .double(ALARM, |_| Ok("noted".into()))
            .double(CLEAR, |_| Ok("cleared".into()))
            .double(DRAIN_CHECK, |_| Ok("checked".into()))
            .double(LOG, |_| Ok(String::new()))
    }

    fn tick() -> EventKind {
        EventKind::new(TICK, "")
    }

    #[test_id(t4ddgu7)]
    #[test]
    fn a_snapshot_with_every_reading_healthy_is_nominal() {
        assert!(is_nominal(&nominal(), STALE_S, NV_MAX));
    }

    #[test_id(t3odwiq)]
    #[test]
    fn each_single_unhealthy_reading_makes_a_sweep_not_nominal() {
        type Breach = Box<dyn Fn(&mut Snapshot)>;
        let breaches: Vec<(&str, Breach)> = vec![
            ("lapsed", Box::new(|s| s.lapsed = vec!["l".into()])),
            ("lapsed unknown", Box::new(|s| s.lapsed_unknown = true)),
            ("snapshot unread", Box::new(|s| s.snap_age_s = None)),
            ("snapshot stale", Box::new(|s| s.snap_age_s = Some(STALE_S))),
            (
                "no-verdict streak at the bar",
                Box::new(|s| {
                    s.noverdict.insert("b".into(), NV_MAX);
                }),
            ),
            ("draining", Box::new(|s| s.draining = true)),
            ("throttled", Box::new(|s| s.throttled = true)),
            ("disk", Box::new(|s| s.disk_breach = true)),
            ("memory", Box::new(|s| s.mem_breach = true)),
            ("cpu", Box::new(|s| s.cpu_breach = true)),
            ("slow probe", Box::new(|s| s.slow_probes = vec!["p".into()])),
            ("failed units unread", Box::new(|s| s.failed_units = None)),
            (
                "a failed unit",
                Box::new(|s| s.failed_units = Some(vec!["u".into()])),
            ),
        ];
        for (what, breach) in breaches {
            let mut s = nominal();
            breach(&mut s);
            assert!(!is_nominal(&s, STALE_S, NV_MAX), "{what} stayed nominal");
        }
    }

    #[test_id(tfaf0t6)]
    #[test]
    fn a_no_verdict_streak_under_the_bar_and_a_snapshot_just_fresh_stay_nominal() {
        let mut s = nominal();
        s.noverdict.insert("b".into(), NV_MAX - 1);
        s.snap_age_s = Some(STALE_S - 1);
        assert!(is_nominal(&s, STALE_S, NV_MAX));
    }

    #[test_id(td72dac)]
    #[test]
    fn a_halted_world_commands_nothing_and_carries_nothing_new() {
        let mut s = unit_down("u", "i");
        s.halted = true;
        s.ended = vec!["incident:old".into()];
        s.escalations = vec![finding(Some("r"), "t")];
        s.draining = true;
        let carry = Carry {
            alarmed: [("old".to_string(), 1)].into(),
            ..Carry::default()
        };
        let (next, acts) = decide(&carry, &s, 99_000, &config());
        assert!(acts.is_empty(), "{acts:?}");
        assert_eq!(next, carry);
    }

    #[test_id(trknoff)]
    #[test]
    fn a_nominal_sweep_says_its_line_once_under_a_key_of_the_tick_time_and_carries_it() {
        let (next, acts) = decide(&Carry::default(), &nominal(), 12_000, &config());
        assert_eq!(acts.len(), 1, "{acts:?}");
        assert_eq!(acts[0].name, PROMPT);
        assert_eq!(acts[0].key, "watch.tower:prompt:12000");
        assert_eq!(acts[0].deadline_ms, ACT_DEADLINE_MS);
        let p: Prompt = serde_json::from_str(&acts[0].input).unwrap();
        assert_eq!(p.text, "SWEEP:NOMINAL lapsed=0 nv_worst=0\n");
        assert_eq!(p.lapsed_now.as_deref(), Some("marker"));
        assert_eq!(next.prompt.as_deref(), Some(p.text.as_str()));
    }

    #[test_id(txbf7hp)]
    #[test]
    fn a_nominal_sweep_whose_line_is_unchanged_is_silent() {
        let (first, _) = decide(&Carry::default(), &nominal(), 0, &config());
        let (next, acts) = decide(&first, &nominal(), 1_800_000, &config());
        assert!(acts.is_empty(), "{acts:?}");
        assert_eq!(next, first);
    }

    #[test_id(tkz75ja)]
    #[test]
    fn a_nominal_line_that_changed_with_the_worst_streak_is_said_again() {
        let (first, _) = decide(&Carry::default(), &nominal(), 0, &config());
        let mut s = nominal();
        s.noverdict.insert("b".into(), NV_MAX - 1);
        let (next, acts) = decide(&first, &s, 1, &config());
        let p: Prompt = serde_json::from_str(&acts[0].input).unwrap();
        assert_eq!(
            p.text,
            format!("SWEEP:NOMINAL lapsed=0 nv_worst={}\n", NV_MAX - 1)
        );
        assert_eq!(next.prompt.as_deref(), Some(p.text.as_str()));
    }

    #[test_id(tvb74bd)]
    #[test]
    fn a_nominal_sweep_forgets_failed_units_and_alarms_older_than_the_window_only() {
        let now_s = 10 * REMIND_S;
        let mut carry = carrying("u", 5, "i");
        carry.escalated.insert("u".into());
        carry.alarmed = [
            ("fresh".to_string(), now_s - 10),
            ("stale".to_string(), now_s - REMIND_S),
        ]
        .into();
        let (next, _) = decide(&carry, &nominal(), now_s * 1000, &config());
        assert!(next.failed_units.is_empty());
        assert!(next.escalated.is_empty());
        assert_eq!(
            next.alarmed.keys().collect::<Vec<_>>(),
            ["fresh"],
            "{:?}",
            next.alarmed
        );
    }

    #[test_id(t5t96s1)]
    #[test]
    fn an_ended_reference_is_cleared_and_forgotten_so_a_returning_condition_is_raised_at_once() {
        let mut s = nominal();
        s.ended = vec!["incident:failed-unit-u".into(), "hel-oldest-unsent".into()];
        let carry = Carry {
            alarmed: [
                ("incident:failed-unit-u".to_string(), 100),
                ("failed-unit-u".to_string(), 100),
                ("hel-oldest-unsent".to_string(), 100),
                ("other".to_string(), 100),
            ]
            .into(),
            ..Carry::default()
        };
        let (next, acts) = decide(&carry, &s, 150_000, &config());
        let clears = named(&acts, CLEAR);
        assert_eq!(clears.len(), 2);
        assert_eq!(clears[0].input, "incident:failed-unit-u");
        assert_eq!(
            clears[0].key,
            "watch.tower:clear:incident:failed-unit-u:150000"
        );
        assert_eq!(clears[0].deadline_ms, STORE_DEADLINE_MS);
        assert_eq!(clears[1].input, "hel-oldest-unsent");
        assert_eq!(next.alarmed.keys().collect::<Vec<_>>(), ["other"]);
    }

    #[test_id(trpbfcd)]
    #[test]
    fn a_sweep_with_nothing_ended_asks_no_clear() {
        let (_, acts) = decide(&Carry::default(), &unit_down("u", "i"), 0, &config());
        assert!(named(&acts, CLEAR).is_empty());
    }

    #[test_id(ts8jymc)]
    #[test]
    fn a_sweep_that_is_not_nominal_says_the_rendered_prompt_and_forgets_the_nominal_line() {
        let mut s = nominal();
        s.draining = true;
        s.rendered = Some("## Spira pipeline\nlapsed 3\n".into());
        let carry = Carry {
            prompt: Some("SWEEP:NOMINAL lapsed=0 nv_worst=0\n".into()),
            ..Carry::default()
        };
        let (next, acts) = decide(&carry, &s, 4_000, &config());
        let p: Prompt = serde_json::from_str(&named(&acts, PROMPT)[0].input).unwrap();
        assert_eq!(p.text, "## Spira pipeline\nlapsed 3\n");
        assert_eq!(next.prompt, None);
    }

    #[test_id(tiq52tw)]
    #[test]
    fn a_sweep_whose_prompt_was_not_rendered_says_its_counts_instead() {
        let mut s = unit_down("u", "i");
        s.lapsed = vec!["a".into(), "b".into()];
        let (_, acts) = decide(&Carry::default(), &s, 0, &config());
        let p: Prompt = serde_json::from_str(&named(&acts, PROMPT)[0].input).unwrap();
        assert_eq!(
            p.text,
            "## Spira pipeline\n(sweep not rendered: 1 failed unit(s), 2 lapsed)\n"
        );
    }

    #[test_id(t0lc10r)]
    #[test]
    fn a_swept_line_counts_lapsed_and_escalations_and_names_the_probes_that_timed_out() {
        let mut s = nominal();
        s.lapsed = vec!["a".into()];
        s.escalations = vec![finding(Some("r1"), "t1"), finding(Some("r2"), "t2")];
        s.slow_probes = vec!["df".into(), "units".into()];
        let (_, acts) = decide(&Carry::default(), &s, 8_000, &config());
        let log = named(&acts, LOG);
        assert_eq!(log.len(), 1);
        assert_eq!(log[0].key, "watch.tower:log:8000");
        assert_eq!(
            log[0].input,
            "watchtower: swept — 1 lapsed, 2 escalation(s) (timed out: df; units)"
        );
    }

    #[test_id(tuavnq7)]
    #[test]
    fn an_escalation_is_alarmed_once_under_its_reference_and_the_second_of_the_ask() {
        let mut s = nominal();
        s.lapsed = vec!["a".into()];
        s.escalations = vec![finding(Some("gate-slow"), "Gate slow")];
        let (next, acts) = decide(&Carry::default(), &s, 77_500, &config());
        let alarms = named(&acts, ALARM);
        assert_eq!(alarms.len(), 1);
        assert_eq!(alarms[0].key, "watch.tower:gate-slow:77");
        assert_eq!(alarms[0].deadline_ms, STORE_DEADLINE_MS);
        let f: Finding = serde_json::from_str(&alarms[0].input).unwrap();
        assert_eq!(f.title, "Gate slow");
        assert_eq!(next.alarmed.get("gate-slow"), Some(&77));
    }

    #[test_id(tbybllk)]
    #[test]
    fn a_finding_with_no_reference_is_alarmed_and_carried_under_its_title() {
        let mut s = nominal();
        s.draining = true;
        s.escalations = vec![finding(None, "DRAINING: world.sh calls gated")];
        let (next, acts) = decide(&Carry::default(), &s, 5_000, &config());
        assert_eq!(
            named(&acts, ALARM)[0].key,
            "watch.tower:DRAINING: world.sh calls gated:5"
        );
        assert!(next.alarmed.contains_key("DRAINING: world.sh calls gated"));
    }

    #[test_id(tpei2xn)]
    #[test]
    fn a_standing_escalation_is_silent_inside_the_reminder_window_and_raised_again_after_it() {
        let mut s = nominal();
        s.lapsed = vec!["a".into()];
        s.escalations = vec![finding(Some("gate-slow"), "Gate slow")];
        let carry = Carry {
            alarmed: [("gate-slow".to_string(), 1_000)].into(),
            ..Carry::default()
        };
        let (kept, quiet) = decide(&carry, &s, (1_000 + REMIND_S - 1) * 1000, &config());
        assert!(named(&quiet, ALARM).is_empty());
        assert_eq!(kept.alarmed.get("gate-slow"), Some(&1_000));
        let (moved, again) = decide(&carry, &s, (1_000 + REMIND_S) * 1000, &config());
        assert_eq!(named(&again, ALARM).len(), 1);
        assert_eq!(moved.alarmed.get("gate-slow"), Some(&(1_000 + REMIND_S)));
    }

    #[test_id(tl600kf)]
    #[test]
    fn two_escalations_of_one_reference_in_a_sweep_alarm_once() {
        let mut s = nominal();
        s.lapsed = vec!["a".into()];
        s.escalations = vec![finding(Some("r"), "one"), finding(Some("r"), "two")];
        let (_, acts) = decide(&Carry::default(), &s, 0, &config());
        assert_eq!(named(&acts, ALARM).len(), 1);
    }

    #[test_id(tbf0l5r)]
    #[test]
    fn a_failed_unit_first_seen_is_recorded_and_not_alarmed() {
        let (next, acts) = decide(&Carry::default(), &unit_down("u", "i1"), 600_000, &config());
        assert!(named(&acts, ALARM).is_empty());
        let row = next.failed_units.get("u").unwrap();
        assert_eq!((row.first_seen, row.invocation.as_str()), (600, "i1"));
        assert!(next.escalated.is_empty());
    }

    #[test_id(t29fc1o)]
    #[test]
    fn a_failed_unit_one_second_short_of_the_warn_age_is_not_alarmed_and_at_it_is() {
        let carry = carrying("u", 1_000, "i1");
        let warn = FAILED_UNITS_WARN_MINS as u64 * 60;
        let (_, early) = decide(
            &carry,
            &unit_down("u", "i1"),
            (1_000 + warn - 1) * 1000,
            &config(),
        );
        assert!(named(&early, ALARM).is_empty());
        let (next, due) = decide(
            &carry,
            &unit_down("u", "i1"),
            (1_000 + warn) * 1000,
            &config(),
        );
        let alarms = named(&due, ALARM);
        assert_eq!(alarms.len(), 1);
        let f: Finding = serde_json::from_str(&alarms[0].input).unwrap();
        assert_eq!(f.reference.as_deref(), Some("incident:failed-unit-u"));
        assert_eq!(f.repo, "home-repo");
        assert_eq!(f.db, "nowhere/db");
        assert!(next.escalated.contains("u"));
    }

    #[test_id(t1qydne)]
    #[test]
    fn a_failed_unit_already_escalated_with_its_incident_filed_is_not_alarmed_again() {
        let mut carry = carrying("u", 1_000, "i1");
        carry.escalated.insert("u".into());
        let mut s = unit_down("u", "i1");
        s.filed_incidents = [("u".to_string(), "sp-1".to_string())].into();
        let (next, acts) = decide(&carry, &s, 100_000_000, &config());
        assert!(named(&acts, ALARM).is_empty());
        assert!(next.escalated.contains("u"));
    }

    #[test_id(t3nu480)]
    #[test]
    fn a_failed_unit_escalated_whose_incident_is_not_filed_is_alarmed_again_once_a_window() {
        let mut carry = carrying("u", 1_000, "i1");
        carry.escalated.insert("u".into());
        let (next, acts) = decide(&carry, &unit_down("u", "i1"), 100_000_000, &config());
        assert_eq!(named(&acts, ALARM).len(), 1);
        assert!(next.alarmed.contains_key("incident:failed-unit-u"));
        let (_, quiet) = decide(&next, &unit_down("u", "i1"), 100_060_000, &config());
        assert!(named(&quiet, ALARM).is_empty());
    }

    #[test_id(tot1io1)]
    #[test]
    fn a_unit_that_failed_again_under_a_new_invocation_restarts_its_age() {
        let carry = carrying("u", 1_000, "old");
        let (next, acts) = decide(&carry, &unit_down("u", "new"), 100_000_000, &config());
        assert!(named(&acts, ALARM).is_empty());
        let row = next.failed_units.get("u").unwrap();
        assert_eq!((row.first_seen, row.invocation.as_str()), (100_000, "new"));
    }

    #[test_id(tvql2j9)]
    #[test]
    fn a_unit_that_stopped_failing_drops_out_of_the_carried_rows() {
        let mut s = nominal();
        s.lapsed = vec!["a".into()];
        let carry = carrying("u", 1_000, "i");
        let (next, _) = decide(&carry, &s, 2_000_000, &config());
        assert!(next.failed_units.is_empty());
    }

    #[test_id(tr9ckb8)]
    #[test]
    fn an_unreadable_failed_unit_list_keeps_the_carried_rows() {
        let mut s = nominal();
        s.failed_units = None;
        let carry = carrying("u", 1_000, "i");
        let (next, _) = decide(&carry, &s, 2_000_000, &config());
        assert_eq!(next.failed_units, carry.failed_units);
    }

    #[test_id(tiwh5lk)]
    #[test]
    fn a_draining_world_asks_the_drain_check_once_under_the_tick_key() {
        let mut s = nominal();
        s.draining = true;
        let (_, acts) = decide(&Carry::default(), &s, 3_000, &config());
        let d = named(&acts, DRAIN_CHECK);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].key, "watch.tower:drain-check:3000");
        assert_eq!(d[0].deadline_ms, STORE_DEADLINE_MS);
        let (_, idle) = decide(&Carry::default(), &nominal(), 3_000, &config());
        assert!(named(&idle, DRAIN_CHECK).is_empty());
    }

    #[test_id(tu0vybz)]
    #[test]
    fn the_carry_keeps_the_throttle_samples_of_the_pass_just_read() {
        let mut s = nominal();
        let sample = watchtower::cpu_throttle::Sample {
            periods: 10,
            throttled: 4,
        };
        s.cpu_throttle = [("unit.service".to_string(), sample)].into();
        let (next, _) = decide(&Carry::default(), &s, 0, &config());
        assert_eq!(next.cpu_throttle.get("unit.service"), Some(&sample));
    }

    #[test_id(t3w5cqv)]
    #[test]
    fn the_next_wake_is_the_earliest_future_time_among_warn_ages_reminders_and_readings() {
        let mut carry = Carry {
            alarmed: [("a".to_string(), 1_000)].into(),
            ..carrying("u", 2_000, "i")
        };
        carry.escalated.insert("u".into());
        let snap = Snapshot {
            due_at: vec![Due {
                at: 5_000,
                reading: "drain minutes".into(),
            }],
            ..nominal()
        };
        let armed = next_armed(&carry, &snap, 0).unwrap();
        assert_eq!(armed.at_ms, 5_000_000);
        assert_eq!(armed.reading, "drain minutes");
    }

    #[test_id(tdrq0sf)]
    #[test]
    fn a_failed_unit_warn_age_is_the_wake_until_the_unit_is_escalated() {
        let warn = FAILED_UNITS_WARN_MINS as u64 * 60;
        let mut carry = carrying("u", 2_000, "i");
        let armed = next_armed(&carry, &nominal(), 0).unwrap();
        assert_eq!(armed.at_ms, (2_000 + warn) * 1000);
        assert_eq!(armed.reading, "failed unit u");
        carry.escalated.insert("u".into());
        assert_eq!(next_armed(&carry, &nominal(), 0), None);
    }

    #[test_id(tfxgjgv)]
    #[test]
    fn an_alarm_reminder_window_ending_is_a_wake() {
        let carry = Carry {
            alarmed: [("gate-slow".to_string(), 1_000)].into(),
            ..Carry::default()
        };
        let armed = next_armed(&carry, &nominal(), 0).unwrap();
        assert_eq!(armed.at_ms, (1_000 + REMIND_S) * 1000);
        assert_eq!(armed.reading, "alarm reminder gate-slow");
    }

    #[test_id(tpxkfga)]
    #[test]
    fn a_time_already_reached_is_not_a_wake() {
        let carry = Carry {
            alarmed: [("a".to_string(), 1_000)].into(),
            ..Carry::default()
        };
        let at = (1_000 + REMIND_S) * 1000;
        assert_eq!(next_armed(&carry, &nominal(), at), None);
        assert!(next_armed(&carry, &nominal(), at - 1).is_some());
    }

    #[test_id(ta402qn)]
    #[test]
    fn a_reading_the_probe_says_crosses_a_threshold_is_a_wake_and_a_negative_one_is_not() {
        let snap = Snapshot {
            due_at: vec![
                Due {
                    at: -5,
                    reading: "negative".into(),
                },
                Due {
                    at: 900,
                    reading: "snapshot age".into(),
                },
            ],
            ..nominal()
        };
        let armed = next_armed(&Carry::default(), &snap, 0).unwrap();
        assert_eq!(
            (armed.at_ms, armed.reading.as_str()),
            (900_000, "snapshot age")
        );
    }

    #[test_id(tqb4eo8)]
    #[test]
    fn nothing_armed_means_no_wake() {
        assert_eq!(next_armed(&Carry::default(), &nominal(), 0), None);
    }

    #[test_id(txs1ukd)]
    #[test]
    fn a_tick_hands_the_carried_throttle_samples_to_the_probe_and_arms_the_next_half_hour() {
        let mut r = rig(&nominal());
        r.tick(STREAM, tick()).unwrap();
        assert_eq!(r.requested()[0].name, OBSERVE);
        assert_eq!(r.requested()[0].input, "{}");
        assert!(!r.requested()[0].journaled);
        assert_eq!(r.engine().next_timer_at(), Some(r.now() + CADENCE_MS));
    }

    #[test_id(tys8y79)]
    #[test]
    fn a_nominal_answer_says_the_line_once_and_the_next_idle_half_hour_says_nothing() {
        let mut r = rig(&nominal());
        r.tick(STREAM, tick()).unwrap();
        let said = |r: &TaskRig| r.requested().iter().filter(|q| q.name == PROMPT).count();
        assert_eq!(said(&r), 1);
        r.advance(CADENCE_MS).unwrap();
        r.advance(CADENCE_MS).unwrap();
        assert_eq!(said(&r), 1);
        assert_eq!(
            r.journaled().iter().filter(|e| e.kind.tag == STATE).count(),
            1
        );
        assert!(r
            .requested()
            .iter()
            .all(|q| [OBSERVE, PROMPT].contains(&q.name.as_str())));
    }

    #[test_id(t1azmf8)]
    #[test]
    fn a_prompt_that_failed_is_forgotten_so_the_next_nominal_sweep_says_it_again() {
        let answer = serde_json::to_string(&nominal()).unwrap();
        let mut r = TaskRig::new(1, WatchTower::new(config()).registration())
            .unwrap()
            .double(OBSERVE, move |_| Ok(answer.clone()))
            .double(PROMPT, |_| Err("broker down".into()));
        r.tick(STREAM, tick()).unwrap();
        let last = r
            .journaled()
            .into_iter()
            .rev()
            .find(|e| e.kind.tag == STATE)
            .unwrap();
        let carry: Carry = serde_json::from_str(&last.kind.body).unwrap();
        assert_eq!(carry.prompt, None);
        r.advance(CADENCE_MS).unwrap();
        assert_eq!(r.requested().iter().filter(|q| q.name == PROMPT).count(), 2);
    }

    #[test_id(te8p0nx)]
    #[test]
    fn a_failed_effect_other_than_the_prompt_changes_nothing() {
        let mut s = nominal();
        s.lapsed = vec!["a".into()];
        s.escalations = vec![finding(Some("r"), "t")];
        let answer = serde_json::to_string(&s).unwrap();
        let mut r = TaskRig::new(1, WatchTower::new(config()).registration())
            .unwrap()
            .double(OBSERVE, move |_| Ok(answer.clone()))
            .double(PROMPT, |_| Ok("said".into()))
            .double(LOG, |_| Ok(String::new()))
            .double(ALARM, |_| Err("store down".into()));
        r.tick(STREAM, tick()).unwrap();
        let state = r.journaled().iter().filter(|e| e.kind.tag == STATE).count();
        assert_eq!(
            state, 1,
            "only the decide's own carry, none from the failed alarm"
        );
    }

    #[test_id(tbjloyc)]
    #[test]
    fn an_answer_with_an_escalation_requests_the_prompt_the_log_and_the_alarm_in_that_order() {
        let mut s = nominal();
        s.lapsed = vec!["a".into()];
        s.escalations = vec![finding(Some("r"), "t")];
        let mut r = rig(&s);
        r.tick(STREAM, tick()).unwrap();
        let names: Vec<_> = r.requested().iter().map(|q| q.name.as_str()).collect();
        assert_eq!(names, [OBSERVE, PROMPT, LOG, ALARM]);
        assert!(r.refused().is_empty());
    }
}
