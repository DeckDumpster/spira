//! # sentinel-pass — contract
//!
//! Pattern P2 of [[scheduler-consolidation-2026-11-03]] (§1 row A `sentinel`). Today: `sentinel` with no
//! flag, the full pass `Sentinel::full` (`sentinel/src/pass.rs:445-532`). Paths are relative to
//! `spira-releases/current/`. CHECK 7 is not this task's: it hands off to [[sentinel-call]].
//!
//! **Code vs catalogue.** No `dwarf-launch` child exists (the call is [[sentinel-call]]'s
//! `systemd-run`); the pass *does* start a long leg the catalogue omits: CHECK 6 dispatches
//! `landing-pass land` as transient unit `spira-landing` (`dispatch.rs:238-300`), distinct from
//! the `landing-pass --pass` timer ([[landing]]). Also forks `strand check` (`pass.rs:575`),
//! the reflect leg (`judge.rs:82`) and `bash -c` lib.sh seams (`main.rs:62`, `holds.rs:113-119`).
//!
//! ## Tick
//!
//! Every 2 min, first at boot+180 s (`spira-sentinel-prod.timer`; the port arms the first pass at
//! boot+2 min, since a task row carries one cadence and no first-boot delay); single-flight (today oneshot,
//! `TimeoutStartSec=900`). Also woken by `unit.ran(spira-landing)` (CHECK 6's leg finished).
//! Budget warning at `SPIRA_SENTINEL_PASS_TARGET_SECS` (`pass.rs:541-549`) becomes the probe deadline.
//!
//! ## Observe — `sentinel-pass.observe` (probe, 15 s)
//!
//! | Field | Today (fork) | Contract source |
//! |---|---|---|
//! | `beads` (content: labels, deps, titles) | `bd list --all --limit 0` cached by `dolt_hashof_db()` fingerprint (`store.rs:119,261-279`) | `content list` over the S7 `LcClient` |
//! | `ready_raw` | `bd ready …` (`store.rs:75-97`) | S7b ready projection |
//! | `rows` (state, holds, holder, lease, stack) | `spira-lc list`, once per pass (`lifecycle.rs:156-190`) | `LcClient::list` |
//! | `plan_ready` | `spira-claim ready-count <scope,plan>` (`pass.rs:613-621`) | spira-claim library over the ready projection |
//! | `live` | `systemctl --user list-units spira-dwarf-*` (`pass.rs:624-655`) | `unit.facts` (S6) |
//! | `holder_alive[id]` | `hel holder-alive <id>` (`detect.rs:345-349`) | hel library `holder_alive` |
//! | `session_gone[holder]` | `spira_config::session::session_gone` (`lifecycle.rs:336`) | library, unchanged |
//! | `landing_status` | `$SPIRA_RUN/landing.status`, `landing.progress` (`dispatch.rs:177-236`) | the `landing` task's carried state / `unit.ran` body (unverified shape) |
//! | `landing_active` | `systemctl is-active spira-landing` (`dispatch.rs:58-71`) | `unit.facts` |
//! | `pilgrimages` | the epic check (`pass.rs:554-570`) | pilgrimage library verb |
//! | `strand` | `strand check` (`pass.rs:573-588`) | strand library `check` |
//! | `skew`, `world` | `release_skew` (`call.rs:467-485`) | library |
//! | `inference_last` | `$SPIRA_RUN/inference.cooldown` (`judge.rs:54-59`) | carried state |
//!
//! Before any CAS write the row is re-read live: `spira-lc show` (`lifecycle.rs:223-235`) → `LcClient::show`.
//!
//! ## Decide
//!
//! `decide(carry, snap) -> (carry, Vec<Act>)`, the checks in today's order (`pass.rs:486-523`):
//! CHECK 1 pilgrimages; 2 wait-hold + stale-lease reap (`wait_decisions`, `stale_leases`,
//! `lifecycle.rs:288-361`); 2b strand; 2c inconsistent rows, detect only (`lifecycle.rs:386-400`);
//! 2d stale ask holds, stack conflicts, starvation (`holds.rs:122-154`); 3 recompute-blocked when
//! starved (`pass.rs:591-607`); 6 landing dispatch (`dispatch.rs:177-300`);
//! 3b queue waiters (`waiters.rs:120-215`); 3c open children (`open_children.rs:116`), red trackers
//! (`red_trackers.rs:34-52`); 7 → `call.wanted`; 8 judgement (`judge.rs:47-95`, `should_judge`).
//! Carry: `inference_last`, `land_escalated_at` (`dispatch.rs:141-145`), `roster_warned`
//! (`pass.rs:658-684`), `starved_asked`, `recomputed`. Fixtures: `sentinel/src/tests.rs` (1,310 lines) and each module's tests.
//!
//! ## Act
//!
//! | Effect | Class | Deadline | Idempotency key | Refuses |
//! |---|---|---|---|---|
//! | `sentinel-pass.lc_event` (`spira-lc event bead <id> --expect <state> --version <v>`, `lifecycle.rs:238-285`): HolderDead, Hold/Unhold wait, AskWithdrawn | store | 5 s | `(id, version, kind)` | CAS mismatch (rc 3, normal race); row moved since snapshot (`lifecycle.rs:327`) |
//! | `sentinel-pass.lc_hold` / `.lc_unhold` (`waiters.rs:88-118`) | store | 5 s | `(id, kind)` | — (fire-and-forget today) |
//! | `sentinel-pass.lc_fact` (`spira-lc fact add … reclaimed`, `lifecycle.rs:368-383`) | store | 5 s | `(id, kind, cause, pass)` | — |
//! | `sentinel-pass.lc_close` (`lifecycle_row::close_with`, `red_trackers.rs:46`) | store | 5 s | id | non-terminal fixes |
//! | `sentinel-pass.content_label` / `.content_note` (bd `label add/remove`, `note`: `holds.rs:137`, `open_children.rs:161-172`, `waiters.rs:153-215`, `lifecycle.rs:355`) | store | 5 s | `(id, label, op)` / `(id, note-hash)` | — |
//! | `sentinel-pass.recompute_blocked` (`bd recompute-blocked`, `pass.rs:600`) | store | 30 s (unverified) | pass id | not starved; inputs unchanged since the last recompute |
//! | `sentinel-pass.stop_holder` (`hel stop-holder`, `lifecycle.rs:364-366`) | unit (`unit.stop`) | 30 s | bead id | holder still alive after stop → no reclaim |
//! | `sentinel-pass.stop_doomed` (`dwarf::stop::request`) | store | 5 s | `(bead, prereq, tip)` | row no longer WORKING on that stack; stop already pending |
//! | `sentinel-pass.landing_start` (`unit.start` of `spira-landing` → `landing-pass land`, `RuntimeMaxSec=SPIRA_LAND_MAXSEC`, `dispatch.rs:241-290`) | unit | 10 s | unit name `SPIRA_LAND_UNIT` | already active; skew |
//! | `sentinel-pass.strand` (`pass.rs:575`) | store | 30 s (unverified) | pass id | — |
//! | `sentinel-pass.pilgrimage_close` (`pass.rs:555`) | store | 30 s (unverified) | pass id | — |
//! | `sentinel-pass.ask` (`mail send concierge --kind question`, `pass.rs:258-293`; land escalation `dispatch.rs:135-163`) | store | 5 s | subject; refused while an open ask carries it (`pass.rs:300-327`) | cooldown `SPIRA_LAND_ESCALATE_EVERY` |
//! | `sentinel-pass.incident_event` (lib.sh `event` seam: `queue.starved`, `holds.rs:113-119`) | store | 5 s | `(kind, target, title)` | already asked while the finding stands |
//! | `sentinel-pass.reflect` (`unit.start` of the reflect leg over the ids, `judge.rs:76-92`) | unit | 10 s | cooldown window | in cooldown; progressed > 0 |
//! | `sentinel-pass.phase_metric` (`tsd-write --family sentinel-phase`, `pass.rs:177-207`) | host (in-process otel) | 1 s | `(pass, check)` | — |
//! | `sentinel-pass.alarm` (an incident raised or its held references cleared, for the checks that left the probe as deciders) | store | 30 s | `(reference, now)` | the intake's own state says the reference is not due |
//! | `sentinel-pass.condition` (a host check's standing condition raised unless an unfinished bead holds it, or cleared with the beads that held it) | store | 30 s | `(reference, now)` | an unfinished bead already holds it |
//! | `sentinel-pass.unit_restart` (sccache-wedge-check's server restart) | unit | 30 s | `(unit, now)` | — |
//! | `sentinel-pass.sccache_note` (the gate-death ledger's sccache line) | host | 30 s | `(health, now)` | a line of the same health within the ledger's sample interval |
//! | `sentinel-pass.deploy` (deploy-fault-check's retry, or the clear of a marker the release in force carries) | host | the build timeout | `(repo, head, now)` | another activation holds the lock; the marker names another head |
//! | `sentinel-pass.host_section` (the pressure band and the host section published) | host | 30 s | now | — |
//! | `sentinel-pass.throttle` (the queue throttle's stamp written or removed, its topic said) | host | 30 s | `(engage or lift, now)` | — |
//! | emits `call.wanted` to [[sentinel-call]] | — (Emit) | — | pass id | — |
//!
//! ## States
//!
//! `idle → observing → deciding → acting → [awaiting_landing] → idle`.
//!
//! | State × event | → |
//! |---|---|
//! | idle × tick / `unit.ran(spira-landing)` | observing |
//! | observing × probe ok | deciding |
//! | observing × probe failed (bd unreadable, `pass.rs:421-426`) | idle, loud once; `rows` unreadable → no lifecycle decision (`lifecycle.rs:192-199`) |
//! | deciding × acts=∅ | idle |
//! | deciding × acts | acting |
//! | acting × all outcomes, no landing started | idle |
//! | acting × `landing_start` ok | awaiting_landing |
//! | awaiting_landing × `unit.ran(spira-landing)` | observing (reads its status) |
//! | awaiting_landing × tick | observing (landing stays in flight; not re-started) |
//! | any × tick while observing/acting | unchanged (single-flight) |
//!
//! ## Silence
//!
//! No starvation, no stale lease, no label change, landing already in flight: the probe only.
//! The `state: open=… plan_ready=…` line (`pass.rs:463-472`) becomes a status field (S13), not a journal row.
//!
//! ## Replaces
//!
//! `spira-sentinel-prod.service`/`.timer`, `world guard`; ~280 children/pass: `bd` (list, ready, sql,
//! label, note, close, recompute-blocked), `spira-lc` (list, show, event, fact, hold, unhold),
//! `spira-claim ready-count`, `hel holder-alive/stop-holder`, `systemctl`, `systemd-run`, `tsd-write`,
//! the epic check, `strand`, the reflect leg, `mail`, `bash -c lib.sh` (probe +
//! seams). Keys (`cfg.rs:224-247,425-476`): `SPIRA_RUN`, `SPIRA_DB`, `SPIRA_SCOPE_LABEL`,
//! `SPIRA_ASK_LABEL`, `SPIRA_NO_LOOP_LABEL`, `SPIRA_QUEUE_WAIT_LABEL`, `SPIRA_OPEN_CHILDREN_LABEL`,
//! `SPIRA_RED_TRACKER_LABEL`, `SPIRA_WORK_CLOSE_TYPES`, `SPIRA_RECLAIM_GRACE_SECS`, `SPIRA_LAND_MAXSEC`,
//! `SPIRA_LAND_UNIT`, `SPIRA_LAND_STALE`, `SPIRA_LAND_ESCALATE_EVERY`, `SPIRA_INFERENCE_EVERY`,
//! `SPIRA_SENTINEL_PASS_TARGET_SECS`, `SPIRA_SKIP_RECLAIM`, `SPIRA_REPO_MAP`, `SPIRA_GH`, `SPIRA_BATCH_MAXPAR`.
//!
//! ## The port
//!
//! Every check of the pass, in today's order, over the sentinel library's pure entries:
//! CHECK 1 (`sentinel::pilgrimage`: the label-scoped epics of the
//! content rows, a live unlanded push-mode child branch read in the probe defers, the marker is
//! the carry's `announced`, dropped when the epic grows or its close fails); CHECK 2's reaper
//! (`sentinel::checks::stale_leases`: a live holder is stopped and reclaimed on a later pass, a
//! dead one reclaimed now); 2b (strand's classification in the probe, `strand check` in-process
//! as the act when anything is stranded); 2c (`checks::inconsistent`, detect only: the carry's
//! `inconsistent`, journaled when it changes); 2d (`pass_checks::stale_ask_holds`, the
//! `AskWithdrawn` event and the ask label off; `stale_conflicts` and `starvation` as
//! `queue.starved` events, each asked for once while it stands: the carry's `starved_asked`);
//! 3 (`should_recompute`, once per change of its inputs: the carry's `recomputed`); 6 (the landing leg as a unit under
//! `landing_props` — `RuntimeMaxSec=SPIRA_LAND_MAXSEC`, output appended to `landing.log`, as
//! `systemd-run` started it — matched back by `UnitRan::key_for`); 3b (queue waiters); 3c (`open_children` over the claimable rows in scope plus the
//! claim's ready answer, `landed_red_trackers` closed); 7's hand-off; and 8
//! (`should_judge` with the carry's cooldown, the leg `spira-runtime reflect <ids>`, in
//! `sentinel::reflect`, started as a unit appending to `reflect.log`).
//! CHECK 2d's starvation and CHECK 8 leave out work `hold_review::parked_until` calls parked.
//!
//! The label and note writes go through the store's doors; `recompute-blocked`
//! has no door yet, so CHECK 3's act refuses naming the verb rather than fork bd. CHECK 1's
//! subscribers are `SPIRA_DEFAULT_WATCHERS` (else the operator): the per-epic `spira.watch.*`
//! keys lived in bd's kv, which the store does not serve, so an epic silenced there is not
//! silenced here.
//!
//! ## Reverse
//!
//! Release rollback restores the unit; or `Observe` mode: every effect above is journaled
//! `effect.shadowed`, CHECK 2's reap included, and the old timer is re-enabled by hand.
//!

use crate::Host;
use std::collections::{BTreeMap, HashSet};

use cockpit_collect::probes::inputs::Inputs;
use runtime::event::*;
use runtime::units::{self, UnitRan, UNIT_RAN};
use serde::{Deserialize, Serialize};
use spira_config::fact_kind::{self, FactKind};
use spira_config::git_refs;
use spira_store::lc_call::{LcClient, ThreadReads};

use crate::held_inputs::{held_registry, stamp};
use crate::hold_review;
use crate::sentinel_call::{self, ReadAt};
use crate::view_reads;
use task_kernel::shape::{self as kit, Act, Shape};

pub const NAME: &str = task_kernel::answers::SENTINEL_PASS;
pub const STREAM: &str = "task.sentinel-pass";
pub const TICK: EventKindTag = "sentinel-pass.tick";
pub const STATE: EventKindTag = "sentinel-pass.state";
/// CHECK 7's hand-off to [`crate::sentinel_call`], emitted instead of running the call.
pub const CALL_WANTED: EventKindTag = crate::sentinel_call::CALL_WANTED;
/// The landing leg CHECK 6 starts as a transient unit: its key under the naming rule.
pub const LANDING_UNIT: &str = "spira-landing";
pub const LANDING_KEY: &str = "landing";
/// The unit the landing leg runs as: [`NAME`] and [`LANDING_KEY`] under the naming rule.
pub use task_kernel::shape::LANDING_RUN_UNIT;
pub const OBSERVE: &str = "sentinel-pass.observe";
pub const LC_EVENT: &str = "sentinel-pass.lc_event";
pub const LC_HOLD: &str = "sentinel-pass.lc_hold";
pub const LC_UNHOLD: &str = "sentinel-pass.lc_unhold";
pub const LC_FACT: &str = "sentinel-pass.lc_fact";
pub const LC_CLOSE: &str = "sentinel-pass.lc_close";
pub const CONTENT_LABEL: &str = "sentinel-pass.content_label";
pub const CONTENT_NOTE: &str = "sentinel-pass.content_note";
pub const RECOMPUTE_BLOCKED: &str = "sentinel-pass.recompute_blocked";
pub const STOP_HOLDER: &str = "sentinel-pass.stop_holder";
pub const STOP_DOOMED: &str = "sentinel-pass.stop_doomed";
pub const LANDING_START: &str = "sentinel-pass.landing_start";
pub const STRAND: &str = "sentinel-pass.strand";
pub const PILGRIMAGE_CLOSE: &str = "sentinel-pass.pilgrimage_close";
pub const ASK: &str = "sentinel-pass.ask";
pub const INCIDENT_EVENT: &str = "sentinel-pass.incident_event";
pub const REFLECT: &str = "sentinel-pass.reflect";
pub const PHASE_METRIC: &str = "sentinel-pass.phase_metric";
pub const ALARM: &str = deciders::sentinel_wire::ALARM;
pub const THROTTLE: &str = deciders::sentinel_wire::THROTTLE;
pub const CONDITION: &str = deciders::host_checks_wire::CONDITION;
pub const UNIT_RESTART: &str = deciders::host_checks_wire::UNIT_RESTART;
pub const SCCACHE_NOTE: &str = deciders::host_checks_wire::SCCACHE_NOTE;
pub const DEPLOY: &str = deciders::host_checks_wire::DEPLOY;
pub const HOST_SECTION: &str = deciders::host_checks_wire::HOST_SECTION;

