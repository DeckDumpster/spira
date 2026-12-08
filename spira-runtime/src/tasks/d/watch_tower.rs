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
//! **Dropped:** the moot sweep (`escalate.rs:382-399`) is the same script `spira-moot-sweep-prod` runs every 15 min. It becomes [[asks-moot]] and is not repeated here.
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

use super::pattern;
use crate::watchers::{answered_effect, carried};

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
pub fn prompt(dial: &crate::compose::Dial, input: &str) -> Result<String, String> {
    let p: Prompt = serde_json::from_str(input).map_err(|e| format!("{PROMPT}: {e}"))?;
    let at = spira_config::vtime::now_epoch();
    let pass = if p.text.starts_with(NOMINAL) {
        Pass::Nominal { at }
    } else {
        Pass::Wanted { at, prompt: p.text }
    };
    dial.publisher(NAME)
        .and_then(|publisher| persona::say(&publisher, persona::OPS, &pass))
        .map_err(|e| format!("{PROMPT}: {e}"))?;
    if let Some(m) = &p.lapsed_now {
        let marker = watchtower::process::sweep_cfg()?.lapsed_marker();
        std::fs::write(&marker, format!("{m}\n"))
            .map_err(|e| format!("{}: {e}", marker.display()))?;
    }
    Ok(persona::OPS_TOPIC.to_string())
}