/// `OnUnitActiveSec=2min`. The task row has no first-boot delay, so the old timer's
/// `OnBootSec=180s` is not modelled: the boot tick arms the first pass one cadence later.
pub const CADENCE_MS: u64 = 120_000;
/// The pass budget (`SPIRA_SENTINEL_PASS_TARGET_SECS`, 60 s) is the probe deadline: the probe also runs
/// CHECK 2b's strand classification.
pub const OBSERVE_DEADLINE_MS: u64 = 60_000;

pub const ACTS: &[(&str, u64)] = &[
    (LC_EVENT, 5_000),
    (LC_HOLD, 5_000),
    (LC_UNHOLD, 5_000),
    (LC_FACT, 5_000),
    (LC_CLOSE, 5_000),
    (CONTENT_LABEL, 5_000),
    (CONTENT_NOTE, 5_000),
    (RECOMPUTE_BLOCKED, 30_000),
    (STOP_HOLDER, 30_000),
    (STOP_DOOMED, 5_000),
    (LANDING_START, 10_000),
    (STRAND, 30_000),
    (PILGRIMAGE_CLOSE, 30_000),
    (ASK, 5_000),
    (INCIDENT_EVENT, 5_000),
    (REFLECT, 10_000),
    (PHASE_METRIC, 1_000),
    (ALARM, deciders::sentinel_wire::ACT_DEADLINE_MS),
    (THROTTLE, deciders::sentinel_wire::ACT_DEADLINE_MS),
    (CONDITION, deciders::sentinel_wire::ACT_DEADLINE_MS),
    (UNIT_RESTART, deciders::sentinel_wire::ACT_DEADLINE_MS),
    (SCCACHE_NOTE, deciders::sentinel_wire::ACT_DEADLINE_MS),
    (DEPLOY, deciders::host_checks_wire::DEPLOY_DEADLINE_MS),
    (HOST_SECTION, deciders::sentinel_wire::ACT_DEADLINE_MS),
];
/// Hand-offs decide returns as acts that are emitted, not run: CHECK 7 wants a call.
pub const EMITS: &[EventKindTag] = &[CALL_WANTED];
pub const EFFECTS: &[&str] = &[
    OBSERVE,
    LC_EVENT,
    LC_HOLD,
    LC_UNHOLD,
    LC_FACT,
    LC_CLOSE,
    CONTENT_LABEL,
    CONTENT_NOTE,
    RECOMPUTE_BLOCKED,
    STOP_HOLDER,
    STOP_DOOMED,
    LANDING_START,
    STRAND,
    PILGRIMAGE_CLOSE,
    ASK,
    INCIDENT_EVENT,
    REFLECT,
    PHASE_METRIC,
    ALARM,
    THROTTLE,
    CONDITION,
    UNIT_RESTART,
    SCCACHE_NOTE,
    DEPLOY,
    HOST_SECTION,
];
pub const KEYS: &[&str] = &[
    "SPIRA_RUN",
    "SPIRA_DB",
    "SPIRA_SCOPE_LABEL",
    "SPIRA_ASK_LABEL",
    "SPIRA_NO_LOOP_LABEL",
    "SPIRA_QUEUE_WAIT_LABEL",
    "SPIRA_OPEN_CHILDREN_LABEL",
    "SPIRA_RED_TRACKER_LABEL",
    "SPIRA_WORK_CLOSE_TYPES",
    "SPIRA_RECLAIM_GRACE_SECS",
    "SPIRA_LAND_MAXSEC",
    "SPIRA_LANDING_LOG_CAP_MB",
    "SPIRA_LANDING_LOG_KEEP",
    "SPIRA_LAND_STALE",
    "SPIRA_LAND_ESCALATE_EVERY",
    "SPIRA_REPO_MAP",
    "SPIRA_GH",
    "SPIRA_BATCH_MAXPAR",
    "SPIRA_OPERATOR_ACTOR",
];
pub const UNREGISTERED: &[&str] = &[
    "SPIRA_LAND_UNIT",
    "SPIRA_INFERENCE_EVERY",
    "SPIRA_SENTINEL_PASS_TARGET_SECS",
    "SPIRA_SKIP_RECLAIM",
    "SPIRA_EPIC_LABELS",
    "SPIRA_DEFAULT_WATCHERS",
];

pub const SHAPE: Shape = Shape {
    name: NAME,
    stream: STREAM,
    tick: TICK,
    state: STATE,
    observe: OBSERVE,
    observe_deadline_ms: OBSERVE_DEADLINE_MS,
};

/// One bead's content row: labels, `blocks` dependencies, title, its type and its parents.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bead {
    pub id: String,
    pub title: String,
    pub labels: Vec<String>,
    pub deps: Vec<String>,
    pub status: String,
    /// `issue_type`: an `epic` is CHECK 1's, an `epic`/`event` is never plan work.
    #[serde(default)]
    pub kind: String,
    /// Its parents, by the row's `parent` and its `parent-child` dependencies (CHECK 1, 3c).
    #[serde(default)]
    pub parents: Vec<String>,
}

/// One lifecycle row: state, holds, holder, lease, stack, and the CAS version.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LifecycleRow {
    pub id: String,
    pub state: String,
    pub version: u64,
    pub holds: Vec<String>,
    pub holder: Option<String>,
    pub lease_until_ms: Option<u64>,
    pub stack: Vec<String>,
    /// The hold's reason, its last update and the recorded tip (CHECK 2d, 3c).
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub updated_at_ms: Option<u64>,
    #[serde(default)]
    pub tip: Option<String>,
    /// Each prerequisite the row is stacked on, with the tip it was stacked at.
    #[serde(default)]
    pub stack_tips: std::collections::BTreeMap<String, String>,
    /// A round or gate found this row's tip red.
    #[serde(default)]
    pub known_red: bool,
    /// The session that reserved the row for a directed claim.
    #[serde(default)]
    pub takeover_owner: Option<String>,
    /// The detail the row's manual hold was raised with.
    #[serde(default)]
    pub hold_review: Option<String>,
}

/// The landing leg's last status, as its `unit.ran` body or the `landing` task's carry reports it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LandingStatus {
    pub status: String,
    pub progress_at_ms: Option<u64>,
}

/// The labels the checks read, as pinned (`SPIRA_QUEUE_WAIT_LABEL`). No default spelling: an
/// unpinned label is empty, and a check whose label is empty does not run.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Labels {
    pub queue_wait: String,
    /// `SPIRA_ASK_LABEL` (CHECK 2d), `SPIRA_SCOPE_LABEL` (the plan and the scoped ready set),
    /// `SPIRA_OPEN_CHILDREN_LABEL` and `SPIRA_RED_TRACKER_LABEL` (CHECK 3c).
    pub ask: String,
    pub scope: String,
    pub open_children: String,
    pub red_tracker: String,
    /// `SPIRA_EPIC_LABELS`, AND-scoped: CHECK 1's partition.
    pub epics: Vec<String>,
}

/// The observe snapshot. `beads` or `rows` that could not be read are `None`: no lifecycle
/// decision rests on them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Snapshot {
    pub beads: Option<Vec<Bead>>,
    pub ready_raw: Vec<String>,
    pub rows: Option<Vec<LifecycleRow>>,
    /// REWORK items whose gate red was judged under a deny list no longer in force.
    pub rejudge: Vec<String>,
    /// When the next deny-list row lapses, unix ms, while a REWORK red could be overturned by it.
    pub deny_expiry_ms: Option<u64>,
    pub plan_ready: Option<u32>,
    pub live: Vec<String>,
    pub holder_alive: BTreeMap<String, bool>,
    pub session_gone: BTreeMap<String, bool>,
    pub landing_status: Option<LandingStatus>,
    pub landing_active: bool,
    pub pilgrimages: Vec<String>,
    pub strand: Vec<String>,
    /// When a diagnosis a stranded row waits on lapses, unix ms.
    pub diagnosis_lapse_ms: Option<u64>,
    pub skew: Option<String>,
    pub world_running: bool,
    pub now_ms: u64,
    /// `SPIRA_RECLAIM_GRACE_SECS`, as pinned.
    pub reclaim_grace_secs: u64,
    /// `SPIRA_SKIP_RECLAIM=1`: the reaper is off.
    pub skip_reclaim: bool,
    /// `SPIRA_LAND_MAXSEC`, as pinned: the landing leg's `RuntimeMaxSec`.
    pub land_maxsec: u64,
    /// `SPIRA_LANDING_LOG_CAP_MB` and `SPIRA_LANDING_LOG_KEEP`, as pinned: the landing log's rotation.
    pub land_log_cap_mb: u64,
    pub land_log_keep: u64,
    /// Seconds since the landing unit's last run ended; `None` when none is known to have.
    pub land_age_secs: Option<u64>,
    /// `SPIRA_LAND_STALE`, as pinned: the age past which a leg that is not running is an escalation.
    pub land_stale_secs: u64,
    /// `SPIRA_LAND_ESCALATE_EVERY`, as pinned: the floor between two land escalations.
    pub land_escalate_every_secs: u64,
    /// The last lines of `$SPIRA_RUN/landing.log`, quoted in the escalation.
    pub land_log_tail: String,
    pub labels: Labels,
    /// CHECK 1: each epic's children whose push-mode branch is live and not LANDED in the
    /// lifecycle record (`spira/<child>` in `<repo>`), for the complete epics only.
    pub unlanded: BTreeMap<String, Vec<String>>,
    /// CHECK 1: who a completion is announced to (`SPIRA_DEFAULT_WATCHERS`, else the operator).
    pub watchers: Vec<String>,
    /// CHECK 2d: each repository an unmapped-repo ask hold waits on, and whether it resolves now.
    pub repo_resolves: BTreeMap<String, bool>,
    /// CHECK 2d: each prerequisite's stack-conflict marker, (recorded tip, age in seconds).
    pub conflict_markers: BTreeMap<String, (String, u64)>,
    /// CHECK 8: `SPIRA_INFERENCE_EVERY`, the judgement cooldown in seconds.
    pub inference_every_secs: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    #[default]
    Idle,
    Observing,
    Deciding,
    Acting,
    AwaitingLanding,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Trigger {
    Tick,
    /// `unit.ran(spira-landing)`.
    LandingRan,
    /// `unit.ran` for any other unit.
    OtherUnitRan,
    ProbeOk,
    ProbeFailed,
    NoActs,
    Acts,
    AllDoneNoLanding,
    LandingStarted,
}

pub static TABLE: &[(State, Trigger, State)] = &[
    (State::Idle, Trigger::Tick, State::Observing),
    (State::Idle, Trigger::LandingRan, State::Observing),
    (State::Observing, Trigger::ProbeOk, State::Deciding),
    (State::Observing, Trigger::ProbeFailed, State::Idle),
    (State::Observing, Trigger::Tick, State::Observing),
    (State::Deciding, Trigger::NoActs, State::Idle),
    (State::Deciding, Trigger::Acts, State::Acting),
    (State::Acting, Trigger::AllDoneNoLanding, State::Idle),
    (
        State::Acting,
        Trigger::LandingStarted,
        State::AwaitingLanding,
    ),
    (
        State::AwaitingLanding,
        Trigger::LandingRan,
        State::Observing,
    ),
    (State::AwaitingLanding, Trigger::Tick, State::Observing),
    (
        State::AwaitingLanding,
        Trigger::OtherUnitRan,
        State::AwaitingLanding,
    ),
];

/// A `queue.starved` finding as it is remembered: what must differ for it to be asked for again.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    pub kind: String,
    pub target: String,
    /// The title without anything that changes while the finding stands, such as a marker's age.
    pub subject: String,
}

/// Carried between passes: the machine, the judgement cooldown, the land escalation, and what
/// has already been said or asked for.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub state: State,
    pub inference_last_ms: Option<u64>,
    pub land_escalated_at_ms: Option<u64>,
    pub roster_warned: Vec<String>,
    /// CHECK 1's completion markers (`spira.landed.<epic>` in the script's kv): an epic is
    /// announced once, and a marker is dropped when the epic grows again or its close failed.
    pub announced: Vec<String>,
    /// CHECK 2c's last finding: rows whose holder and state disagree, recorded when it changes.
    pub inconsistent: Vec<String>,
    /// CHECK 2d's standing findings already asked for; one that goes is dropped.
    pub starved_asked: Vec<Finding>,
    /// CHECK 3's `(plan_ready, plan_inprog, open plan beads)` at the last recompute, dropped
    /// when the plan is read as no longer starved.
    pub recomputed: Option<(usize, usize, usize)>,
}

pub fn step(state: State, event: Trigger) -> Result<State, String> {
    TABLE
        .iter()
        .find(|(s, e, _)| *s == state && *e == event)
        .map(|(_, _, to)| *to)
        .ok_or_else(|| format!("{NAME}: {event:?} is not a move from state {state:?}"))
}

/// A row as the sentinel's checks read it, in the machine's own words (`WORKING` is the leased state).
fn lc_row(r: &LifecycleRow) -> sentinel::model::LcRow {
    sentinel::model::LcRow {
        bead_id: r.id.clone(),
        state: r.state.clone(),
        holder: r.holder.clone(),
        lease_until: r.lease_until_ms.map(|ms| (ms / 1000) as i64),
        holds: r.holds.clone(),
        stack: r.stack.clone(),
        version: Some(r.version.to_string()),
        tip: r.tip.clone(),
        reason: r.reason.clone(),
        updated_at: r.updated_at_ms.map(|ms| (ms / 1000) as i64),
        stack_tips: r.stack_tips.clone(),
        known_red: r.known_red,
        takeover_owner: r.takeover_owner.clone(),
    }
}

/// The epoch second until which `r` is deliberately parked at `now`.
fn parked_until(r: &LifecycleRow, now: i64) -> Option<i64> {
    hold_review::parked_until(
        &r.holds,
        r.reason.as_deref().unwrap_or_default(),
        r.hold_review.as_deref(),
        now as f64,
    )
}

fn model_bead(b: &Bead) -> sentinel::model::Bead {
    let dep = |t: &String, kind: &str| sentinel::model::Dep {
        depends_on_id: Some(t.clone()),
        r#type: Some(kind.into()),
        ..sentinel::model::Dep::default()
    };
    sentinel::model::Bead {
        id: b.id.clone(),
        title: Some(b.title.clone()),
        status: b.status.clone(),
        issue_type: (!b.kind.is_empty()).then(|| b.kind.clone()),
        labels: b.labels.clone(),
        dependencies: b
            .deps
            .iter()
            .map(|d| dep(d, "blocks"))
            .chain(b.parents.iter().map(|p| dep(p, "parent-child")))
            .collect(),
        ..sentinel::model::Bead::default()
    }
}

/// The plan labels (`<scope,>plan`) CHECK 3, 7 and 8 count.
fn plan_labels(labels: &Labels) -> Vec<String> {
    let mut out: Vec<String> = labels
        .scope
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    out.push("plan".into());
    out
}

/// What a store write's runner is handed.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Write {
    pub id: String,
    pub expect: String,
    pub version: u64,
    pub kind: String,
    pub cause: String,
    pub label: String,
    pub op: String,
    pub text: String,
    /// The landing leg's `RuntimeMaxSec`, in seconds.
    #[serde(default)]
    pub max_secs: u64,
    /// The landing log's rotation: size cap in megabytes, and files kept counting the live one.
    #[serde(default)]
    pub log_cap_mb: u64,
    #[serde(default)]
    pub log_keep: u64,
    /// CHECK 1's notice and CHECK 2d's event title.
    #[serde(default)]
    pub subject: String,
    /// CHECK 1: the addresses a completion is delivered to.
    #[serde(default)]
    pub subscribers: Vec<String>,
    /// CHECK 1: the epic's child count.
    #[serde(default)]
    pub total: usize,
    /// CHECK 8: the open plan beads judgement is shown.
    #[serde(default)]
    pub ids: Vec<String>,
}

fn act(effect: &str, key: impl Into<String>, w: Write) -> Act {
    Act::new(effect, key).with_input(serde_json::to_string(&w).unwrap_or_default())
}

/// The acts that are progress for CHECK 8: a reclaim, a withdrawn hold, a close, strand's fix. A
/// recompute is not: the old pass counted it only once it freed a bead, which decide cannot know.
fn progress(acts: &[Act]) -> u32 {
    acts.iter()
        .filter(|a| {
            matches!(
                a.effect.as_str(),
                LC_EVENT | PILGRIMAGE_CLOSE | STRAND | LC_CLOSE
            )
        })
        .count() as u32
}

/// CHECK 1: each complete epic of the partition announced and closed
/// once; a marker dropped when its epic grew again.
fn check1(next: &mut Carry, beads: &[sentinel::model::Bead], snap: &Snapshot, acts: &mut Vec<Act>) {
    use sentinel::pilgrimage::{self, Step};
    let state = |id: &str| {
        snap.rows
            .iter()
            .flatten()
            .find(|r| r.id == id)
            .map(|r| r.state.clone())
    };
    let epics = pilgrimage::epics(beads, &snap.labels.epics, &state);
    let announced: std::collections::BTreeSet<String> = next.announced.iter().cloned().collect();
    for step in pilgrimage::check(&epics, &announced, &snap.unlanded, &|_| {
        snap.watchers.clone()
    }) {
        match step {
            Step::Reopened { id } => next.announced.retain(|a| *a != id),
            Step::Deferred { .. } => {}
            Step::Complete {
                id,
                subject,
                body,
                total,
                subscribers,
            } => {
                next.announced.push(id.clone());
                acts.push(act(
                    PILGRIMAGE_CLOSE,
                    &id,
                    Write {
                        id: id.clone(),
                        subject,
                        text: body,
                        total,
                        subscribers,
                        ..Write::default()
                    },
                ));
            }
        }
    }
}

/// CHECK 2: a live holder is stopped first, and never reclaimed in the pass that stops it.
fn check2(
    rows: &[LifecycleRow],
    lc: &[sentinel::model::LcRow],
    snap: &Snapshot,
    now: i64,
    acts: &mut Vec<Act>,
) {
    let alive = |id: &str| snap.holder_alive.get(id).copied().unwrap_or(false);
    let gone = |h: &str| snap.session_gone.get(h).copied().unwrap_or(false);
    for (id, ago) in
        sentinel::checks::stale_leases(lc, now, snap.reclaim_grace_secs as i64, alive, gone)
    {
        if alive(&id) {
            acts.push(act(
                STOP_HOLDER,
                &id,
                Write {
                    id: id.clone(),
                    ..Write::default()
                },
            ));
            continue;
        }
        let Some(row) = rows.iter().find(|r| r.id == id) else {
            continue;
        };
        let expect = lc_row(row).state;
        acts.push(act(
            LC_EVENT,
            format!("{id}:{}:HolderDead", row.version),
            Write {
                id: id.clone(),
                expect,
                version: row.version,
                kind: sentinel::lifecycle_events::HOLDER_DEAD.into(),
                ..Write::default()
            },
        ));
        acts.push(act(
            LC_FACT,
            format!("{id}:reclaimed:stale-lease:{now}"),
            Write {
                id: id.clone(),
                kind: fact_kind::RECLAIMED.as_str().into(),
                cause: "stale-lease".into(),
                ..Write::default()
            },
        ));
        let text = if ago > 0 {
            format!("Reclaimed by CHECK 2: in_progress with a lease that expired {}m ago and was never released.", ago / 60)
        } else {
            "Reclaimed by CHECK 2: the holder's session is gone and never released the claim."
                .to_string()
        };
        acts.push(act(
            CONTENT_NOTE,
            format!("{id}:{}", text.len()),
            Write {
                id,
                text,
                ..Write::default()
            },
        ));
    }
}

/// A takeover whose owner's session is gone ends, with a note saying so.
fn check2_takeovers(rows: &[LifecycleRow], snap: &Snapshot, acts: &mut Vec<Act>) {
    for row in rows {
        let Some(owner) = row
            .takeover_owner
            .as_ref()
            .filter(|o| snap.session_gone.get(*o).copied().unwrap_or(false))
        else {
            continue;
        };
        let kind = serde_json::json!({ "TakeoverEnd": { "owner": owner } }).to_string();
        let id = row.id.clone();
        acts.push(act(
            LC_EVENT,
            format!("{id}:{}:TakeoverEnd", row.version),
            Write {
                id: id.clone(),
                expect: lc_row(row).state,
                version: row.version,
                kind,
                ..Write::default()
            },
        ));
        let text = format!("Takeover ended by CHECK 2: its owner {owner} is gone, so the bead is open to undirected claims again.");
        acts.push(act(
            CONTENT_NOTE,
            format!("{id}:takeover-end:{}", row.version),
            Write {
                id,
                text,
                ..Write::default()
            },
        ));
    }
}

/// A builder stacked on a tip a round or gate found red is stopped, its branch kept.
fn check2_doomed(lc: &[sentinel::model::LcRow], acts: &mut Vec<Act>) {
    for (id, prereq, tip) in sentinel::pass_checks::doomed(lc) {
        let text =
            format!("stopped: stacked on {prereq} at {tip}, which a round or gate found red");
        acts.push(act(
            STOP_DOOMED,
            format!("{id}:{prereq}:{tip}"),
            Write {
                id,
                label: prereq,
                cause: tip,
                text,
                ..Write::default()
            },
        ));
    }
}

/// `lib.sh spira_event`'s act: one incident event line. `cause` carries the
/// finding's remembered subject, so a failed effect can be forgotten.
fn event(f: &Finding, title: &str, detail: &str) -> Act {
    act(
        INCIDENT_EVENT,
        format!("{}:{}:{title}", f.kind, f.target),
        Write {
            kind: f.kind.clone(),
            id: f.target.clone(),
            cause: f.subject.clone(),
            subject: title.into(),
            text: detail.into(),
            ..Write::default()
        },
    )
}

/// Asks for `f` unless it already stood at the last pass, and records it as standing.
fn announce(
    asked: &[Finding],
    standing: &mut Vec<Finding>,
    f: Finding,
    title: &str,
    detail: &str,
    acts: &mut Vec<Act>,
) {
    if !asked.contains(&f) {
        acts.push(event(&f, title, detail));
    }
    standing.push(f);
}

/// CHECK 2d (`holds.rs`): stale ask holds withdrawn, stale stack conflicts and a starved
/// queue announced once while each stands.
fn check2d(
    next: &mut Carry,
    rows: &[LifecycleRow],
    v: &sentinel::pass_checks::View,
    snap: &Snapshot,
    now: i64,
    acts: &mut Vec<Act>,
) {
    use sentinel::pass_checks as pc;
    let resolves = |name: &str| snap.repo_resolves.get(name).copied().unwrap_or(false);
    for (id, why) in pc::stale_ask_holds(
        v,
        &snap.labels.ask,
        now,
        snap.reclaim_grace_secs as i64,
        &resolves,
    ) {
        let Some(row) = rows.iter().find(|r| r.id == id) else {
            continue;
        };
        acts.push(act(
            LC_EVENT,
            format!("{id}:{}:AskWithdrawn", row.version),
            Write {
                id: id.clone(),
                expect: row.state.clone(),
                version: row.version,
                kind: "\"AskWithdrawn\"".into(),
                text: why,
                ..Write::default()
            },
        ));
        if v.get(&id).is_some_and(|b| b.has(&snap.labels.ask)) {
            acts.push(act(
                CONTENT_LABEL,
                format!("{id}:{}:remove", snap.labels.ask),
                Write {
                    id,
                    label: snap.labels.ask.clone(),
                    op: "remove".into(),
                    ..Write::default()
                },
            ));
        }
    }
    let marker = |id: &str| snap.conflict_markers.get(id).cloned();
    let mut standing = vec![];
    let finding = |target: &str, subject: &str| Finding {
        kind: "queue.starved".into(),
        target: target.into(),
        subject: subject.into(),
    };
    for (bead, prereq, age) in pc::stale_conflicts(
        v,
        &marker,
        spira_config::stack_conflict::REPORT_AGE.as_secs(),
    ) {
        let subject =
            format!("{bead} is excluded from the ready set by a stack-conflict marker on {prereq}");
        let title = format!("{subject}, {age}s old");
        announce(&next.starved_asked, &mut standing, finding(&bead, &subject), &title, "the marker lapses on its own; the next claim attempt re-records it if the conflict stands", acts);
    }
    let parked: HashSet<&str> = rows
        .iter()
        .filter(|r| parked_until(r, now).is_some())
        .map(|r| r.id.as_str())
        .collect();
    let unparked: Vec<sentinel::model::LcRow> = v
        .rows
        .iter()
        .filter(|r| !parked.contains(r.bead_id.as_str()))
        .cloned()
        .collect();
    let (held, ready, starved) = pc::starvation(&unparked);
    if starved {
        let title =
            format!("{held} of {ready} READY beads are held — the builder queue is starved");
        announce(
            &next.starved_asked,
            &mut standing,
            finding("-", &title),
            &title,
            "withdraw holds whose cause is gone: spira-lc list --hold ask",
            acts,
        );
    }
    next.starved_asked = standing;
}

/// CHECK 3b: queue waiters.
fn check3b(
    beads: &[Bead],
    rows: &[LifecycleRow],
    lc: &[sentinel::model::LcRow],
    snap: &Snapshot,
    acts: &mut Vec<Act>,
) {
    let label = &snap.labels.queue_wait;
    if label.is_empty() {
        return;
    }
    let labeled: Vec<&Bead> = beads.iter().filter(|b| b.labels.contains(label)).collect();
    let active = sentinel::checks::active_blockers_lc(lc);
    // The waiters are the labeled beads whose row is claimable; one with no lifecycle
    // row is left alone (`waiters.rs`, `labeled_set_is_claimable_by_the_lifecycle_row`).
    let waiting: HashSet<String> =
        sentinel::checks::labeled_claimable(lc, labeled.iter().map(|b| model_bead(b)).collect());
    let ready: Vec<sentinel::model::Bead> = if active.is_empty() {
        vec![]
    } else {
        beads
            .iter()
            .filter(|b| snap.ready_raw.contains(&b.id))
            .map(model_bead)
            .collect()
    };
    for (add, id) in sentinel::checks::decide(&active, &waiting, &ready) {
        let (op, hold) = if add {
            ("add", LC_HOLD)
        } else {
            ("remove", LC_UNHOLD)
        };
        acts.push(act(
            CONTENT_LABEL,
            format!("{id}:{label}:{op}"),
            Write {
                id: id.clone(),
                label: label.clone(),
                op: op.into(),
                ..Write::default()
            },
        ));
        acts.push(act(
            hold,
            format!("{id}:wait"),
            Write {
                id,
                kind: "wait".into(),
                text: "blocker certified or batched, not yet landed".into(),
                ..Write::default()
            },
        ));
    }
    for b in labeled
        .iter()
        .filter(|b| rows.iter().any(|r| r.id == b.id && r.state == "LANDED"))
    {
        acts.push(act(
            CONTENT_LABEL,
            format!("{}:{label}:remove", b.id),
            Write {
                id: b.id.clone(),
                label: label.clone(),
                op: "remove".into(),
                ..Write::default()
            },
        ));
        acts.push(act(
            LC_UNHOLD,
            format!("{}:wait", b.id),
            Write {
                id: b.id.clone(),
                kind: "wait".into(),
                ..Write::default()
            },
        ));
    }
}

/// CHECK 3c (`open_children.rs`, `red_trackers.rs`): the open-children label over the scoped
/// ready set (the claimable rows in scope, and the claim's ready answer), and the red trackers
/// whose every fix landed closed.
fn check3c(v: &sentinel::pass_checks::View, snap: &Snapshot, acts: &mut Vec<Act>) {
    use sentinel::pass_checks::{self as pc, Change};
    let scope = &snap.labels.scope;
    let in_scope = |id: &str| scope.is_empty() || v.get(id).is_some_and(|b| b.has(scope));
    let mut ready: Vec<String> = snap
        .ready_raw
        .iter()
        .filter(|id| in_scope(id))
        .cloned()
        .collect();
    ready.extend(
        v.rows
            .iter()
            .filter(|r| {
                spira_store::lc_state::is_claimable(&r.state)
                    && in_scope(&r.bead_id)
                    && !snap.ready_raw.contains(&r.bead_id)
            })
            .map(|r| r.bead_id.clone()),
    );
    let label = &snap.labels.open_children;
    for c in pc::open_children(v, &ready, label) {
        let (id, op) = match c {
            Change::Add(id) => (id, "add"),
            Change::Remove(id) => (id, "remove"),
        };
        acts.push(act(
            CONTENT_LABEL,
            format!("{id}:{label}:{op}"),
            Write {
                id,
                label: label.clone(),
                op: op.into(),
                ..Write::default()
            },
        ));
    }
    for (id, fixes) in pc::landed_red_trackers(v, &snap.labels.red_tracker) {
        acts.push(act(
            LC_CLOSE,
            &id,
            Write {
                id: id.clone(),
                text: pc::red_tracker_reason(&fixes),
                ..Write::default()
            },
        ));
    }
}

/// The subject every land escalation carries; the open-ask dedup matches on it.
pub const LAND_ESCALATE_SUBJECT: &str = "Spira is landing nothing";
const LAND_ESCALATE_DEFAULT: &str =
    "run `landing-pass land` by hand to see the failure, then file the fix as a bead";

/// The ask a stale landing leg sends.
pub fn land_escalation(age_secs: u64, log_tail: &str) -> Write {
    let subject =
        format!("{LAND_ESCALATE_SUBJECT} — nothing has completed a landing pass in {age_secs}s");
    let text = format!(
        "## Question\n{subject}\n\n## Default\n{LAND_ESCALATE_DEFAULT}\n\nevery finished branch in every repository is standing unlanded until this is fixed; dwarves go on working and closing beads, so the board will read as healthy while nothing reaches a base branch\n\n--- landing.log (tail) ---\n{}\n",
        log_tail.trim_end_matches('\n')
    );
    Write {
        subject,
        text,
        cause: LAND_ESCALATE_DEFAULT.into(),
        ..Write::default()
    }
}

/// Unreadable rows count as landable work: a leg that finds nothing is cheap, a skipped one is not.
fn landable_work(snap: &Snapshot) -> bool {
    !snap.rejudge.is_empty()
        || snap.rows.as_ref().is_none_or(|rows| {
            rows.iter()
                .any(|r| matches!(r.state.as_str(), "SUBMITTED" | "CERTIFIED" | "IN_DELIVERY"))
        })
}

/// From `spira-lc list` rows and the deny list in force: the items to judge again, and the next
/// time a row lapsing could add one. An item the landing pass would leave alone (held, or its
/// branch off the red's tip) is not counted: it would start the pass with nothing to do.
pub fn rejudge_view(
    listed: &str,
    at_tip: impl Fn(&str, &str) -> bool,
    deny: impl FnOnce(u64) -> Result<String, String>,
    now_secs: u64,
) -> (Vec<String>, Option<u64>) {
    let raw: Vec<serde_json::Value> = serde_json::from_str(listed.trim()).unwrap_or_default();
    let held = |r: &sentinel::model::LcRow| {
        let expired = r
            .reason
            .as_deref()
            .is_some_and(|w| spira_store::lc_state::wait_expired(w, now_secs as i64));
        r.holds
            .iter()
            .filter(|h| !(expired && *h == "wait"))
            .any(|h| spira_store::lc_state::hold_kind(h).map(|k| k.as_str()) != Some("manual"))
    };
    let rows = sentinel::model::parse_lc_rows(listed).unwrap_or_default();
    let reds: Vec<(&str, &str)> = rows
        .iter()
        .filter(|r| {
            r.state == "REWORK"
                && !held(r)
                && r.tip.as_deref().is_some_and(|t| at_tip(&r.bead_id, t))
        })
        .filter_map(|r| {
            Some((
                r.bead_id.as_str(),
                raw.iter().find(|v| v["bead_id"] == r.bead_id.as_str())?["red_deny"]
                    .as_str()
                    .filter(|d| !d.is_empty())?,
            ))
        })
        .collect();
    if reds.is_empty() {
        return (vec![], None);
    }
    let read = deny(now_secs)
        .and_then(|text| spira_config::unit_tier::DenyList::parse(&text).map(|list| (text, list)));
    match read {
        Ok((text, list)) => (
            reds.into_iter()
                .filter(|(id, red)| list.judged_id(id) != *red)
                .map(|(id, _)| id.to_string())
                .collect(),
            spira_config::unit_tier::next_expiry(&text, now_secs).map(|until| until * 1000),
        ),
        Err(e) => {
            eprintln!("{NAME}: cannot read the deny list: {e}");
            (vec![], None)
        }
    }
}

/// CHECK 6's second trigger: landable work, no leg running and none completed within `SPIRA_LAND_STALE`.
fn land_escalate(carry: &Carry, next: &mut Carry, snap: &Snapshot, acts: &mut Vec<Act>) {
    let Some(age) = snap.land_age_secs else {
        return;
    };
    if snap.landing_active || age <= snap.land_stale_secs || !landable_work(snap) {
        return;
    }
    let since = carry
        .land_escalated_at_ms
        .map_or(u64::MAX, |at| snap.now_ms.saturating_sub(at) / 1000);
    if since < snap.land_escalate_every_secs {
        return;
    }
    let w = land_escalation(age, &snap.land_log_tail);
    acts.push(act(ASK, format!("stale-landing:{}", snap.now_ms / 1000), w));
    next.land_escalated_at_ms = Some(snap.now_ms);
}