/// The ops sweep's wanted prompt reaches the broker.
pub fn declared() -> Vec<crate::compose::Declared> {
    use crate::compose::{run_with, Declared, Delivery};
    vec![Declared {
        delivers: Delivery::Topic {
            family: persona::OPS_TOPIC,
            sample: persona::OPS_TOPIC,
        },
        drive: |hosted, _| {
            let sweep = Prompt {
                text: "probe".into(),
                lapsed_now: None,
            };
            run_with(hosted, PROMPT, &sweep)
        },
    }]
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

#[cfg(test)]
mod tests {
    use super::*;

    fn nominal_with(streak: u64) -> Snapshot {
        Snapshot {
            snap_age_s: Some(1),
            failed_units: Some(vec![]),
            noverdict: [("spira-sp-x".to_string(), streak)].into(),
            ..Snapshot::default()
        }
    }

    #[test_id(t56fp6r)]
    #[test]
    fn the_earliest_due_names_the_reading_that_armed_it_and_a_past_time_arms_nothing() {
        let due = |at, reading: &str| watchtower::sweep::dues::Due {
            at,
            reading: reading.into(),
        };
        let snap = Snapshot {
            due_at: vec![
                due(9_000, "drain minutes"),
                due(5_000, "unsent hours"),
                due(100, "snapshot age"),
            ],
            ..Snapshot::default()
        };
        let armed = next_armed(&Carry::default(), &snap, 200_000).unwrap();
        assert_eq!(
            (armed.at_ms, armed.reading.as_str()),
            (5_000_000, "unsent hours")
        );
        assert_eq!(next_armed(&Carry::default(), &snap, 9_000_000), None);
    }

    #[test_id(tiqmzrp)]
    #[test]
    fn a_no_verdict_streak_below_the_escalation_bar_is_nominal_and_at_the_bar_is_not() {
        assert!(is_nominal(&nominal_with(2), 60, 3));
        assert!(!is_nominal(&nominal_with(3), 60, 3));
        assert!(
            is_nominal(&nominal_with(4), 60, 5),
            "the bar is the configured one, not a literal 3"
        );
    }

    #[test_id(t3ijuev)]
    #[test]
    fn each_lapse_stale_snapshot_drain_throttle_breach_slow_probe_or_failed_unit_makes_a_sweep_not_nominal(
    ) {
        let green = || nominal_with(0);
        assert!(is_nominal(&green(), 60, 3), "positive control");
        let broken = [
            Snapshot {
                lapsed: vec!["lapsed#0".into()],
                ..green()
            },
            Snapshot {
                lapsed_unknown: true,
                ..green()
            },
            Snapshot {
                snap_age_s: Some(60),
                ..green()
            },
            Snapshot {
                snap_age_s: None,
                ..green()
            },
            Snapshot {
                draining: true,
                ..green()
            },
            Snapshot {
                throttled: true,
                ..green()
            },
            Snapshot {
                disk_breach: true,
                ..green()
            },
            Snapshot {
                mem_breach: true,
                ..green()
            },
            Snapshot {
                cpu_breach: true,
                ..green()
            },
            Snapshot {
                slow_probes: vec!["gate".into()],
                ..green()
            },
            Snapshot {
                failed_units: Some(vec!["spira-x.service".into()]),
                ..green()
            },
            Snapshot {
                failed_units: None,
                ..green()
            },
        ];
        for (i, snap) in broken.iter().enumerate() {
            assert!(!is_nominal(snap, 60, 3), "case {i}");
        }
    }

    #[test_id(t3opu0c)]
    #[test]
    fn a_cpu_throttle_breach_across_two_passes_raises_its_alarm_from_the_sample_carried_and_writes_no_file(
    ) {
        use watchtower::cpu_throttle::{gather, summarize, Cfg as Throttle};
        let d = testkit::TempDir::new("wt-cpu-carried");
        let unit_dir = d.join("user.slice/a.service");
        std::fs::create_dir_all(&unit_dir).unwrap();
        let stat = |periods: u64, throttled: u64| {
            std::fs::write(
                unit_dir.join("cpu.stat"),
                format!("nr_periods {periods}\nnr_throttled {throttled}\n"),
            )
            .unwrap()
        };
        let manager = std::sync::Arc::new(runtime::units::ScriptedUnits::new(std::sync::Arc::new(
            runtime::ports::VirtualClock::new(0),
        )));
        manager.install_detail(runtime::units::UnitDetail {
            name: "a.service".into(),
            control_group: Some("/user.slice/a.service".into()),
            ..Default::default()
        }); // not a path: a cgroup path under the hierarchy root
        let throttle = Throttle {
            units: vec!["a.service".into()],
            warn_pct: 5,
            min_periods: 100,
            cgroup_root: d.path().to_string_lossy().into_owned(),
            manager,
        };
        let cfg = Config {
            start_timeout_s: 360,
            probe_timeout_s: 30,
            db: "db".into(),
            home_repo: "spira".into(),
            ask_label: "op-ask".into(),
            snap_stale_s: 300,
            noverdict_max: 3,
            queue_throttle_override: String::new(),
        };
        let pass = |carry: &Carry| {
            let (rows, samples) = gather(&throttle, &carry.cpu_throttle);
            let (breach, line) = summarize(&rows, 5);
            Snapshot {
                snap_age_s: Some(1),
                failed_units: Some(vec![]),
                cpu_throttle: samples,
                cpu_breach: breach,
                rendered: Some(line),
                ..Snapshot::default()
            }
        };
        let prompt_of = |acts: &[EffectSpec]| {
            acts.iter()
                .find(|a| a.name == PROMPT)
                .map(|a| serde_json::from_str::<Prompt>(&a.input).unwrap().text)
        };

        stat(1000, 0);
        let first = pass(&Carry::default());
        let (carry, acts) = decide(&Carry::default(), &first, 1_000_000, &cfg);
        assert!(
            !first.cpu_breach && prompt_of(&acts).unwrap().starts_with("SWEEP:NOMINAL"),
            "positive control: a first sight is nominal"
        );
        let carry: Carry = serde_json::from_str(&serde_json::to_string(&carry).unwrap()).unwrap();
        assert_eq!(
            carry.cpu_throttle, first.cpu_throttle,
            "the pass keeps its samples in the carry"
        );

        stat(2000, 500);
        let second = pass(&carry);
        let (_, acts) = decide(&carry, &second, 1_060_000, &cfg);
        assert!(
            second.cpu_breach,
            "the interval since the carried sample is over the warn share"
        );
        assert!(
            !prompt_of(&acts).unwrap().starts_with("SWEEP:NOMINAL"),
            "a breach is not a nominal sweep"
        );
        assert!(acts.iter().any(|a| a.name == LOG), "a breach is logged");
        assert_eq!(
            std::fs::read_dir(d.path())
                .unwrap()
                .flatten()
                .map(|e| e.file_name())
                .collect::<Vec<_>>(),
            ["user.slice"],
            "a pass writes no file"
        );
    }

    #[test_id(tsy1nlf)]
    #[test]
    fn a_nominal_sweep_the_broker_did_not_take_is_said_again_by_the_next_pass() {
        let config = Config {
            start_timeout_s: 360,
            probe_timeout_s: 30,
            db: "db".into(),
            home_repo: "spira".into(),
            ask_label: "op-ask".into(),
            snap_stale_s: 300,
            noverdict_max: 3,
            queue_throttle_override: String::new(),
        };
        let world = serde_json::to_string(&nominal_with(0)).unwrap();
        let said = std::sync::atomic::AtomicUsize::new(0);
        let mut rig = runtime::taskrig::TaskRig::new(1, WatchTower::new(config).registration())
            .unwrap()
            .double(OBSERVE, move |_| Ok(world.clone()))
            .double(PROMPT, move |_| {
                match said.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
                    0 => Err("the broker is unreachable".into()),
                    _ => Ok(String::new()),
                }
            });
        let (_, stream, kind) = WatchTower::boot();
        rig.tick(stream, kind).unwrap();
        for _ in 0..3 {
            rig.advance(CADENCE_MS).unwrap();
        }
        let asked = rig.requested().iter().filter(|q| q.name == PROMPT).count();
        assert_eq!(asked, 2, "said again once, then left alone once taken");
    }
}