/// The checks in today's order (1, 2, 2b, 2c, 2d, 3, 6, 3b, 3c, 7, 8), from the snapshot alone.
pub fn decide(carry: &Carry, snap: &Snapshot) -> (Carry, Vec<Act>) {
    use sentinel::pass_checks::{self as pc, Judge};
    let mut acts = vec![];
    let mut next = carry.clone();
    let now = (snap.now_ms / 1000) as i64;
    let mut landing = false;
    let beads: Vec<sentinel::model::Bead> = snap.beads.iter().flatten().map(model_bead).collect();
    // CHECK 1.
    if snap.beads.is_some() {
        check1(&mut next, &beads, snap, &mut acts);
    }
    // CHECK 2, 2b, 2c, 2d over the lifecycle rows; unreadable rows decide nothing about them.
    let lc: Vec<sentinel::model::LcRow> = snap.rows.iter().flatten().map(lc_row).collect();
    let view = pc::View::new(&beads, &lc);
    if let Some(rows) = &snap.rows {
        if !snap.skip_reclaim {
            check2(rows, &lc, snap, now, &mut acts);
            check2_takeovers(rows, snap, &mut acts);
            check2_doomed(&lc, &mut acts);
        }
    }
    if !snap.strand.is_empty() {
        acts.push(
            Act::new(STRAND, format!("strand:{now}"))
                .with_input(serde_json::json!({ "stranded": snap.strand }).to_string()),
        );
    }
    if let Some(rows) = &snap.rows {
        next.inconsistent = sentinel::checks::inconsistent(&lc);
        if snap.beads.is_some() {
            check2d(&mut next, rows, &view, snap, now, &mut acts);
        }
    }
    // CHECK 3: the starved plan's stale blocked flags.
    let plan = plan_labels(&snap.labels);
    let open_plan = if snap.skip_reclaim {
        vec![]
    } else {
        pc::plan_open(&view, &plan)
    };
    let plan_inprog = if snap.skip_reclaim {
        0
    } else {
        pc::plan_inprog(&view, &plan)
    };
    let plan_ready = snap.plan_ready.map(|n| n as usize);
    if snap.rows.is_some() && snap.beads.is_some() && plan_ready.is_some() {
        let starved =
            pc::should_recompute(snap.skip_reclaim, plan_ready, plan_inprog, open_plan.len());
        let inputs = plan_ready
            .filter(|_| starved)
            .map(|ready| (ready, plan_inprog, open_plan.len()));
        if inputs.is_some() && inputs != carry.recomputed {
            acts.push(Act::new(RECOMPUTE_BLOCKED, format!("recompute:{now}")));
        }
        next.recomputed = inputs;
    }
    // CHECK 6: the landing leg, unless one is in flight or this is not the current release.
    if snap.world_running && snap.skew.is_none() && !snap.landing_active && landable_work(snap) {
        acts.push(act(
            LANDING_START,
            LANDING_UNIT,
            Write {
                max_secs: snap.land_maxsec,
                log_cap_mb: snap.land_log_cap_mb,
                log_keep: snap.land_log_keep,
                ..Write::default()
            },
        ));
        landing = true;
    }
    land_escalate(carry, &mut next, snap, &mut acts);
    // CHECK 3b and 3c.
    if let (Some(rows), Some(content)) = (&snap.rows, &snap.beads) {
        check3b(content, rows, &lc, snap, &mut acts);
        check3c(&view, snap, &mut acts);
    }
    // CHECK 7: plan beads ready hand off to the call.
    if snap.plan_ready.is_some_and(|n| n > 0) {
        acts.push(
            Act::new(CALL_WANTED, format!("plan_ready:{now}"))
                .with_input(serde_json::json!({"plan_ready": snap.plan_ready}).to_string()),
        );
    }
    // CHECK 8: judgement, when the plan is starved and nothing moved, once per cooldown.
    let parked: HashSet<&str> = snap
        .rows
        .iter()
        .flatten()
        .filter(|r| parked_until(r, now).is_some())
        .map(|r| r.id.as_str())
        .collect();
    let stuck: Vec<&String> = open_plan
        .iter()
        .filter(|id| !parked.contains(id.as_str()))
        .collect();
    let last = carry.inference_last_ms.map_or(0, |ms| (ms / 1000) as i64);
    if snap.rows.is_some()
        && pc::should_judge(
            plan_ready,
            plan_inprog,
            stuck.len(),
            progress(&acts),
            last,
            now,
            snap.inference_every_secs as i64,
        ) == Judge::Yes
    {
        next.inference_last_ms = Some(snap.now_ms);
        let ids: Vec<String> = stuck.into_iter().take(pc::REFLECT_IDS).cloned().collect();
        acts.push(act(
            REFLECT,
            format!("reflect:{now}"),
            Write {
                ids,
                ..Write::default()
            },
        ));
    }
    next.state = if landing {
        State::AwaitingLanding
    } else if acts.is_empty() {
        State::Idle
    } else {
        State::Acting
    };
    (next, acts)
}

/// The observe probe's input: the carry (which T3 reads back) and the pinned config.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ObserveIn {
    #[serde(flatten)]
    pub carry: Carry,
    #[serde(default)]
    pub pinned: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SentinelPass {
    pub pinned: BTreeMap<String, String>,
}

impl SentinelPass {
    pub fn new(pinned: BTreeMap<String, String>) -> Self {
        SentinelPass { pinned }
    }

    pub fn from_settings<S: task_kernel::Settings>(settings: &S) -> Self {
        Self::new(kit::pin(settings, NAME, KEYS))
    }

    pub fn registration(self) -> Registration {
        Registration::new(NAME, kit::Retrying::new(self, &SHAPE, CADENCE_MS))
            .with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
    }

    /// The boot tick is the first pass.
    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("sentinel-pass/boot", STREAM, EventKind::new(TICK, "boot"))
    }

    fn observe(&self, carry: &Carry) -> Vec<Command> {
        let input = ObserveIn {
            carry: carry.clone(),
            pinned: self.pinned.clone(),
        };
        kit::on_tick(&SHAPE, serde_json::to_string(&input).unwrap_or_default())
    }
}

const ROW_PARTS: &[runtime::rows::Part] = &[
    runtime::rows::Part::Field("state"),
    runtime::rows::Part::Field("inference_last_ms"),
    runtime::rows::Part::Field("land_escalated_at_ms"),
    runtime::rows::Part::Field("roster_warned"),
    runtime::rows::Part::Field("announced"),
    runtime::rows::Part::Field("inconsistent"),
    runtime::rows::Part::Field("starved_asked"),
    runtime::rows::Part::Field("recomputed"),
];

impl Handler for SentinelPass {
    fn interests(&self) -> &[EventKindTag] {
        &[
            TICK,
            UNIT_RAN,
            EFFECT_SUCCEEDED,
            EFFECT_FAILED,
            EFFECT_TIMED_OUT,
        ]
    }

    fn handle(&self, _ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        // Commands land on the event's own stream: a `unit.ran` of the landing leg routed here
        // wakes the pass; elsewhere the next tick reads the leg's state from the unit manager.
        if ev.stream.0 != STREAM {
            return vec![];
        }
        let carry: Carry = kit::carry(&SHAPE, view);
        if ev.kind.tag == TICK {
            return self.observe(&carry);
        }
        if let Some(ran) = UnitRan::from_event_kind(&ev.kind) {
            if ran.key_for(NAME).as_deref() != Some(LANDING_KEY) {
                return vec![];
            }
            return self.observe(&carry);
        }
        // A failed CHECK 1 close or CHECK 2d incident is forgotten so a later pass retries it. A
        // failed recompute is not: retrying every pass is the repeat its record stops.
        if ev.kind.tag != EFFECT_SUCCEEDED {
            let Some(spec) = task_kernel::answers::answered_spec(view, ev)
                .filter(|s| s.name == PILGRIMAGE_CLOSE || s.name == INCIDENT_EVENT)
            else {
                return vec![];
            };
            let Ok(w) = serde_json::from_str::<Write>(&spec.input) else {
                return vec![];
            };
            let mut next = carry.clone();
            if spec.name == PILGRIMAGE_CLOSE {
                next.announced.retain(|a| *a != w.id);
            } else {
                next.starved_asked
                    .retain(|f| (&f.kind, &f.target, &f.subject) != (&w.kind, &w.id, &w.cause));
            }
            return kit::commands(&SHAPE, ACTS, EMITS, &carry, &next, vec![]);
        }
        let Some(snap) = kit::observed::<Snapshot>(&SHAPE, view, ev) else {
            return vec![];
        };
        let (next, acts) = decide(&carry, &snap);
        let due = next_due(&snap, &next).map(|at| Command::Due {
            at: ev.at + (at - snap.now_ms),
        });
        let mut out = kit::commands(&SHAPE, ACTS, EMITS, &carry, &next, acts);
        out.extend(due);
        out
    }
}

/// How long the strand read is held before it is taken again, while it has something standing.
pub const STRAND_HOLD_MS: u64 = 600_000;

/// The first time after the snapshot's `now_ms` that a clock the pass is under changes what it does: a working
/// bead's lease and its reclaim grace, a stale ask hold, a land that has gone stale or may be escalated again, the
/// inference cooldown, a stack-conflict marker coming to report age, and a standing strand finding's re-read.
pub fn next_due(snap: &Snapshot, next: &Carry) -> Option<u64> {
    let (now, grace_ms) = (snap.now_ms, snap.reclaim_grace_secs * 1000);
    let mut at = vec![];
    for row in snap.rows.iter().flatten() {
        if row.state == "WORKING" && !snap.skip_reclaim && !row.holds.iter().any(|h| h == "wait") {
            at.extend(
                row.lease_until_ms
                    .into_iter()
                    .flat_map(|lease| [lease + 1000, lease + grace_ms + 1000]),
            );
        }
        if row.holds.iter().any(|h| h == "ask") {
            at.extend(row.updated_at_ms.map(|t| t + grace_ms));
        }
        at.extend(parked_until(row, (now / 1000) as i64).map(|due| due as u64 * 1000));
    }
    if let Some(age) = snap
        .land_age_secs
        .filter(|_| !snap.landing_active && landable_work(snap))
    {
        at.push(match next.land_escalated_at_ms {
            Some(last) if age > snap.land_stale_secs => last + snap.land_escalate_every_secs * 1000,
            _ => now + (snap.land_stale_secs + 1).saturating_sub(age) * 1000,
        });
    }
    at.extend(snap.deny_expiry_ms);
    at.extend(
        next.inference_last_ms
            .map(|last| last + snap.inference_every_secs * 1000),
    );
    let report = spira_config::stack_conflict::REPORT_AGE.as_secs();
    at.extend(
        snap.conflict_markers
            .values()
            .filter(|(_, age)| *age < report)
            .map(|(_, age)| now + (report - age) * 1000),
    );
    if !snap.strand.is_empty() {
        at.push(now + STRAND_HOLD_MS);
        at.extend(snap.diagnosis_lapse_ms);
    }
    at.into_iter().filter(|t| *t > now).min()
}

// ---------------------------------------------------------------------------------------------
// The runners.

fn client<E: Host>(e: &E, deadline_ms: u64) -> LcClient {
    LcClient::socket(e.lc_socket()).within(std::time::Duration::from_millis(deadline_ms))
}

/// The beads a pass decides over: the open ones, every child of an open epic carrying `epic_labels`
/// (a closed child still counts toward its epic), and any live-row bead the open list lacks.
/// Never the whole history; `None` when any of it is unreadable.
pub fn beads_on(
    lc: &LcClient,
    epic_labels: &[String],
    live_ids: &[String],
) -> Option<Vec<sentinel::model::Bead>> {
    let read = |args: &[&str]| {
        held_answer(
            lc,
            &[
                &["content", "list", "--limit", "0", "--brief", "--json"][..],
                args,
            ]
            .concat(),
        )
        .ok()
        .and_then(|t| sentinel::model::parse_beads(&t).ok())
    };
    let mut beads = read(&[])?;
    let mut have: std::collections::HashSet<String> = beads.iter().map(|b| b.id.clone()).collect();
    let mut extra = Vec::new();
    for epic in sentinel::pilgrimage::epics(&beads, epic_labels, &|_| None) {
        extra.extend(read(&["--all", "--parent", &epic.id])?);
    }
    let missing: Vec<&str> = live_ids
        .iter()
        .map(String::as_str)
        .filter(|id| !have.contains(*id))
        .collect();
    for chunk in missing.chunks(100) {
        extra.extend(read(&["--all", "--id", &chunk.join(",")])?);
    }
    beads.extend(extra.into_iter().filter(|b| have.insert(b.id.clone())));
    Some(beads)
}

fn answer(lc: &LcClient, args: &[&str]) -> Result<String, String> {
    let r = lc.call(args).map_err(|e| e.to_string())?;
    if r.code == 0 {
        Ok(r.out)
    } else {
        Err(format!(
            "spira-lc {} exited {}: {}",
            args.first().copied().unwrap_or(""),
            r.code,
            r.why()
        ))
    }
}

/// `answer` for a content read: the held answer when the process keeps the store's watch.
fn held_answer(lc: &LcClient, args: &[&str]) -> Result<String, String> {
    let Some(held) = store_view::shared() else {
        return answer(lc, args);
    };
    let r = held.answer(args).map_err(|e| e.to_string())?.value;
    if r.code == 0 {
        Ok(r.out)
    } else {
        Err(format!(
            "spira-lc {} exited {}: {}",
            args.first().copied().unwrap_or(""),
            r.code,
            r.why()
        ))
    }
}

/// `list <query>`'s answer: the held rows when the process keeps the store's watch, else the store's.
pub fn rows_answer(
    lc: &LcClient,
    q: &store_view::RowQuery,
    args: &[&str],
) -> Result<String, String> {
    match store_view::shared().and_then(|held| held.rows_held(q)) {
        Some(rows) => rows
            .map(|r| serde_json::Value::Array(r.value).to_string())
            .map_err(|e| e.to_string()),
        None => answer(lc, args),
    }
}

fn write_of(input: &str, what: &str) -> Result<Write, String> {
    serde_json::from_str(input).map_err(|e| format!("{what}: {e}"))
}

/// The landing leg's unit under the naming rule.
fn landing_handle() -> Result<units::UnitHandle, String> {
    units::UnitHandle::of(NAME, LANDING_KEY).map_err(|e| e.to_string())
}

/// The last 30 lines of `landing.log`, read again only when the file's inode, length or mtime moves.
pub fn land_log_tail(run: &std::path::Path) -> String {
    let key = stamp(|i| i.file(&run.join("landing.log")));
    git_refs::held(run, "sentinel-pass landing.log tail", &key, || {
        Ok(read_land_log_tail(run))
    })
    .unwrap_or_default()
}

fn read_land_log_tail(run: &std::path::Path) -> String {
    use std::io::{Read, Seek, SeekFrom};
    const WINDOW: u64 = 64 * 1024;
    let read = || -> std::io::Result<Vec<u8>> {
        let mut f = std::fs::File::open(run.join("landing.log"))?;
        let len = f.metadata()?.len();
        let from = len.saturating_sub(WINDOW);
        f.seek(SeekFrom::Start(from))?;
        let mut bytes = Vec::with_capacity((len - from) as usize);
        f.read_to_end(&mut bytes)?;
        if from > 0 {
            bytes.drain(
                ..bytes
                    .iter()
                    .position(|b| *b == b'\n')
                    .map_or(bytes.len(), |i| i + 1),
            );
        }
        Ok(bytes)
    };
    match read() {
        Ok(bytes) => {
            let text = String::from_utf8_lossy(&bytes);
            let lines: Vec<&str> = text.lines().collect();
            lines[lines.len().saturating_sub(30)..].join("\n")
        }
        Err(_) => "(no landing log — the worker has never written one)".into(),
    }
}

/// Whether `refs/heads/spira/<child>` is in `root`: the ref files when they say, else git; asked again only when a ref of `root` moves.
fn branch_tip(root: &std::path::Path, id: &str) -> Option<String> {
    let name = format!("refs/heads/spira/{id}");
    git_refs::sha_of(root, &name).or_else(|| {
        crate::gate_worker::git_out(root, &["rev-parse", "--verify", "--quiet", &name], 10)
            .ok()
            .filter(|(code, _, _)| *code == Some(0))
            .map(|(_, out, _)| out.trim().to_string())
    })
}

fn push_branch_present(root: &std::path::Path, child: &str) -> bool {
    let name = format!("refs/heads/spira/{child}");
    let ask = || {
        Ok(git_refs::sha_of(root, &name).is_some()
            || crate::gate_worker::git_out(root, &["show-ref", "--verify", "--quiet", &name], 10)
                .is_ok_and(|(code, _, _)| code == Some(0)))
    };
    match git_refs::refs_digest(root) {
        Some(digest) => git_refs::held(
            root,
            &format!("spira-pass show-ref {child}"),
            &digest.to_string(),
            ask,
        )
        .unwrap_or(false),
        None => ask().unwrap_or(false),
    }
}

type Held<T> = std::sync::Mutex<Option<(String, i64, T)>>;

/// `read`'s answer and when it stops standing (epoch seconds), kept while `key` is unmoved and `now_s` is before that.
fn held_for<T: Clone>(
    slot: &Held<T>,
    key: String,
    now_s: i64,
    read: impl FnOnce() -> (T, i64),
) -> T {
    let mut held = slot.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, _, v)) = held
        .as_ref()
        .filter(|(k, until, _)| *k == key && now_s < *until)
    {
        return v.clone();
    }
    let (v, until) = read();
    *held = Some((key, until, v.clone()));
    v
}

/// The ready count of the plan pool: the held one while the claim's inputs are as it was read under.
fn plan_ready<E: Host>(
    e: &E,
    pinned: &BTreeMap<String, String>,
    plan: &str,
    now_s: i64,
    read: impl FnOnce() -> Option<u32>,
) -> Option<u32> {
    static HELD: std::sync::Mutex<Option<(ReadAt, String, Option<u32>)>> =
        std::sync::Mutex::new(None);
    let rev = store_view::shared().and_then(|v| v.claim_rev());
    let local = rev.and_then(|_| sentinel_call::local_key(e, pinned).ok());
    let (Some(rev), Some(local)) = (rev, local) else {
        return read();
    };
    let hit = HELD
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .filter(|(at, held_plan, _)| held_plan == plan && at.holds_for(rev, &local, now_s, sentinel_call::reader_stamp()))
        .map(|(_, _, n)| *n);
    if let Some(n) = hit {
        return n;
    }
    let n = read();
    if n.is_some() {
        let at = ReadAt {
            rev,
            local,
            until_s: sentinel::claim::TickView::next_due(now_s),
            reader: sentinel_call::reader_stamp(),
        };
        *HELD.lock().unwrap_or_else(|e| e.into_inner()) = Some((at, plan.to_string(), n));
    }
    n
}

/// What strand would act on, read again when a lifecycle, readiness or planning row or a registered repository's refs move, when a snooze or deferral ends, or after `STRAND_HOLD_SECS`.
fn strand_observe(run: &std::path::Path, repos: &[std::path::PathBuf], now_s: i64) -> Vec<String> {
    const STRAND_HOLD_SECS: i64 = 600;
    static HELD: Held<Vec<String>> = std::sync::Mutex::new(None);
    let read = || {
        let seen = sentinel::edge::strand_observe().unwrap_or_default();
        (
            seen,
            sentinel::claim::TickView::next_due(now_s).map_or(now_s + STRAND_HOLD_SECS, |t| {
                t.min(now_s + STRAND_HOLD_SECS)
            }),
        )
    };
    let Some(mut inputs) = Inputs::watched() else {
        return read().0;
    };
    inputs.value(store_view::shared().and_then(|v| v.claim_rev()));
    inputs.file(&run.join("strands.json"));
    inputs.file(&run.join("strand-alarms"));
    inputs.tree(&spira_config::hold_diagnosis::dir(run), 1);
    for repo in repos {
        inputs.refs(repo);
    }
    held_for(
        &HELD,
        inputs.key(STRAND_HOLD_SECS).digest.to_string(),
        now_s,
        read,
    )
}

/// The unit moves, and while a started dwarf settles the clock in tens of seconds: what the detectors that read units decide from.
/// `sentinel-pass.observe`: the content and lifecycle rows over `LcClient`, the plan pool's
/// ready count from spira-claim in-process, the holders from hel, the landing leg from the
/// unit manager, and the world and release gates.
pub fn observe<E: Host>(e: &E, input: &str) -> Result<String, String> {
    let req: ObserveIn = serde_json::from_str(input).unwrap_or_default();
    let pin = |k: &str| req.pinned.get(k).cloned().unwrap_or_default();
    let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    let list = |s: &str| {
        s.split(',')
            .map(str::trim)
            .filter(|x| !x.is_empty())
            .map(str::to_string)
            .collect::<Vec<_>>()
    };
    let _one_view = sentinel::claim::TickView::begin();
    let _held_reads = ThreadReads::begin(view_reads::from_view);
    let lc = client(e, 5_000);
    let run = e.run_dir().to_path_buf();
    let mut snap = Snapshot {
        now_ms: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64),
        world_running: !run.join("world.halted").is_file() && !run.join("world.draining").is_file(),
        reclaim_grace_secs: pin("SPIRA_RECLAIM_GRACE_SECS")
            .trim()
            .parse()
            .unwrap_or(10_800),
        skip_reclaim: env("SPIRA_SKIP_RECLAIM").as_deref() == Some("1"),
        land_maxsec: pin("SPIRA_LAND_MAXSEC").trim().parse().unwrap_or(0),
        land_log_cap_mb: pin("SPIRA_LANDING_LOG_CAP_MB").trim().parse().unwrap_or(32),
        land_log_keep: pin("SPIRA_LANDING_LOG_KEEP").trim().parse().unwrap_or(8),
        land_stale_secs: pin("SPIRA_LAND_STALE").trim().parse().unwrap_or(1_800),
        land_escalate_every_secs: pin("SPIRA_LAND_ESCALATE_EVERY")
            .trim()
            .parse()
            .unwrap_or(3_600),
        land_log_tail: land_log_tail(&run),
        labels: Labels {
            queue_wait: pin("SPIRA_QUEUE_WAIT_LABEL"),
            ask: pin("SPIRA_ASK_LABEL"),
            scope: pin("SPIRA_SCOPE_LABEL"),
            open_children: pin("SPIRA_OPEN_CHILDREN_LABEL"),
            red_tracker: pin("SPIRA_RED_TRACKER_LABEL"),
            epics: list(&env("SPIRA_EPIC_LABELS").unwrap_or_else(|| "spira".into())),
        },
        watchers: list(
            &env("SPIRA_DEFAULT_WATCHERS").unwrap_or_else(|| pin("SPIRA_OPERATOR_ACTOR")),
        ),
        inference_every_secs: env("SPIRA_INFERENCE_EVERY")
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(3_600),
        ..Snapshot::default()
    };
    snap.skew = std::env::var(spira_config::RELEASE_ENV)
        .ok()
        .filter(|r| !r.is_empty())
        .and_then(|r| spira_config::release_skew::skew(std::path::Path::new(&r)))
        .map(|s| s.describe());
    let home = spira_config::resolve::locate_home_for_process().ok();
    let reg = home.as_ref().map(|h| {
        held_registry(
            &run,
            "sentinel-pass",
            std::env::vars().chain(req.pinned.clone()).collect(),
            h,
        )
    });
    let listed = rows_answer(
        &lc,
        &store_view::RowQuery {
            live: true,
            ..Default::default()
        },
        &["list", "--live"],
    )
    .ok();
    let at_tip = |id: &str, tip: &str| {
        reg.as_ref().is_some_and(|reg| {
            reg.names()
                .into_iter()
                .filter_map(|n| reg.root(&n))
                .any(|root| branch_tip(std::path::Path::new(&root), id).as_deref() == Some(tip))
        })
    };
    (snap.rejudge, snap.deny_expiry_ms) = rejudge_view(
        listed.as_deref().unwrap_or_default(),
        at_tip,
        spira_config::unit_tier::registry_deny_list,
        snap.now_ms / 1000,
    );
    let listed_raises = crate::hold_review::manual_raises(listed.as_deref().unwrap_or_default());
    let mut rows = listed.and_then(|t| sentinel::model::parse_lc_rows(&t).ok());
    let live_ids: Vec<String> = rows.iter().flatten().map(|r| r.bead_id.clone()).collect();
    let content = beads_on(&lc, &snap.labels.epics, &live_ids);
    snap.beads = content.as_ref().map(|v| {
        v.iter()
            .map(|b| {
                let mut parents: Vec<String> =
                    b.parent.iter().filter(|p| !p.is_empty()).cloned().collect();
                parents.extend(
                    b.dependencies
                        .iter()
                        .filter(|d| d.r#type.as_deref() == Some("parent-child"))
                        .filter_map(|d| d.target().map(str::to_string)),
                );
                Bead {
                    deps: b
                        .dependencies
                        .iter()
                        .filter(|d| d.r#type.as_deref() == Some("blocks"))
                        .filter_map(|d| d.target().map(str::to_string))
                        .collect(),
                    title: b.title.clone().unwrap_or_default(),
                    status: b.status.clone(),
                    labels: b.labels.clone(),
                    id: b.id.clone(),
                    kind: b.typ().to_string(),
                    parents,
                }
            })
            .collect()
    });
    if let (Some(live), Some(beads)) = (rows.as_mut(), content.as_ref()) {
        let known: std::collections::HashSet<String> =
            live.iter().map(|r| r.bead_id.clone()).collect();
        let mut ids =
            sentinel::pass_checks::unread_blockers(beads, &snap.labels.red_tracker, &|id| {
                known.contains(id)
            });
        ids.extend(
            sentinel::pilgrimage::open_epic_children(beads, &snap.labels.epics)
                .into_iter()
                .filter(|id| !known.contains(id)),
        );
        ids.sort();
        ids.dedup();
        if !ids.is_empty() {
            if let Some(older) = rows_answer(
                &lc,
                &store_view::RowQuery {
                    ids: Some(&ids),
                    ..Default::default()
                },
                &["list", "--ids", &ids.join(",")],
            )
            .ok()
            .and_then(|t| sentinel::model::parse_lc_rows(&t).ok())
            {
                live.extend(older);
            }
        }
    }
    if let Some(rows) = &rows {
        for owner in rows.iter().filter_map(|r| r.takeover_owner.as_ref()) {
            snap.session_gone.insert(
                owner.clone(),
                spira_config::session::session_gone(owner, &spira_config::admission::RealProcs),
            );
        }
        for r in rows.iter().filter(|r| r.state == "WORKING") {
            snap.holder_alive.insert(
                r.bead_id.clone(),
                sentinel::hel_verbs::holder_alive(&r.bead_id).unwrap_or(false),
            );
            if let Some(h) = &r.holder {
                snap.session_gone.insert(
                    h.clone(),
                    spira_config::session::session_gone(h, &spira_config::admission::RealProcs),
                );
            }
        }
        // CHECK 2d's outside facts: whether each unmapped repo resolves now, and each prerequisite's marker.
        for name in sentinel::pass_checks::unmapped_repos(rows) {
            let ok = reg
                .as_ref()
                .and_then(|r| r.root(&name))
                .is_some_and(|p| std::path::Path::new(&p).join(".git").exists());
            snap.repo_resolves.insert(name, ok);
        }
        for p in sentinel::pass_checks::conflict_prereqs(rows) {
            if let Some((tip, age)) = spira_config::stack_conflict::recorded(&run, &p.bead_id) {
                snap.conflict_markers
                    .insert(p.bead_id.clone(), (tip, age.as_secs()));
            }
        }
        // CHECK 1's assertion: a complete epic's child with a live push-mode branch must be LANDED.
        if let (Some(content), Some(reg)) = (&content, &reg) {
            let state = |id: &str| {
                rows.iter()
                    .find(|r| r.bead_id == id)
                    .map(|r| r.state.as_str())
            };
            let row_state = |id: &str| state(id).map(str::to_string);
            for epic in sentinel::pilgrimage::epics(content, &snap.labels.epics, &row_state)
                .into_iter()
                .filter(|e| e.complete())
            {
                let mut live = vec![];
                for child in &epic.children {
                    for name in reg.names().into_iter().filter(|n| reg.land(n) == "push") {
                        let Some(root) = reg.root(&name) else {
                            continue;
                        };
                        let present = push_branch_present(std::path::Path::new(&root), child);
                        if present && state(child) != Some("LANDED") {
                            live.push(format!("spira/{child} in {name}"));
                        }
                    }
                }
                if !live.is_empty() {
                    snap.unlanded.insert(epic.id, live);
                }
            }
        }
    }
    let mut raised = listed_raises;
    snap.rows = rows.map(|v| {
        v.into_iter()
            .map(|r| LifecycleRow {
                hold_review: raised.remove(&r.bead_id),
                version: r
                    .version
                    .as_deref()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0),
                lease_until_ms: r.lease_until.map(|s| s.max(0) as u64 * 1000),
                updated_at_ms: r.updated_at.map(|s| s.max(0) as u64 * 1000),
                id: r.bead_id,
                state: r.state,
                holds: r.holds,
                holder: r.holder,
                stack: r.stack,
                reason: r.reason,
                tip: r.tip,
                stack_tips: r.stack_tips,
                known_red: r.known_red,
                takeover_owner: r.takeover_owner,
            })
            .collect()
    });
    let plan = plan_labels(&snap.labels).join(",");
    let lookup = |k: &str| {
        req.pinned
            .get(k)
            .cloned()
            .or_else(|| spira_config::process::cfg(k).ok())
            .or_else(|| std::env::var(k).ok())
    };
    let now_s = (snap.now_ms / 1000) as i64;
    snap.plan_ready = plan_ready(e, &req.pinned, &plan, now_s, || {
        let o = sentinel::claim::dispatch_in(
            &["ready-count".to_string(), plan.clone()],
            &mut std::io::empty(),
            &lookup,
        );
        (o.code == 0).then(|| o.out.trim().parse().ok()).flatten()
    });
    // CHECK 2b's read: what strand would act on or escalate; unreadable is nothing to act on.
    let roots: Vec<std::path::PathBuf> = reg
        .iter()
        .flat_map(|r| r.names().into_iter().filter_map(|n| r.root(&n)))
        .map(std::path::PathBuf::from)
        .collect();
    snap.strand = strand_observe(&run, &roots, now_s);
    snap.diagnosis_lapse_ms =
        spira_config::hold_diagnosis::next_lapse(&run, now_s.max(0) as u64, "strand")
            .map(|s| s * 1000);
    let unitp = e.units().ok_or("no unit manager configured")?;
    let facts = unitp.facts(&landing_handle()?);
    snap.landing_active = matches!(
        facts.as_ref().map(|f| f.state),
        Ok(units::UnitState::Active | units::UnitState::Activating)
    );
    snap.land_age_secs = facts
        .ok()
        .filter(|f| {
            matches!(
                f.state,
                units::UnitState::Inactive | units::UnitState::Failed
            ) && f.exit.is_some()
        })
        .and_then(|f| f.since_ms)
        .map(|at| snap.now_ms.saturating_sub(at) / 1000);
    serde_json::to_string(&snap).map_err(|e| e.to_string())
}

/// `sentinel-pass.lc_event`: the row re-read live, then the CAS write; a row that moved since
/// the snapshot is refused.
pub fn lc_event<E: Host>(e: &E, spec: &EffectSpec) -> Result<String, String> {
    let w = write_of(&spec.input, LC_EVENT)?;
    let lc = client(e, spec.deadline_ms);
    let shown: serde_json::Value = serde_json::from_str(&answer(&lc, &["show", &w.id])?)
        .map_err(|e| format!("show {}: {e}", w.id))?;
    let state = shown["bead"]["state"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    if state != w.expect {
        return Err(format!("{} moved to {state} since the sweep read it", w.id));
    }
    let version = w.version.to_string();
    answer(
        &lc,
        &[
            "event",
            "bead",
            &w.id,
            "--expect",
            &w.expect,
            "--version",
            &version,
            "--actor",
            "sentinel",
            "--kind",
            &w.kind,
        ],
    )
}

pub fn lc_hold<E: Host>(e: &E, spec: &EffectSpec) -> Result<String, String> {
    let w = write_of(&spec.input, LC_HOLD)?;
    answer(
        &client(e, spec.deadline_ms),
        &["hold", &w.id, &w.kind, &w.text, "sentinel"],
    )
}

pub fn lc_unhold<E: Host>(e: &E, spec: &EffectSpec) -> Result<String, String> {
    let w = write_of(&spec.input, LC_UNHOLD)?;
    answer(
        &client(e, spec.deadline_ms),
        &["unhold", &w.id, &w.kind, "sentinel"],
    )
}

pub fn lc_fact<E: Host>(e: &E, spec: &EffectSpec) -> Result<String, String> {
    let w = write_of(&spec.input, LC_FACT)?;
    let kind = FactKind::parse(&w.kind)
        .ok_or_else(|| format!("{LC_FACT}: unknown fact kind {:?} for {}", w.kind, w.id))?;
    answer(
        &client(e, spec.deadline_ms),
        &[
            "fact",
            "add",
            &w.id,
            "--kind",
            kind.as_str(),
            "--actor",
            "harness",
            "--cause",
            &w.cause,
        ],
    )
}

pub fn lc_close<E: Host>(e: &E, spec: &EffectSpec) -> Result<String, String> {
    let w = write_of(&spec.input, LC_CLOSE)?;
    let r = client(e, spec.deadline_ms)
        .call_stdin(
            &["close", &w.id, "--reason-file", "-", "--actor", "sentinel"],
            &w.text,
        )
        .map_err(|e| e.to_string())?;
    if r.code == 0 {
        Ok(r.out)
    } else {
        Err(format!(
            "spira-lc close {} exited {}: {}",
            w.id,
            r.code,
            r.why()
        ))
    }
}

/// `sentinel-pass.content_note`: the bead's notes, through the store's `work` door.
pub fn content_note<E: Host>(e: &E, spec: &EffectSpec) -> Result<String, String> {
    let w = write_of(&spec.input, CONTENT_NOTE)?;
    let r = client(e, spec.deadline_ms)
        .call_stdin(&["work", &w.id, "note", "-"], &w.text)
        .map_err(|e| e.to_string())?;
    if r.code == 0 {
        Ok(r.out)
    } else {
        Err(format!(
            "spira-lc work {} note exited {}: {}",
            w.id,
            r.code,
            r.why()
        ))
    }
}

/// `sentinel-pass.content_label`: a label added or removed through the store's content door.
pub fn content_label<E: Host>(e: &E, spec: &EffectSpec) -> Result<String, String> {
    let w = write_of(&spec.input, CONTENT_LABEL)?;
    let op = if w.op == "add" { "add" } else { "remove" };
    answer(
        &client(e, spec.deadline_ms),
        &["content", "label", op, &w.id, &w.label],
    )
}

/// `sentinel-pass.recompute_blocked` (bd `recompute-blocked`): the store's content door does
/// not serve the verb, so it is refused naming it, never a bd child.
pub fn recompute_blocked(spec: &EffectSpec) -> Result<String, String> {
    Err(format!(
        "{}: unserved — the store's content door has no `recompute-blocked` verb",
        spec.name
    ))
}

/// `sentinel-pass.strand`: CHECK 2b's act, strand's own check in-process.
pub fn strand(_: &EffectSpec) -> Result<String, String> {
    sentinel::edge::strand_act()
}

/// `sentinel-pass.pilgrimage_close`: CHECK 1's delivery, then the close. Every subscriber is
/// told first; one that cannot be reached leaves the epic open with a note and fails the
/// effect, so the marker drops and the next pass retries.
pub fn pilgrimage_close<E: Host>(e: &E, spec: &EffectSpec) -> Result<String, String> {
    use sentinel::pilgrimage::{self, Address};
    let w = write_of(&spec.input, PILGRIMAGE_CLOSE)?;
    let lc = client(e, spec.deadline_ms);
    let operator = spira_config::process::cfg("SPIRA_OPERATOR_ACTOR").unwrap_or_default();
    let mut failed = vec![];
    for addr in &w.subscribers {
        let delivered = match pilgrimage::address(addr, &operator) {
            Address::Operator => {
                let body = pilgrimage::note_body(&w.subject, &w.id, &w.text);
                sentinel::ask::send(&sentinel::ask::Mail {
                    mailbox: "operator",
                    from: "Pilgrimage <pilgrimage@spira>",
                    subject: &w.subject,
                    kind: "note",
                    default: "",
                    body: &body,
                    bead: "",
                    own_dedup: false,
                })
            }
            Address::Bead(id) => lc
                .call_stdin(
                    &["content", "note", &id, "--stdin"],
                    &format!("{}\n{}", w.subject, w.text),
                )
                .map_err(|e| e.to_string())
                .and_then(|r| if r.code == 0 { Ok(()) } else { Err(r.why()) }),
            Address::Log => Ok(()),
            Address::Unknown(a) => Err(format!("unknown subscriber address '{a}'")),
        };
        if let Err(why) = delivered {
            failed.push(format!("{addr}: {why}"));
        }
    }
    if !failed.is_empty() {
        let _ = lc.call_stdin(
            &["content", "note", &w.id, "--stdin"],
            pilgrimage::UNDELIVERED_NOTE,
        );
        return Err(format!("{}: DELIVERY FAILED — {}", w.id, failed.join("; ")));
    }
    answer(
        &lc,
        &[
            "close-epic",
            &w.id,
            &pilgrimage::close_reason(w.total, &w.subscribers),
        ],
    )
    .map(|_| w.subject.clone())
}

/// `sentinel-pass.ask`: one question to the Concierge, in-process over the mail library.
/// `subject`, `text` (the body), `cause` (the default) and `id` (the bead it is about).
pub fn ask(spec: &EffectSpec) -> Result<String, String> {
    let w = write_of(&spec.input, ASK)?;
    sentinel::ask::send(&concierge_question(&w)).map(|()| w.subject.clone())
}

fn concierge_question(w: &Write) -> sentinel::ask::Mail<'_> {
    sentinel::ask::Mail {
        mailbox: "concierge",
        from: "Sentinel <sentinel@spira>",
        subject: &w.subject,
        kind: "question",
        default: &w.cause,
        body: &w.text,
        bead: &w.id,
        own_dedup: true,
    }
}

/// `sentinel-pass.incident_event`: one `events.log` line, in-process; fails if it is not written.
pub fn incident_event(spec: &EffectSpec) -> Result<String, String> {
    let w = write_of(&spec.input, INCIDENT_EVENT)?;
    sentinel::edge::incident_event(&w.kind, &w.id, &w.subject, &w.text)
}

/// The binary that hosts CHECK 8's inference leg, and the verb that selects it.
pub const REFLECT_BIN: &str = "spira-runtime";
pub const REFLECT_VERB: &str = "reflect";

pub fn reflect_argv(bin: &std::path::Path, ids: &[String]) -> Vec<String> {
    let mut argv = vec![bin.to_string_lossy().into_owned(), REFLECT_VERB.into()];
    argv.extend(ids.iter().cloned());
    argv
}

/// The bead ids a reflect unit was started with: each argument may carry several, space-separated.
pub fn reflect_ids(args: impl IntoIterator<Item = String>) -> Vec<String> {
    args.into_iter()
        .flat_map(|a| a.split_whitespace().map(str::to_string).collect::<Vec<_>>())
        .collect()
}

/// `sentinel-pass.reflect`: CHECK 8's inference leg as a unit (`spira-runtime reflect <ids>`),
/// appending to `$SPIRA_RUN/reflect.log`; one model call runs for minutes.
pub fn reflect<E: Host>(e: &E, spec: &EffectSpec) -> Result<String, String> {
    let w = write_of(&spec.input, REFLECT)?;
    let reflect_bin =
        spira_config::release_env::tool(REFLECT_BIN).map_err(|e| format!("{REFLECT}: {e}"))?;
    let pass_env = [
        "PATH",
        "SPIRA_RELEASE",
        "SPIRA_TOML",
        "HOME",
        "SPIRA_HOME",
        "SPIRA_RUN",
    ];
    let env = pass_env
        .iter()
        .filter_map(|k| std::env::var(k).ok().map(|v| (k.to_string(), v)))
        .collect();
    let argv = reflect_argv(std::path::Path::new(&reflect_bin), &w.ids);
    let unit = units::UnitSpec {
        task: NAME.into(),
        key: format!("reflect-{:016x}", runtime::event::fnv1a(&spec.input)),
        argv,
        env,
        cwd: None,
    };
    let props = units::UnitProps {
        output_append: Some(e.run_dir().join("reflect.log")),
        runtime_max_ms: Some((sentinel::reflect::AGENT_TIMEOUT_SECS + 60) * 1000),
        ..units::UnitProps::default()
    };
    let input =
        serde_json::to_string(&units::StartSpec { unit, props }).map_err(|e| e.to_string())?;
    e.unit(&EffectSpec::keyed(
        units::UNIT_START,
        spec.key.clone(),
        input,
        spec.deadline_ms,
    ))
}

/// `sentinel-pass.stop_holder`: hel stops whatever still works in the bead's worktree.
pub fn stop_holder<E: Host>(e: &E, spec: &EffectSpec) -> Result<String, String> {
    let w = write_of(&spec.input, STOP_HOLDER)?;
    let units = e.units().ok_or("no unit manager configured")?;
    sentinel::hel_verbs::stop_holder(&w.id, units)
        .map(|()| format!("stopped the holder of {}", w.id))
}

/// `sentinel-pass.stop_doomed`: both rows re-read live; one no longer WORKING on that stack, or a
/// prerequisite no longer red at that tip, is refused, a stop already pending is left alone, else the dwarf's heartbeat is asked to stop.
pub fn stop_doomed<E: Host>(e: &E, spec: &EffectSpec) -> Result<String, String> {
    let w = write_of(&spec.input, STOP_DOOMED)?;
    let lc = client(e, spec.deadline_ms);
    let shown: serde_json::Value = serde_json::from_str(&answer(&lc, &["show", &w.id])?)
        .map_err(|e| format!("show {}: {e}", w.id))?; // BDQ_READ_CONSIDERED="the spira-lc lifecycle door, not a bd read"
    let bead = &shown["bead"];
    let state = bead["state"].as_str().unwrap_or_default();
    let stacked = sentinel::model::parse_stack_tips(bead.get("stack"))
        .get(&w.label)
        .is_some_and(|t| *t == w.cause);
    if state != "WORKING" || !stacked {
        return Err(format!(
            "{} is {state}, no longer working stacked on {} at {}",
            w.id, w.label, w.cause
        ));
    }
    let prereq: serde_json::Value = serde_json::from_str(&answer(&lc, &["show", &w.label])?)
        .map_err(|e| format!("show {}: {e}", w.label))?; // BDQ_READ_CONSIDERED="the spira-lc lifecycle door, not a bd read"
    let red = matches!(prereq["bead"]["known_red"].as_i64(), Some(1))
        || prereq["bead"]["known_red"].as_str() == Some("1");
    if !red || prereq["bead"]["tip"].as_str() != Some(w.cause.as_str()) {
        return Err(format!("{} is no longer known red at {}", w.label, w.cause));
    }
    let run = &e.run_dir();
    if dwarf::stop::requested(run, &w.id) {
        return Ok(format!("a stop is already pending on {}", w.id));
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    dwarf::stop::request(run, &w.id, &w.text, now)
}

/// `sentinel-pass.landing_start`: the landing leg as a unit under the naming rule.
pub fn landing_start<E: Host>(e: &E, spec: &EffectSpec) -> Result<String, String> {
    let units = e.units().ok_or("no unit manager configured")?;
    if matches!(
        units.facts(&landing_handle()?).map(|f| f.state),
        Ok(units::UnitState::Active | units::UnitState::Activating)
    ) {
        return Err("a landing is already in flight".into());
    }
    let w = write_of(&spec.input, LANDING_START)?;
    if w.log_cap_mb > 0 {
        if let Err(err) = queue::ops::rotate_landing_log(
            e.run_dir(),
            w.log_cap_mb.saturating_mul(1024 * 1024),
            w.log_keep as usize,
        ) {
            if err.kind() != std::io::ErrorKind::NotFound {
                eprintln!("sentinel-pass: landing.log rotation failed: {err}");
            }
        }
    }
    let landing = spira_config::release_env::tool("landing-pass")
        .map_err(|e| format!("{LANDING_START}: {e}"))?;
    let pass_env = [
        "PATH",
        "SPIRA_RELEASE",
        "SPIRA_TOML",
        "HOME",
        "SPIRA_HOME",
        "SPIRA_RUN",
        "SPIRA_DB",
        "SPIRA_REPO",
        "SPIRA_REPO_MAP",
    ];
    let env = pass_env
        .iter()
        .filter_map(|k| std::env::var(k).ok().map(|v| (k.to_string(), v)))
        .collect();
    let unit = units::UnitSpec {
        task: NAME.into(),
        key: LANDING_KEY.into(),
        argv: vec![landing, "land".into()],
        env,
        cwd: None,
    };
    let props = landing_props(&w, e.run_dir());
    let input =
        serde_json::to_string(&units::StartSpec { unit, props }).map_err(|e| e.to_string())?;
    e.unit(&EffectSpec::keyed(
        units::UNIT_START,
        spec.key.clone(),
        input,
        spec.deadline_ms,
    ))
}

/// The properties CHECK 6's `systemd-run` gave the landing leg (`sentinel/src/dispatch.rs`):
/// `RuntimeMaxSec=SPIRA_LAND_MAXSEC` (none when it is 0) and both streams appended to
/// `$SPIRA_RUN/landing.log`, the tail the land escalation quotes.
pub fn landing_props(w: &Write, run_dir: &std::path::Path) -> units::UnitProps {
    units::UnitProps {
        runtime_max_ms: (w.max_secs > 0).then_some(w.max_secs * 1000),
        output_append: Some(run_dir.join("landing.log")),
        ..units::UnitProps::default()
    }
}

/// `sentinel-pass.phase_metric`: one `sentinel-phase` row in the metrics store.
pub fn phase_metric<E: Host>(e: &E, input: &str) -> Result<String, String> {
    let v: serde_json::Value =
        serde_json::from_str(input).map_err(|e| format!("{PHASE_METRIC}: {e}"))?;
    let fields: Vec<(String, serde_json::Value)> = v
        .as_object()
        .map(|o| o.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
        .unwrap_or_default();
    tsd::store::Pusher::new(e.metrics_endpoint().map(String::from))
        .push("sentinel-phase", &tsd::now_iso(), &fields)
        .map_err(|e| e.to_string())?;
    Ok("sentinel-phase".into())
}

/// `sentinel-pass.alarm`: an incident raised or its held references cleared, as the deciders ask.
pub fn alarm<E: Host>(e: &E, input: &str) -> Result<String, String> {
    use deciders::sentinel_wire::Alarm;
    use watchtower::incident::{self, Finding};
    let alarm: Alarm = serde_json::from_str(input).map_err(|e| format!("{ALARM}: {e}"))?;
    match alarm {
        Alarm::Raise {
            title,
            body,
            priority,
            reference,
            cause,
            if_due,
            escalates,
        } => {
            let cfg = spira_config::process::cfg;
            let mut found =
                Finding::new(&cfg("SPIRA_DB")?, &cfg("SPIRA_HOME_REPO")?, &title, &body)
                    .priority(priority)
                    .reference(&reference)
                    .cause(cause);
            found.fenrir_exempt = !escalates;
            let raised = if if_due {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs() as i64);
                incident::alarm_if_due(e.run_dir(), now, &found) != incident::AlarmOutcome::Failed
            } else {
                incident::alarm(&found)
            };
            if raised {
                Ok(reference)
            } else {
                Err(format!("{ALARM}: {reference} was not filed"))
            }
        }
        Alarm::Clear { references } => {
            let failed: Vec<String> = references
                .iter()
                .filter_map(|r| incident::clear(r).err().map(|e| format!("{r}: {e}")))
                .collect();
            if failed.is_empty() {
                Ok(format!("{} cleared", references.len()))
            } else {
                Err(format!("{ALARM}: {}", failed.join("; ")))
            }
        }
    }
}

/// `sentinel-pass.throttle`: the queue throttle's stamp written or removed, and said on its topic.
pub fn throttle<E: Host>(e: &E, input: &str) -> Result<String, String> {
    let named = watchtower::process::getenv("SPIRA_THROTTLE_STAMP");
    set_stamp(
        &deciders::sentinel_wire::stamp_path(named, e.run_dir()),
        input,
    )
}

fn set_stamp(stamp: &std::path::Path, input: &str) -> Result<String, String> {
    use deciders::sentinel_wire::Throttle;
    let to = spira_pub::report::Reporter {
        bus: Default::default(),
        name: "throttle".into(),
    };
    match serde_json::from_str(input).map_err(|e| format!("{THROTTLE}: {e}"))? {
        Throttle::Engage {
            since,
            depth,
            since_land_m,
        } => {
            let body = format!("since={since} depth={depth} since_land={since_land_m}m\n");
            std::fs::write(stamp, body).map_err(|e| format!("{THROTTLE}: {e}"))?;
            let said =
                serde_json::json!({"since": since, "depth": depth, "since_land_m": since_land_m});
            to.say(spira_pub::topics::QUEUE_THROTTLE, Some(&said));
            Ok("engaged".into())
        }
        Throttle::Lift => {
            match std::fs::remove_file(stamp) {
                Ok(()) => to.say(spira_pub::topics::QUEUE_THROTTLE, None),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("{THROTTLE}: {e}")),
            }
            Ok("lifted".into())
        }
    }
}

/// `sentinel-pass.condition`: a host check's standing condition raised unless an unfinished bead
/// holds it, or a cleared one ended with the beads that held it.
pub fn condition<E: Host>(e: &E, input: &str) -> Result<String, String> {
    use deciders::host_checks_wire::{CondAct, DEDUPED, HELD, NOTED};
    use watchtower::conditions::{self, Raised};
    let act: CondAct = serde_json::from_str(input).map_err(|e| format!("{CONDITION}: {e}"))?;
    let lc = LcClient::configured()?;
    match act {
        CondAct::Raise {
            reference,
            title,
            body,
            priority,
            cause,
            ..
        } => {
            let cfg = spira_config::process::cfg;
            let f = watchtower::incident::Finding::new(
                &cfg("SPIRA_DB")?,
                &cfg("SPIRA_HOME_REPO")?,
                &title,
                &body,
            )
            .priority(priority)
            .reference(&reference)
            .cause(cause);
            Ok(match conditions::raise(&lc, &f)? {
                Raised::Noted => NOTED,
                Raised::Deduped => DEDUPED,
                Raised::Held => HELD,
            }
            .to_string())
        }
        CondAct::Clear { reference, .. } => {
            let lc_bin = spira_store::lifecycle_row::lc_bin()?;
            conditions::clear(e.run_dir(), &lc, &lc_bin, &reference)?;
            Ok(format!("{reference} cleared"))
        }
    }
}

/// `sentinel-pass.unit_restart`: one unit restarted through the host's unit manager.
pub fn unit_restart<E: Host>(e: &E, input: &str) -> Result<String, String> {
    let r: deciders::host_checks_wire::Restart =
        serde_json::from_str(input).map_err(|e| format!("{UNIT_RESTART}: {e}"))?;
    e.units()
        .ok_or("no unit manager configured")?
        .restart(&units::UnitHandle::named(&r.unit))
        .map(|()| format!("{} restarted", r.unit))
        .map_err(|e| format!("{UNIT_RESTART}: {}: {}", r.unit, e.0))
}

/// `sentinel-pass.sccache_note`: the sccache server's health in the gate-death ledger.
pub fn sccache_note<E: Host>(e: &E, input: &str) -> Result<String, String> {
    let n: deciders::host_checks_wire::SccacheNote =
        serde_json::from_str(input).map_err(|e| format!("{SCCACHE_NOTE}: {e}"))?;
    spira_config::gate_death::note_sccache(
        &spira_config::gate_death::ledger_sccache(e.run_dir()),
        n.at,
        n.wedged,
        &n.named,
    );
    Ok(if n.wedged { "wedged" } else { "healthy" }.into())
}

/// `sentinel-pass.deploy`: a landing deploy retried, or a marker the release in force carries cleared.
pub fn deploy<E: Host>(e: &E, input: &str) -> Result<String, String> {
    use deciders::deploy_fault_check::{Act, Answer};
    use std::path::{Path, PathBuf};
    use watchtower::deploy_fault::{self as df, Retry};
    let act: Act = serde_json::from_str(input).map_err(|err| format!("{DEPLOY}: {err}"))?;
    let r = match act {
        Act::Clear { name, dir, head } => {
            return df::clear(Path::new(&dir), e.run_dir(), &name, &head)
                .map_err(|err| format!("{DEPLOY}: {err}"))
        }
        Act::Retry(r) => r,
    };
    let cfg = df::Cfg {
        release_bin: r.release_bin.clone(),
        build_timeout_secs: r.build_timeout_secs,
        releases: r.releases.as_ref().map(PathBuf::from),
        units: units::host(watchtower::process::getenv("SPIRA_SYSTEMCTL").as_deref()),
    };
    let tried = df::retry(
        &cfg,
        Path::new(&r.dir),
        &df::stamp_path(e.run_dir(), &r.name),
        df::Attempt {
            head: &r.head,
            at: r.at,
            identity: &r.identity,
            built: cfg.releases.as_deref(),
            behind: (&r.current, &r.state, &r.repo),
            host_fault: r.host_fault,
        },
    );
    let answer = match tried {
        Retry::Activated(how) => Answer::Activated(how),
        Retry::Failed(why) => Answer::Failed(why),
        Retry::Not(why) => Answer::Not(why),
    };
    serde_json::to_string(&answer).map_err(|err| format!("{DEPLOY}: {err}"))
}

/// `sentinel-pass.host_section`: the pressure band published, then the host section.
pub fn host_section<E: Host>(e: &E) -> Result<String, String> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    watchtower::host_real::publish(e.run_dir(), now)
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
                "planning/",
                "deliveries/",
                "asks/",
                "telemetry/sections/",
            ],
            looks: &["events/", "locks/lifecycle/", "facts/", "history/"],
        },
        plane: runtime::Plane::Work,
        signal: &[],
        boot: SentinelPass::boot,
        cadence_ms: |_| CADENCE_MS,
        files: |s| {
            [
                task_kernel::dirs::run_files(s),
                task_kernel::dirs::repo_map_files(s),
                task_kernel::dirs::release_dirs(s),
                vec![spira_config::hold_diagnosis::dir(s.run_dir())],
            ]
            .concat()
        },
        units: |_| vec![],
        forge: &[],
        topics: &[
            task_kernel::topics::ALL_REF_TOPICS,
            spira_pub::topics::DENY_LIST,
            spira_pub::topics::WORLD_STATE,
            spira_pub::topics::STOPS,
        ],
        period: None,
        effects: EFFECTS,
        runners: &[
            (OBSERVE, |e, _, s| observe(e, &s.input)),
            (LC_EVENT, |e, _, s| lc_event(e, s)),
            (LC_HOLD, |e, _, s| lc_hold(e, s)),
            (LC_UNHOLD, |e, _, s| lc_unhold(e, s)),
            (LC_FACT, |e, _, s| lc_fact(e, s)),
            (LC_CLOSE, |e, _, s| lc_close(e, s)),
            (CONTENT_LABEL, |e, _, s| content_label(e, s)),
            (CONTENT_NOTE, |e, _, s| content_note(e, s)),
            (RECOMPUTE_BLOCKED, |_, _, s| recompute_blocked(s)),
            (STOP_HOLDER, |e, _, s| stop_holder(e, s)),
            (STOP_DOOMED, |e, _, s| stop_doomed(e, s)),
            (LANDING_START, |e, _, s| landing_start(e, s)),
            (STRAND, |_, _, s| strand(s)),
            (PILGRIMAGE_CLOSE, |e, _, s| pilgrimage_close(e, s)),
            (ASK, |_, _, s| ask(s)),
            (INCIDENT_EVENT, |_, _, s| incident_event(s)),
            (REFLECT, |e, _, s| reflect(e, s)),
            (PHASE_METRIC, |e, _, s| phase_metric(e, &s.input)),
            (ALARM, |e, _, s| alarm(e, &s.input)),
            (THROTTLE, |e, _, s| throttle(e, &s.input)),
            (CONDITION, |e, _, s| condition(e, &s.input)),
            (UNIT_RESTART, |e, _, s| unit_restart(e, &s.input)),
            (SCCACHE_NOTE, |e, _, s| sccache_note(e, &s.input)),
            (DEPLOY, |e, _, s| deploy(e, &s.input)),
            (HOST_SECTION, |e, _, _| host_section(e)),
        ],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: |s| SentinelPass::from_settings(s).registration(),
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    ("sentinel-pass.alarm", runtime::pools::EffectClass::Store),
    (
        "sentinel-pass.condition",
        runtime::pools::EffectClass::Store,
    ),
    ("sentinel-pass.deploy", runtime::pools::EffectClass::Host),
    (
        "sentinel-pass.host_section",
        runtime::pools::EffectClass::Host,
    ),
    (
        "sentinel-pass.sccache_note",
        runtime::pools::EffectClass::Host,
    ),
    (
        "sentinel-pass.unit_restart",
        runtime::pools::EffectClass::Unit,
    ),
    ("sentinel-pass.ask", runtime::pools::EffectClass::Store),
    (
        "sentinel-pass.content_label",
        runtime::pools::EffectClass::Store,
    ),
    (
        "sentinel-pass.content_note",
        runtime::pools::EffectClass::Store,
    ),
    (
        "sentinel-pass.incident_event",
        runtime::pools::EffectClass::Store,
    ),
    (
        "sentinel-pass.landing_start",
        runtime::pools::EffectClass::Unit,
    ),
    ("sentinel-pass.lc_close", runtime::pools::EffectClass::Store),
    ("sentinel-pass.lc_event", runtime::pools::EffectClass::Store),
    ("sentinel-pass.lc_fact", runtime::pools::EffectClass::Store),
    ("sentinel-pass.lc_hold", runtime::pools::EffectClass::Store),
    (
        "sentinel-pass.lc_unhold",
        runtime::pools::EffectClass::Store,
    ),
    ("sentinel-pass.observe", runtime::pools::EffectClass::Store),
    (
        "sentinel-pass.phase_metric",
        runtime::pools::EffectClass::Host,
    ),
    (
        "sentinel-pass.pilgrimage_close",
        runtime::pools::EffectClass::Store,
    ),
    (
        "sentinel-pass.recompute_blocked",
        runtime::pools::EffectClass::Store,
    ),
    ("sentinel-pass.reflect", runtime::pools::EffectClass::Unit),
    (
        "sentinel-pass.stop_holder",
        runtime::pools::EffectClass::Unit,
    ),
    (
        "sentinel-pass.stop_doomed",
        runtime::pools::EffectClass::Store,
    ),
    ("sentinel-pass.strand", runtime::pools::EffectClass::Store),
    ("sentinel-pass.throttle", runtime::pools::EffectClass::Host),
];
#[cfg(test)]
mod landing_unit_tests {
    use super::*;

    #[test_id(thuc0sg)]
    #[test]
    fn the_declared_landing_run_unit_is_the_one_the_landing_leg_runs_as() {
        assert_eq!(
            Ok(LANDING_RUN_UNIT.to_string()),
            runtime::units::unit_name(NAME, LANDING_KEY).map_err(|e| e.to_string())
        );
    }
}

#[cfg(test)]
mod runner_tests {
    use super::*;

    fn engage() -> String {
        r#"{"engage":{"since":"2026-01-01T00:00:00Z","depth":9,"since_land_m":4}}"#.into()
    }

    #[test_id(trz692x)]
    #[test]
    fn an_engage_writes_the_stamp_and_a_lift_removes_it_and_a_lift_with_none_is_not_a_failure() {
        let dir = testkit::TempDir::new("throttle-stamp");
        let stamp = dir.path().join("queue-throttled");
        assert_eq!(set_stamp(&stamp, &engage()), Ok("engaged".into()));
        assert_eq!(
            std::fs::read_to_string(&stamp).unwrap(),
            "since=2026-01-01T00:00:00Z depth=9 since_land=4m\n"
        );
        assert_eq!(set_stamp(&stamp, r#""lift""#), Ok("lifted".into()));
        assert!(!stamp.exists());
        assert_eq!(set_stamp(&stamp, r#""lift""#), Ok("lifted".into()));
    }

    #[test_id(t01jdrb)]
    #[test]
    fn a_stamp_that_cannot_be_written_or_removed_fails_the_effect() {
        let dir = testkit::TempDir::new("throttle-stamp-fail");
        let stamp = dir.path().join("absent").join("queue-throttled");
        assert!(set_stamp(&stamp, &engage()).is_err());
        let held = dir.path().join("held");
        std::fs::create_dir_all(held.join("inner")).unwrap();
        assert!(set_stamp(&held, r#""lift""#).is_err());
    }

    struct RunAt(std::path::PathBuf, Option<units::ScriptedUnits>);

    impl Host for RunAt {
        fn run_dir(&self) -> &std::path::Path {
            &self.0
        }
        fn lc_socket(&self) -> &std::path::Path {
            &self.0
        }
        fn metrics_endpoint(&self) -> Option<&str> {
            None
        }
        fn units(&self) -> Option<&dyn runtime::units::Units> {
            self.1.as_ref().map(|u| u as &dyn runtime::units::Units)
        }
        fn held_registry(
            &self,
            _: &std::path::Path,
            _: &std::path::Path,
        ) -> spira_config::repos::Registry {
            Default::default()
        }
        fn unit(&self, _: &EffectSpec) -> Result<String, String> {
            Err("no units".into())
        }
    }

    #[test_id(tozvcmq)]
    #[test]
    fn a_unit_restart_restarts_the_named_unit_and_one_the_manager_refuses_fails_the_effect() {
        let scripted =
            units::ScriptedUnits::new(std::sync::Arc::new(runtime::ports::VirtualClock::new(0)));
        scripted.install(
            "spira-sccache.service",
            units::UnitFacts {
                state: units::UnitState::Active,
                main_pid: None,
                exit: None,
                since_ms: None,
            },
        );
        let host = RunAt(std::path::PathBuf::new(), Some(scripted));
        let restart = |unit: &str| {
            let r = deciders::host_checks_wire::Restart { unit: unit.into() };
            unit_restart(&host, &serde_json::to_string(&r).unwrap())
        };
        assert_eq!(
            restart("spira-sccache.service"),
            Ok("spira-sccache.service restarted".into())
        );
        assert!(restart("spira-absent.service").is_err());
        assert_eq!(
            host.1.as_ref().unwrap().calls(),
            [
                "restart spira-sccache.service",
                "restart spira-absent.service"
            ]
        );
        let none = RunAt(std::path::PathBuf::new(), None);
        let r = deciders::host_checks_wire::Restart {
            unit: "spira-sccache.service".into(),
        };
        assert!(unit_restart(&none, &serde_json::to_string(&r).unwrap()).is_err());
    }

    #[test_id(txslge7)]
    #[test]
    fn an_sccache_note_appends_its_answer_to_the_run_directorys_ledger() {
        let dir = testkit::TempDir::new("sccache-note");
        let host = RunAt(dir.path().to_path_buf(), None);
        let note = |at: u64, wedged: bool| {
            let n = deciders::host_checks_wire::SccacheNote {
                at,
                wedged,
                named: "spira-gate-a".into(),
            };
            sccache_note(&host, &serde_json::to_string(&n).unwrap())
        };
        assert_eq!(note(100, true), Ok("wedged".into()));
        assert_eq!(note(101, false), Ok("healthy".into()));
        let ledger =
            std::fs::read_to_string(spira_config::gate_death::ledger_sccache(dir.path())).unwrap();
        assert_eq!(
            ledger,
            "100\twedged\tspira-gate-a\n101\thealthy\tspira-gate-a\n"
        );
    }

    #[test_id(t5k340k)]
    #[test]
    fn a_deploy_clear_removes_the_marker_naming_its_head_the_stamp_and_the_blind_file() {
        let dir = testkit::TempDir::new("deploy-clear");
        let (run, repo) = (dir.path().join("run"), dir.path().join("queue/alpha"));
        std::fs::create_dir_all(&run).unwrap();
        std::fs::create_dir_all(&repo).unwrap();
        let files = [
            repo.join("deploy-fault"),
            run.join("deploy-fault-retry.alpha"),
            run.join("deploy-fault-blind.alpha"),
        ];
        let clear = |head: &str| {
            let act = deciders::deploy_fault_check::Act::Clear {
                name: "alpha".into(),
                dir: repo.display().to_string(),
                head: head.into(),
            };
            deploy(
                &RunAt(run.clone(), None),
                &serde_json::to_string(&act).unwrap(),
            )
        };
        std::fs::write(&files[0], "beef01 a.service: restart failed\n").unwrap();
        for f in &files[1..] {
            std::fs::write(f, "beef01 100\n").unwrap();
        }
        assert!(clear("cafe02").is_ok());
        assert!(files[0].exists(), "a later fault's marker was cleared");
        assert!(!files[1].exists() && !files[2].exists());
        assert!(clear("beef01").unwrap().contains("marker cleared"));
        assert!(files.iter().all(|f| !f.exists()));
        assert!(clear("beef01").is_ok());
    }
}

#[cfg(test)]
mod decision_tests {
    use super::*;
    use runtime::taskrig::TaskRig;

    fn row(id: &str, state: &str) -> LifecycleRow {
        LifecycleRow {
            id: id.into(),
            state: state.into(),
            version: 4,
            ..LifecycleRow::default()
        }
    }

    fn snap() -> Snapshot {
        Snapshot {
            rows: Some(vec![]),
            beads: Some(vec![]),
            world_running: true,
            now_ms: 1_000_000,
            reclaim_grace_secs: 60,
            land_stale_secs: 600,
            land_escalate_every_secs: 3_600,
            inference_every_secs: 900,
            ..Snapshot::default()
        }
    }

    fn effects(acts: &[Act]) -> Vec<&str> {
        acts.iter().map(|a| a.effect.as_str()).collect()
    }

    fn working(id: &str, lease_ms: u64) -> LifecycleRow {
        LifecycleRow {
            lease_until_ms: Some(lease_ms),
            holder: Some("sess".into()),
            ..row(id, "WORKING")
        }
    }

    #[test_id(tdu9j2f)]
    #[test]
    fn the_state_table_moves_a_landing_start_to_waiting_and_refuses_a_probe_answer_while_idle() {
        assert_eq!(
            step(State::Acting, Trigger::LandingStarted),
            Ok(State::AwaitingLanding)
        );
        assert_eq!(
            step(State::AwaitingLanding, Trigger::OtherUnitRan),
            Ok(State::AwaitingLanding)
        );
        let refused = step(State::Idle, Trigger::ProbeOk).unwrap_err();
        assert!(
            refused.contains("Idle") && refused.contains("ProbeOk"),
            "{refused}"
        );
    }

    #[test_id(tr2jkd4)]
    #[test]
    fn a_world_with_nothing_landable_starts_no_landing_leg_and_goes_idle() {
        let (next, acts) = decide(&Carry::default(), &snap());
        assert!(acts.is_empty(), "{acts:?}");
        assert_eq!(next.state, State::Idle);
    }

    #[test_id(t0ythfw)]
    #[test]
    fn a_submitted_row_starts_the_landing_leg_with_its_pinned_limits_and_waits_for_it() {
        let mut s = snap();
        s.rows = Some(vec![row("b1", "SUBMITTED")]);
        s.land_maxsec = 900;
        s.land_log_cap_mb = 7;
        s.land_log_keep = 3;
        let (next, acts) = decide(&Carry::default(), &s);
        assert_eq!(effects(&acts), [LANDING_START]);
        assert_eq!(acts[0].key, LANDING_UNIT);
        let w: Write = serde_json::from_str(&acts[0].input).unwrap();
        assert_eq!((w.max_secs, w.log_cap_mb, w.log_keep), (900, 7, 3));
        assert_eq!(next.state, State::AwaitingLanding);
    }

    #[test_id(tecfyue)]
    #[test]
    fn no_landing_leg_starts_while_one_runs_or_the_world_is_halted_or_skewed() {
        let mut s = snap();
        s.rows = Some(vec![row("b1", "CERTIFIED")]);
        for mutate in [
            (|s: &mut Snapshot| s.landing_active = true) as fn(&mut Snapshot),
            |s| s.world_running = false,
            |s| s.skew = Some("old release".into()),
        ] {
            let mut t = s.clone();
            mutate(&mut t);
            assert!(decide(&Carry::default(), &t).1.is_empty());
        }
    }

    #[test_id(t08yus0)]
    #[test]
    fn rows_that_could_not_be_read_count_as_landable_work_and_a_rejudge_does_too() {
        let mut s = snap();
        s.rows = None;
        assert_eq!(effects(&decide(&Carry::default(), &s).1), [LANDING_START]);
        s.rows = Some(vec![row("b", "OPEN")]);
        assert!(decide(&Carry::default(), &s).1.is_empty());
        s.rejudge = vec!["b".into()];
        assert_eq!(effects(&decide(&Carry::default(), &s).1), [LANDING_START]);
    }

    #[test_id(thvzwr5)]
    #[test]
    fn a_working_row_past_its_grace_with_a_live_holder_is_stopped_and_not_reclaimed_in_that_pass() {
        let mut s = snap();
        s.rows = Some(vec![working("w", 1_000_000 - 120_000)]);
        s.holder_alive.insert("w".into(), true);
        let (_, acts) = decide(&Carry::default(), &s);
        assert!(effects(&acts).contains(&STOP_HOLDER));
        assert!(!effects(&acts).contains(&LC_EVENT));
    }

    #[test_id(tyhtcev)]
    #[test]
    fn a_working_row_whose_holder_died_is_reclaimed_by_a_versioned_event() {
        let mut s = snap();
        s.rows = Some(vec![working("w", 1_000_000 - 5_000)]);
        let (_, acts) = decide(&Carry::default(), &s);
        let ev = acts
            .iter()
            .find(|a| a.effect == LC_EVENT)
            .expect("a reclaim");
        assert_eq!(ev.key, "w:4:HolderDead");
        let w: Write = serde_json::from_str(&ev.input).unwrap();
        assert_eq!((w.version, w.expect.as_str()), (4, "WORKING"));
        assert!(effects(&acts).contains(&LC_FACT));
    }

    #[test_id(t93lhm1)]
    #[test]
    fn a_lease_still_in_force_is_left_alone_and_so_is_everything_when_the_reaper_is_off() {
        let mut s = snap();
        s.rows = Some(vec![working("w", 2_000_000)]);
        assert!(decide(&Carry::default(), &s).1.is_empty());
        s.rows = Some(vec![working("w", 1_000)]);
        s.skip_reclaim = true;
        assert!(decide(&Carry::default(), &s).1.is_empty());
    }

    #[test_id(ty4ae81)]
    #[test]
    fn a_standing_strand_finding_is_acted_on_under_a_key_naming_the_pass_second() {
        let mut s = snap();
        s.strand = vec!["x".into()];
        let (_, acts) = decide(&Carry::default(), &s);
        assert_eq!(effects(&acts), [STRAND]);
        assert_eq!(acts[0].key, "strand:1000");
        assert!(acts[0].input.contains("stranded"));
    }

    #[test_id(t4cobqr)]
    #[test]
    fn plan_beads_ready_hand_the_call_a_wake_keyed_by_the_second() {
        let mut s = snap();
        s.plan_ready = Some(2);
        let (_, acts) = decide(&Carry::default(), &s);
        assert_eq!(effects(&acts), [CALL_WANTED]);
        assert_eq!(acts[0].key, "plan_ready:1000");
        s.plan_ready = Some(0);
        assert!(!effects(&decide(&Carry::default(), &s).1).contains(&CALL_WANTED));
    }

    fn starved_plan() -> Snapshot {
        let mut s = snap();
        s.plan_ready = Some(0);
        s.rows = Some(vec![row("p1", "READY")]);
        s.beads = Some(vec![Bead {
            id: "p1".into(),
            title: "plan".into(),
            labels: vec!["plan".into()],
            status: "open".into(),
            ..Bead::default()
        }]);
        s
    }

    #[test_id(tkpnkvg)]
    #[test]
    fn a_starved_plan_with_nothing_moving_asks_for_judgement_once_per_cooldown() {
        let s = starved_plan();
        let (next, acts) = decide(&Carry::default(), &s);
        let reflect = acts
            .iter()
            .find(|a| a.effect == REFLECT)
            .expect("a judgement");
        assert_eq!(reflect.key, "reflect:1000");
        assert_eq!(next.inference_last_ms, Some(1_000_000));
        let again = Snapshot {
            now_ms: 1_000_000 + 899_000,
            ..s.clone()
        };
        assert!(!effects(&decide(&next, &again).1).contains(&REFLECT));
        let later = Snapshot {
            now_ms: 1_000_000 + 900_000,
            ..s
        };
        assert!(effects(&decide(&next, &later).1).contains(&REFLECT));
    }

    #[test_id(tllsf01)]
    #[test]
    fn a_starved_plan_is_recomputed_once_per_unchanged_input_and_a_healed_one_forgets_it() {
        let s = starved_plan();
        let (first, acts) = decide(&Carry::default(), &s);
        assert!(effects(&acts).contains(&RECOMPUTE_BLOCKED));
        assert!(first.recomputed.is_some());
        let (second, acts) = decide(&first, &s);
        assert!(!effects(&acts).contains(&RECOMPUTE_BLOCKED));
        assert_eq!(second.recomputed, first.recomputed);
        let healed = Snapshot {
            plan_ready: Some(3),
            ..s
        };
        assert_eq!(decide(&first, &healed).0.recomputed, None);
    }

    #[test_id(t1ixkg7)]
    #[test]
    fn an_unread_plan_count_decides_nothing_about_the_plan() {
        let mut s = starved_plan();
        s.plan_ready = None;
        let (next, acts) = decide(&Carry::default(), &s);
        assert!(acts.is_empty(), "{acts:?}");
        assert_eq!(next.recomputed, None);
    }

    fn stale_landing() -> Snapshot {
        let mut s = snap();
        s.rows = Some(vec![row("b1", "SUBMITTED")]);
        s.landing_active = true;
        s.land_age_secs = Some(601);
        s.land_log_tail = "boom\n".into();
        s
    }

    #[test_id(t9kulbr)]
    #[test]
    fn a_landing_not_completed_for_longer_than_the_stale_limit_escalates_with_the_log_tail() {
        let (next, acts) = decide(
            &Carry::default(),
            &Snapshot {
                landing_active: false,
                ..stale_landing()
            },
        );
        let ask = acts
            .iter()
            .find(|a| a.effect == ASK)
            .expect("an escalation");
        assert_eq!(ask.key, "stale-landing:1000");
        assert!(ask.input.contains("boom"));
        assert_eq!(next.land_escalated_at_ms, Some(1_000_000));
    }

    #[test_id(te0y2k3)]
    #[test]
    fn a_land_escalation_is_not_repeated_within_its_floor_and_is_again_after_it() {
        let s = Snapshot {
            landing_active: false,
            land_age_secs: Some(9_000),
            now_ms: 10_000_000,
            ..stale_landing()
        };
        let sent = Carry {
            land_escalated_at_ms: Some(10_000_000 - 3_599_000),
            ..Carry::default()
        };
        assert!(!effects(&decide(&sent, &s).1).contains(&ASK));
        let due = Carry {
            land_escalated_at_ms: Some(10_000_000 - 3_600_000),
            ..Carry::default()
        };
        assert!(effects(&decide(&due, &s).1).contains(&ASK));
    }

    #[test_id(t0kh1i6)]
    #[test]
    fn no_land_escalation_while_a_leg_runs_under_the_limit_or_with_nothing_to_land() {
        let running = stale_landing();
        assert!(!effects(&decide(&Carry::default(), &running).1).contains(&ASK));
        let young = Snapshot {
            landing_active: false,
            land_age_secs: Some(600),
            ..stale_landing()
        };
        assert!(!effects(&decide(&Carry::default(), &young).1).contains(&ASK));
        let nothing = Snapshot {
            landing_active: false,
            rows: Some(vec![]),
            ..stale_landing()
        };
        assert!(!effects(&decide(&Carry::default(), &nothing).1).contains(&ASK));
    }

    #[test_id(t5e3hyf)]
    #[test]
    fn the_escalation_ask_names_its_age_quotes_the_log_and_trims_the_trailing_newline() {
        let w = land_escalation(900, "line one\nline two\n");
        assert!(w.subject.contains("900s"), "{}", w.subject);
        assert!(w.text.ends_with("line two\n"), "{:?}", w.text);
        assert!(!w.text.ends_with("\n\n"));
        assert_eq!(w.cause, LAND_ESCALATE_DEFAULT);
    }

    #[test_id(tnhp17j)]
    #[test]
    fn the_next_wake_after_a_working_lease_is_one_second_past_it_and_past_its_grace() {
        let mut s = snap();
        s.rows = Some(vec![working("w", 1_500_000)]);
        assert_eq!(next_due(&s, &Carry::default()), Some(1_501_000));
        s.rows = Some(vec![working("w", 999_000)]);
        assert_eq!(
            next_due(&s, &Carry::default()),
            Some(999_000 + 60_000 + 1_000)
        );
        s.skip_reclaim = true;
        assert_eq!(next_due(&s, &Carry::default()), None);
    }

    #[test_id(t4pkjwu)]
    #[test]
    fn the_next_wake_is_the_earliest_of_a_standing_strand_re_read_and_a_diagnosis_lapse() {
        let mut s = snap();
        s.strand = vec!["x".into()];
        assert_eq!(
            next_due(&s, &Carry::default()),
            Some(1_000_000 + STRAND_HOLD_MS)
        );
        s.diagnosis_lapse_ms = Some(1_100_000);
        assert_eq!(next_due(&s, &Carry::default()), Some(1_100_000));
    }

    #[test_id(t4gr2xq)]
    #[test]
    fn the_next_wake_after_a_judgement_is_one_cooldown_later() {
        let carry = Carry {
            inference_last_ms: Some(1_200_000),
            ..Carry::default()
        };
        assert_eq!(next_due(&snap(), &carry), Some(1_200_000 + 900_000));
        assert_eq!(next_due(&snap(), &Carry::default()), None);
    }

    #[test_id(tna06fn)]
    #[test]
    fn a_stale_landing_wakes_the_pass_when_it_turns_stale_then_when_it_may_escalate_again() {
        let s = Snapshot {
            landing_active: false,
            land_age_secs: Some(100),
            ..stale_landing()
        };
        assert_eq!(next_due(&s, &Carry::default()), Some(1_000_000 + 501_000));
        let stale = Snapshot {
            land_age_secs: Some(700),
            ..s
        };
        let carry = Carry {
            land_escalated_at_ms: Some(2_000_000),
            ..Carry::default()
        };
        assert_eq!(next_due(&stale, &carry), Some(2_000_000 + 3_600_000));
    }

    #[test_id(thp2ejd)]
    #[test]
    fn a_wake_that_is_not_after_now_is_never_asked_for() {
        let mut s = snap();
        s.deny_expiry_ms = Some(1_000_000);
        assert_eq!(next_due(&s, &Carry::default()), None);
        s.deny_expiry_ms = Some(1_000_001);
        assert_eq!(next_due(&s, &Carry::default()), Some(1_000_001));
    }

    fn listed(red_deny: &str) -> String {
        serde_json::json!([
            {"bead_id": "r1", "state": "REWORK", "holds": [], "tip": "t1", "red_deny": red_deny},
            {"bead_id": "ok", "state": "READY", "holds": []}
        ])
        .to_string()
    }

    fn judged_under_empty() -> String {
        spira_config::unit_tier::DenyList::parse("")
            .unwrap()
            .judged_id("r1")
    }

    #[test_id(t3ntvpe)]
    #[test]
    fn a_red_judged_under_another_deny_list_is_judged_again_and_one_under_the_same_is_not() {
        let at_tip = |_: &str, t: &str| t == "t1";
        let (ids, _) = rejudge_view(&listed("old-list"), at_tip, |_| Ok(String::new()), 100);
        assert_eq!(ids, ["r1"]);
        let (ids, _) = rejudge_view(
            &listed(&judged_under_empty()),
            at_tip,
            |_| Ok(String::new()),
            100,
        );
        assert!(ids.is_empty());
    }

    #[test_id(tqh0jdt)]
    #[test]
    fn a_red_off_its_tip_or_held_is_not_judged_again_and_the_deny_list_is_not_even_read() {
        let off_tip = |_: &str, _: &str| false;
        let denied = |_: u64| -> Result<String, String> { panic!("the deny list was read") };
        assert_eq!(
            rejudge_view(&listed("old"), off_tip, denied, 100),
            (vec![], None)
        );
        let held = serde_json::json!([{"bead_id": "r1", "state": "REWORK", "holds": ["ask"],
            "tip": "t1", "red_deny": "old"}])
        .to_string();
        assert_eq!(
            rejudge_view(&held, |_, _| true, denied, 100),
            (vec![], None)
        );
    }

    #[test_id(tccn4cy)]
    #[test]
    fn a_deny_list_that_cannot_be_read_judges_nothing_again_and_names_no_expiry() {
        let out = rejudge_view(
            &listed("old"),
            |_, _| true,
            |_| Err("no registry".into()),
            100,
        );
        assert_eq!(out, (vec![], None));
    }

    #[test_id(txw3s03)]
    #[test]
    fn the_deny_list_s_next_lapse_is_returned_in_milliseconds() {
        let text = "disabled\ttest:t0aaaaa\twhy\t500\n";
        let (_, next) = rejudge_view(&listed("old"), |_, _| true, |_| Ok(text.into()), 100);
        assert_eq!(next, Some(500_000));
    }

    #[test_id(tdflgge)]
    #[test]
    fn the_landing_leg_has_a_runtime_cap_only_when_one_is_pinned_and_appends_to_the_landing_log() {
        let run = std::path::Path::new("run-pin");
        let capped = landing_props(
            &Write {
                max_secs: 90,
                ..Write::default()
            },
            run,
        );
        assert_eq!(capped.runtime_max_ms, Some(90_000));
        assert_eq!(
            capped.output_append.as_deref(),
            Some(std::path::Path::new("run-pin/landing.log"))
        );
        assert_eq!(landing_props(&Write::default(), run).runtime_max_ms, None);
    }

    fn rig(snapshot: &Snapshot) -> TaskRig {
        let json = serde_json::to_string(snapshot).unwrap();
        TaskRig::new(1, SentinelPass::new(BTreeMap::new()).registration())
            .unwrap()
            .double(OBSERVE, move |_| Ok(json.clone()))
            .double(LANDING_START, |_| Ok("started".into()))
    }

    fn asked(rig: &TaskRig, name: &str) -> usize {
        rig.requested().iter().filter(|q| q.name == name).count()
    }

    #[test_id(t356ta7)]
    #[test]
    fn a_tick_observes_and_a_snapshot_with_landable_work_starts_the_landing_leg() {
        let mut s = snap();
        s.rows = Some(vec![row("b1", "SUBMITTED")]);
        let mut rig = rig(&s);
        let (_, stream, kind) = SentinelPass::boot();
        rig.tick(stream, kind).unwrap();
        assert_eq!(asked(&rig, OBSERVE), 1);
        assert_eq!(asked(&rig, LANDING_START), 1);
    }

    #[test_id(tosavsk)]
    #[test]
    fn a_tick_over_a_world_with_nothing_to_do_asks_only_to_observe() {
        let mut rig = rig(&snap());
        let (_, stream, kind) = SentinelPass::boot();
        rig.tick(stream, kind).unwrap();
        assert_eq!(asked(&rig, OBSERVE), 1);
        assert_eq!(rig.requested().len(), 1);
    }

    #[test_id(tea2tqw)]
    #[test]
    fn an_observe_that_timed_out_leaves_the_task_asking_for_nothing_more() {
        let mut rig = TaskRig::new(1, SentinelPass::new(BTreeMap::new()).registration())
            .unwrap()
            .timing_out();
        let (_, stream, kind) = SentinelPass::boot();
        rig.tick(stream, kind).unwrap();
        let asked: Vec<&str> = rig.requested().iter().map(|q| q.name.as_str()).collect();
        assert_eq!(asked, [OBSERVE]);
    }
}
