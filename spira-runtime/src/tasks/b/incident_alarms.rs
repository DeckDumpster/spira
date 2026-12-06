//! # incident.alarms — contract
//!
//! Family B of the scheduler consolidation, ported. The sections below are the contract page `wiki/projects/spira/designs/tasks/incident-alarms.md`;
//! its Acceptance section is the test file `tests/it/task_b_incident_alarms.rs`.
//!
//! **Contract amended (2026-11-06):** the stub's Snapshot and Carry were simplified shapes
//! (a string `no_lever`, a timer-derived `goodput_armed`, page rows without the ask id) that
//! could not carry what the crate's alarms pass reads, so the task could not reuse it. The
//! snapshot now carries the store's whole `section snapshot` (parsed by
//! `incident::alarms_pass::seen` and the full `reconciler_engine` PassRecord inside it), the
//! goodput task's armed state and owed wake from `scheduler status`, and the attempt
//! record's reading (`AttemptReading`). The carry holds the page rows as `page::Row` with their
//! ask ids, the floor's binding and ask, the retries in flight, and the last status asked for.
//! The dead-man reads the goodput task's overdue wake from `scheduler status` (`deadman_of`),
//! not the pass record's age behind a timer unit: an idle goodput task no longer writes a record
//! every minute. Code wins where code and contract disagree (sp-ipwlic).
//!
//! ## Tick
//!
//! - Cadence 60 s (`OnUnitActiveSec=60s`, `OnBootSec=90s`, `AccuracySec=10s`). Boot tick at +90 s.
//! - Also woken by `reconcile.goodput`'s record outcome (in-process, same journal), so a page follows
//!   the pass that caused it without waiting a minute.
//! - Single-flight. No `world guard`: observability plane. Its own halt is
//!   `run/world.halted.observability` (`alarms_pass.rs:41,79`), which only sets the dead-man to Waiting.
//!
//! ## Observe
//!
//! Probe `incident.alarms.observe` returns:
//!
//! ```text
//! Snapshot { section_snapshot: Value, pass: Option<PassRecord>, observability_halted: bool,
//!            goodput_armed: bool, attempts: Vec<Attempt>, floor_proposal: Option<String> }
//! ```
//!
//! - `section snapshot` — store verb (`alarms_pass.rs:643`): sections with freshness, the latest
//!   pass record (`:649`), intents (`:506`). Raised conditions are read from sections, never
//!   recomputed (`:350-370`).
//! - `goodput_armed` — today `systemctl is-enabled` on the goodput **timer** (`main.rs:700-703`).
//!   After the move there is no timer: it becomes "task `reconcile.goodput` registered and in Act
//!   mode" from `scheduler status` (S13). This is a semantic change, not a port.
//! - `attempts` — `run/tsd/alarm-attempt.jsonl` (`tsd/src/alarm.rs:108-118`); read for retry and
//!   for the Undelivered condition (`attempts::undelivered`, `alarms_pass.rs:517,565`).
//! - `floor_proposal` — `[floor] proposal` of `reconciler/causal-map.toml` (`main.rs:679,686`),
//!   pinned at boot or read per tick (file is Concierge-edited; per tick, unverified that it matters).
//!
//! ## Decide
//!
//! `decide(carry, snap, cfg) -> (Carry, Vec<Act>)`, composed of pieces that are already pure:
//!
//! - `deadman` (`alarms_pass.rs:372`): Waiting | Fresh | Stale over `SPIRA_RECONCILER_DEADMAN_SECS`
//!   (default 180, `main.rs:682`).
//! - candidates `from_pass` (no-lever, exhausted; `:318`), `raised` (page-on-raise; `:350`),
//!   `deadman_candidate` (`:385`); each through `page::decide` (`incident/src/page.rs:174`) → Send |
//!   Note | Quiet against the page rows.
//! - floor: one standing policy ask while Lifecycle `BelowFloor` is open, per binding condition
//!   (`alarms_pass.rs:454-492`); rows cleared when the condition clears (`:459-462`).
//! - retry-delivery intents: un-acked `Alarms` intents with action `RetryDelivery` (`:505-539`).
//! - the Alarms section status, and whether it is unchanged within 300 s (`:606-619`).
//! - Carry: the page rows (today `run/alarms-pages.tsv`, `:35,423`) and floor rows
//!   (`run/alarms-floor.tsv`, `:36,455`) move into carried state. Only `incident` reads them
//!   (grep of the release).
//! - Fixtures: `spira-lc/src/sections/tests/alarms_pass.rs` (rig with fake Primary/Http), `page.rs` tests.
//!
//! ## Act
//!
//! | Effect | Class | Deadline | Idempotency key | Refuses |
//! |---|---|---|---|---|
//! | `incident.alarms.page` (primary `mail send`, then maildir fallback; `alarms_pass.rs:203-233`) | store (primary), host (fallback) | 15 s | `page:<section>/<condition>:<identity>` | invalid mailbox (`:96`); forced mode skips fallback (`:219`) |
//! | `incident.alarms.note` (`mail::bead::note` on the open ask, `:139-144,439`) | store | 10 s | ask id + evidence hash | ask id empty or not a bead id (`:140`) |
//! | `incident.alarms.floor_ask` (policy ask, MOOT-WHEN `incident floor-cleared`, `:487-488`) | store | 15 s | `floor:<binding>` | binding already asked (`:466`) |
//! | `incident.alarms.retry` (re-deliver, then `intent apply` or `intent ack --result`, `:527-533`) | store | 15 s | intent key | intent already acked (`:513`); no recorded message → ack `refused` (`:525`) |
//! | `incident.alarms.attempt` (append to `tsd/alarm-attempt.jsonl`, `alarm.rs:109`) | host | 2 s | (at, caller, kind, reference) | none; failure is logged (`:206`) |
//! | `incident.alarms.knob_init` (`intent knob-init`, `:560`) | store | 5 s | knob key | already initialised (store no-op) |
//! | `incident.alarms.publish` (`section publish-status --expect-rev`, `:632`) | store | 5 s | section resource version | stale rev; unchanged within 300 s is not emitted (`:617`) |
//! | `incident.alarms.heartbeat` (HTTP GET of `SPIRA_RECONCILER_HEARTBEAT_URL`, `:494-503`) | host | 5 s (`:43`) | tick id | URL empty → Unconfigured, no effect; only when dead-man Fresh (`:663`) |
//!
//! `attempt` is recorded by the `page`/`retry`/`floor_ask` runners themselves, so a page and its
//! attempt row never diverge.
//!
//! A `floor_ask` lost at a restart is asked again; any other lost effect changes nothing.
//!
//! ## Silence
//!
//! Idle: no candidate Sends or Notes, no retry intent, no floor change, section unchanged and
//! observed < 300 s ago. Then only the probe. Two standing exceptions today: `knob_init` runs every
//! pass (`:560`) — move to boot; and the heartbeat GET runs every Fresh minute — that is its job
//! (off-box dead-man), so it is an effect by design, not journaled as an event beyond the
//! section's `heartbeat_last` field. An unchanged status is published memory-only once it was last
//! observed 300 s ago; the store keeps that observation without committing it, so it costs no
//! revision.
//!
//! **Overlap.** `spira-runtime` already pings `SPIRA_RUNTIME_HEARTBEAT_URL` from its heartbeat
//! handler (`spira-runtime/src/lib.rs:203-204`, `settings.rs:265`). Once both live in one process,
//! two off-box heartbeats measure the same liveness; keep both until Ryan decides (they may point
//! at different monitors; unverified).
//!
//! ## Replaces
//!
//! - `spira-alarms-prod.service` + `.timer`. `incident page --probe` (watchd `alarms-probe`) and
//!   `incident floor-cleared` remain CLI/other tasks (`incident.probe`).
//! - Files `run/alarms-pages.tsv`, `run/alarms-floor.tsv` (carried state). The attempt log stays.
//! - Children per tick: `spira-lc` ≥ 3 (`snapshot`, `knob-init`, `publish-status`) via `bounded`
//!   (`main.rs:648`); `systemctl` 2–3 (`main.rs:701-702`); `bdq` per page (`mail/src/bead.rs:77`).
//! - Keys pinned: `SPIRA_RECONCILER_DEADMAN_SECS`, `SPIRA_RECONCILER_HEARTBEAT_URL`, mail `Env`
//!   (`mail::env::Env::load`, `main.rs:694`), `SPIRA_RUN`, hostname.
//!
//! ## Reverse
//!
//! Release rollback restores the unit. `Observe` mode shadows pages, asks, acks and publishes —
//! **but then nobody is paged**, so Observe on this task must be paired with the old unit running.
//! Running both in Act double-pages only inside the page window, since page rows are not shared
//! (today's file vs carried state): avoid; reverse by rollback, not overlap.
//!

use std::collections::BTreeMap;

use runtime::event::EventKindTag;
use serde::{Deserialize, Serialize};

use super::kit::{Act, Cadence, Cfg, Decision, Input, Spec};

pub const NAME: &str = "incident.alarms";
pub const STREAM: &str = "task.incident.alarms";
pub const TICK: EventKindTag = "incident.alarms.tick";
pub const STATE: EventKindTag = "incident.alarms.state";

pub const OBSERVE: &str = "incident.alarms.observe";
pub const PAGE: &str = "incident.alarms.page";
pub const NOTE: &str = "incident.alarms.note";
pub const FLOOR_ASK: &str = "incident.alarms.floor_ask";
pub const RETRY: &str = "incident.alarms.retry";
pub const ATTEMPT: &str = "incident.alarms.attempt";
pub const KNOB_INIT: &str = "incident.alarms.knob_init";
pub const PUBLISH: &str = "incident.alarms.publish";
pub const EFFECTS: &[&str] = &[OBSERVE, PAGE, NOTE, FLOOR_ASK, RETRY, ATTEMPT, KNOB_INIT, PUBLISH];

pub const CADENCE_KEY: &str = "SPIRA_RUNTIME_INCIDENT_ALARMS_SECS";
pub const KEYS: &[&str] = &[CADENCE_KEY, "SPIRA_RUN", "SPIRA_MAIL"];

pub const SPEC: Spec = Spec { name: NAME, stream: STREAM, tick: TICK, state: STATE, probe: OBSERVE, probe_deadline_ms: 5_000, cadence_key: CADENCE_KEY, calendar: false, effects: EFFECTS, keys: KEYS, probe_input_key: None, jitter_key: None };

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Snapshot {
    /// The store's `section snapshot`: sections with freshness, and intents.
    pub section_snapshot: serde_json::Value,
    /// The attempt record's reading at observe time.
    pub attempts: incident::alarms_pass::AttemptReading,
}

/// The page rows and the floor rows each run a machine (T3).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Page {
    #[default]
    Absent,
    Sent,
    Noted,
    Quiet,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Floor {
    #[default]
    None,
    /// The ask is in flight.
    Asking,
    Asked,
    Cleared,
}

pub const PAGES: &[(Page, &str, Page)] = &[(Page::Absent, "send", Page::Sent), (Page::Sent, "note", Page::Noted), (Page::Noted, "quiet", Page::Quiet), (Page::Quiet, "window:expired", Page::Sent)];
/// A second floor ask for an asked binding is refused, naming `asked`.
pub const FLOORS: &[(Floor, &str, Floor)] = &[(Floor::None, "below_floor", Floor::Asking), (Floor::Asking, "asked", Floor::Asked), (Floor::Asked, "cleared", Floor::Cleared), (Floor::Cleared, "below_floor", Floor::Asking)];

/// One page row, `incident::page::Row` carried: what was paged, under which identity and
/// evidence, as which ask, and when.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PageRow {
    pub section: String,
    pub condition: String,
    pub identity: String,
    pub evidence: String,
    pub ask: String,
    pub sent: i64,
}

impl PageRow {
    fn of(r: &incident::page::Row) -> PageRow {
        PageRow { section: r.section.clone(), condition: r.condition.clone(), identity: r.identity.clone(), evidence: r.evidence.clone(), ask: r.ask.clone(), sent: r.sent }
    }

    fn row(&self) -> incident::page::Row {
        incident::page::Row { section: self.section.clone(), condition: self.condition.clone(), identity: self.identity.clone(), evidence: self.evidence.clone(), ask: self.ask.clone(), sent: self.sent }
    }
}

/// The page rows (once `run/alarms-pages.tsv`) and the floor's binding (once
/// `run/alarms-floor.tsv`), carried.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub pages: Vec<PageRow>,
    /// The floor's standing ask, by binding condition.
    pub floors: BTreeMap<String, Floor>,
    /// The ask each binding was filed as.
    pub floor_asks: BTreeMap<String, String>,
    /// Retry-delivery intents asked for and still listed.
    pub retries: std::collections::BTreeSet<String>,
    /// The retry knob was initialised (once, at the task's first pass).
    pub knob_inited: bool,
    /// The last Alarms status asked to publish, without its clock fields.
    pub status: String,
}

pub struct IncidentAlarms {
    pub cadence: Cadence,
    pub cfg: Cfg,
}

/// What a page or floor ask sends.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Send {
    /// The attempt reference: `page:<section>:<conditions>` or `floor:<binding>`.
    pub reference: String,
    pub kind: String,
    pub message: tsd::alarm::Message,
    /// The page's rows, `(section, condition)`, which take the ask id it is delivered as.
    pub rows: Vec<(String, String)>,
    pub binding: Option<String>,
}

/// What a page's outcome says: the rows it fills and the ask it was delivered as.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sent {
    pub rows: Vec<(String, String)>,
    pub ask: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Note {
    pub ask: String,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Retry {
    pub key: String,
    pub target: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Publish {
    pub body: serde_json::Value,
    pub rev: String,
}

pub const STORE_DEADLINE_MS: u64 = 15_000;
pub const SHORT_DEADLINE_MS: u64 = 5_000;

fn act(name: &str, key: String, input: &impl Serialize, deadline_ms: u64, probe: bool) -> Result<Act, String> {
    Ok(Act { name: name.into(), key, input: serde_json::to_string(input).map_err(|e| e.to_string())?, deadline_ms, probe })
}

/// The status without its clock field (each condition's transition time), so one standing
/// status is asked for once.
fn status_key(status: &serde_json::Value) -> String {
    let mut s = status.clone();
    if let Some(cs) = s.get_mut("conditions").and_then(serde_json::Value::as_array_mut) {
        for c in cs.iter_mut().filter_map(serde_json::Value::as_object_mut) {
            c.remove("lastTransitionTime");
        }
    }
    s.to_string()
}

fn floor_name(f: Floor) -> &'static str {
    match f {
        Floor::None => "none",
        Floor::Asking => "asking",
        Floor::Asked => "asked",
        Floor::Cleared => "cleared",
    }
}

/// The raised conditions through `page::decide` against the carried rows; the floor's one
/// standing ask; the retry-delivery intents; the knob, once; and the Alarms section, asked once
/// per status and refreshed as a memory-only probe while it stands.
pub fn decide(_cfg: &Cfg, carry: &Carry, input: &Input<Snapshot>, now_ms: u64) -> Decision<Carry> {
    use incident::alarms_pass as ap;
    let snap = match input {
        Input::Fire => return Ok((carry.clone(), vec![])),
        Input::Observed(s) => s,
        Input::Outcome { effect, ok, body } => return outcome(carry, effect, *ok, body),
        // The store refuses a second ask of one binding, so the floor stays asking.
        Input::Lost(a) => return Ok((carry.clone(), Some(a.clone()).into_iter().filter(|a| a.name == FLOOR_ASK).collect())),
        Input::Ran(r) => return Err(format!("{NAME}: no unit is expected, got {r:?}")),
    };
    let now = now_ms / 1000;
    let seen = ap::seen(&snap.section_snapshot);
    let mut next = carry.clone();
    let mut acts = vec![];
    if !carry.knob_inited {
        next.knob_inited = true;
        acts.push(act(KNOB_INIT, format!("{NAME}:knob-init"), &serde_json::json!({}), SHORT_DEADLINE_MS, false)?);
    }
    let intents = ap::retry_intents(&snap.section_snapshot);
    next.retries = intents.iter().map(|(k, _)| k.clone()).collect();
    for (key, target) in intents.into_iter().filter(|(k, _)| !carry.retries.contains(k)) {
        acts.push(act(RETRY, format!("{NAME}:retry:{key}"), &Retry { key, target }, STORE_DEADLINE_MS, false)?);
    }
    let cands = ap::raised(&seen, now);
    let mut rows: Vec<incident::page::Row> = carry.pages.iter().map(PageRow::row).collect();
    let now_i = now as i64;
    for c in &cands {
        match incident::page::decide(&rows, c, now_i) {
            incident::page::Verdict::Quiet => {}
            incident::page::Verdict::Send => {
                rows = incident::page::sent(&rows, c, "", now_i);
                let mine = rows.iter().filter(|r| r.section == c.section && r.sent == now_i && r.ask.is_empty()).map(|r| (r.section.clone(), r.condition.clone())).collect();
                acts.push(act(PAGE, format!("{NAME}:page:{}", c.reference()), &Send { reference: c.reference(), kind: ap::PAGE.into(), message: ap::message_of(c), rows: mine, binding: None }, STORE_DEADLINE_MS, false)?);
            }
            incident::page::Verdict::Note { ask } => {
                rows = incident::page::noted(&rows, c, now_i);
                if !ask.is_empty() {
                    let text = format!("Changed inside the page window, not re-sent:\n{}", c.body());
                    acts.push(act(NOTE, format!("{NAME}:note:{ask}:{:016x}", runtime::event::fnv1a(&text)), &Note { ask, text }, 10_000, false)?);
                }
            }
        }
    }
    next.pages = rows.iter().map(PageRow::of).collect();
    match ap::floor_ask(&seen) {
        None => {
            next.floors.clear();
            next.floor_asks.clear();
        }
        Some((binding, _)) if carry.floors.contains_key(&binding) => {}
        Some((binding, message)) => {
            next.floors = BTreeMap::from([(binding.clone(), Floor::Asking)]);
            next.floor_asks.clear();
            acts.push(act(FLOOR_ASK, format!("{NAME}:floor:{binding}"), &Send { reference: format!("floor:{binding}"), kind: ap::FLOOR.into(), message, rows: vec![], binding: Some(binding) }, STORE_DEADLINE_MS, false)?);
        }
    }
    let prev = ap::previous(&seen);
    let (status, unchanged) = ap::status_of(prev, &snap.attempts, now);
    if !unchanged {
        let key = status_key(&status);
        let rev = prev.and_then(|s| s.metadata.resource_version.clone()).unwrap_or_else(|| "0".into());
        let publish = Publish { body: ap::section_body(&status, now), rev };
        if key != carry.status {
            next.status = key;
            acts.push(act(PUBLISH, format!("{NAME}:publish:{}", publish.rev), &publish, SHORT_DEADLINE_MS, false)?);
        } else {
            acts.push(act(PUBLISH, format!("{NAME}:publish:{}", publish.rev), &publish, SHORT_DEADLINE_MS, true)?);
        }
    }
    Ok((next, acts))
}

fn outcome(carry: &Carry, effect: &str, ok: bool, body: &str) -> Decision<Carry> {
    match effect {
        PAGE if ok => {
            let sent: Sent = serde_json::from_str(body).map_err(|e| format!("{NAME}: a page's outcome does not decode: {e}"))?;
            let mut next = carry.clone();
            for r in next.pages.iter_mut().filter(|r| r.ask.is_empty() && sent.rows.iter().any(|(s, c)| *s == r.section && *c == r.condition)) {
                r.ask = sent.ask.clone();
            }
            Ok((next, vec![]))
        }
        FLOOR_ASK => {
            let (binding, ask) = body.split_once('\t').unwrap_or((body, ""));
            let binding = binding.trim();
            match carry.floors.get(binding).copied() {
                Some(Floor::Asking) => {
                    let mut next = carry.clone();
                    next.floors.insert(binding.to_string(), Floor::Asked);
                    next.floor_asks.insert(binding.to_string(), if ok { ask.to_string() } else { String::new() });
                    Ok((next, vec![]))
                }
                Some(f) if ok => Err(format!("{NAME}: the floor for {binding} is {}; it is asked once", floor_name(f))),
                _ if !ok => {
                    // A failed ask names no binding: the one in flight is asked, unanswered, as the
                    // pass's own row was written with an empty ask.
                    let mut next = carry.clone();
                    for f in next.floors.values_mut().filter(|f| **f == Floor::Asking) {
                        *f = Floor::Asked;
                    }
                    Ok((next, vec![]))
                }
                _ => Err(format!("{NAME}: no floor ask for {binding} is in flight")),
            }
        }
        PAGE | NOTE | RETRY | KNOB_INIT | PUBLISH | ATTEMPT => Ok((carry.clone(), vec![])),
        other => Err(format!("{NAME}: no outcome of {other} is expected")),
    }
}

/// The observe probe's inputs, read here and nowhere else.
pub struct Observed<'a> {
    pub lc: &'a spira_store::lc_call::LcClient,
    pub run_dir: &'a std::path::Path,
    pub now_ms: u64,
}

/// The runner of [`OBSERVE`]: the store's `section snapshot` and the attempt record's reading.
pub fn observe(o: &Observed) -> Result<String, String> {
    let section_snapshot: serde_json::Value = serde_json::from_str(o.lc.answer(&["section", "snapshot"]).map_err(String::from)?.trim()).map_err(|e| format!("section snapshot answered non-JSON: {e}"))?;
    let attempts = incident::alarms_pass::AttemptReading::of(&tsd::alarm::read(o.run_dir), o.now_ms / 1000);
    serde_json::to_string(&Snapshot { section_snapshot, attempts }).map_err(|e| e.to_string())
}

/// The ports a page, note or retry delivers through: the store, mail in-process with its
/// mailbox fallback, the wall clock.
pub struct Delivery {
    pub lc: reconciler_engine::lc::Socket,
    pub primary: incident::alarms_pass::MailPrimary,
    pub fallback: incident::alarms_pass::MaildirFallback,
    pub cfg: incident::alarms_pass::Config,
}

impl Delivery {
    /// The configured delivery: the process's mail environment, as `incident alarms-pass` built it.
    pub fn configured(lc: &spira_store::lc_call::LcClient, run_dir: &std::path::Path) -> Result<Delivery, String> {
        let env = mail::env::Env::load()?;
        let bd = mail::bead::BdCli::configured(env.bd_conn_retries)?;
        let fallback = incident::alarms_pass::MaildirFallback { mail_root: env.mail_root.clone(), mute: env.mute };
        let cfg = incident::alarms_pass::Config { run_dir: run_dir.into(), host: incident::intake::hostname(), fallback: true };
        Ok(Delivery { lc: reconciler_engine::lc::Socket(lc.clone()), primary: incident::alarms_pass::MailPrimary { env, bd }, fallback, cfg })
    }

    fn with<R>(&self, f: impl FnOnce(&incident::alarms_pass::Ports) -> R) -> R {
        let ports = incident::alarms_pass::Ports { lc: &self.lc, primary: &self.primary, fallback: &self.fallback, clock: &runtime::ports::WallClock };
        f(&ports)
    }
}

/// The observe runner over the process's run dir and socket.
pub fn observe_with(lc: &spira_store::lc_call::LcClient, run_dir: &std::path::Path, now_ms: u64) -> Result<String, String> {
    observe(&Observed { lc, run_dir, now_ms })
}

/// The runner of [`PAGE`] and [`FLOOR_ASK`]: `deliver` (primary, then the fallback), which
/// records each attempt itself. A page answers the rows and the ask; a floor ask answers
/// `<binding>\t<ask>`.
pub fn send(d: &Delivery, input: &str) -> Result<String, String> {
    let s: Send = serde_json::from_str(input).map_err(|e| e.to_string())?;
    let ask = d.with(|p| incident::alarms_pass::deliver(p, &d.cfg, incident::alarms_pass::CALLER, &s.kind, &s.reference, &s.message, d.cfg.fallback))?;
    match s.binding {
        Some(b) => Ok(format!("{b}\t{ask}")),
        None => serde_json::to_string(&Sent { rows: s.rows, ask }).map_err(|e| e.to_string()),
    }
}

/// The runner of [`NOTE`]: a note on the ask an earlier page opened.
pub fn note(d: &Delivery, input: &str) -> Result<String, String> {
    use incident::alarms_pass::Primary;
    let n: Note = serde_json::from_str(input).map_err(|e| e.to_string())?;
    d.primary.note(&n.ask, &n.text).map(|()| n.ask)
}

/// The runner of [`RETRY`]: one retry-delivery intent, re-sent and acknowledged.
pub fn retry(d: &Delivery, input: &str) -> Result<String, String> {
    let r: Retry = serde_json::from_str(input).map_err(|e| e.to_string())?;
    Ok(d.with(|p| incident::alarms_pass::retry_one(p, &d.cfg, &r.key, &r.target)))
}

/// The runner of [`KNOB_INIT`].
pub fn knob_init(lc: &spira_store::lc_call::LcClient) -> Result<String, String> {
    incident::alarms_pass::knob_init(&reconciler_engine::lc::Socket(lc.clone())).map(|()| "initialised".into())
}

/// The runner of [`PUBLISH`]: `section publish-status --expect-rev`.
pub fn publish(lc: &spira_store::lc_call::LcClient, input: &str) -> Result<String, String> {
    let p: Publish = serde_json::from_str(input).map_err(|e| e.to_string())?;
    incident::alarms_pass::publish_section(&reconciler_engine::lc::Socket(lc.clone()), &p.body, &p.rev).map(|()| "published".into())
}

/// The runner of [`ATTEMPT`]: one attempt row, as `incident alarm` writes it. The page and
/// retry runners record their own; this is for an attempt made outside them.
pub fn attempt(run_dir: &std::path::Path, input: &str) -> Result<String, String> {
    let v: serde_json::Value = serde_json::from_str(input).map_err(|e| e.to_string())?;
    let s = |k: &str| v[k].as_str().unwrap_or_default().to_string();
    let outcome = if v["delivered"].as_bool() == Some(true) { tsd::alarm::Outcome::Delivered { id: s("id") } } else { tsd::alarm::Outcome::Failed { reason: s("reason") } };
    let a = tsd::alarm::Attempt { at: v["at"].as_u64().unwrap_or(0), caller: s("caller"), kind: s("kind"), reference: s("reference"), outcome, message: None };
    a.write(run_dir, &incident::intake::hostname()).map(|_| "recorded".into()).map_err(|e| e.to_string())
}

const ROW_PARTS: &[runtime::rows::Part] = &[runtime::rows::Part::Field("pages"), runtime::rows::Part::Map { name: "floors", drop: &[] }, runtime::rows::Part::Map { name: "floor_asks", drop: &[] }, runtime::rows::Part::Field("retries"), runtime::rows::Part::Field("knob_inited"), runtime::rows::Part::Field("status")];

/// What an observe showed that is owed at a time, the earlier of: a page's reminder window
/// ending, the Alarms section reaching its target latency.
fn due_on(_cfg: &Cfg, carry: &Carry, input: &Input<Snapshot>, now_ms: u64) -> Option<u64> {
    let Input::Observed(snap) = input else { return None };
    dues(carry, snap, now_ms).into_iter().map(|(_, at)| at).filter(|at| *at > now_ms).min()
}

/// Each owed time and what it is for.
fn dues(carry: &Carry, snap: &Snapshot, now_ms: u64) -> Vec<(&'static str, u64)> {
    use incident::alarms_pass as ap;
    let at_s = |s: u64| s.saturating_add(1) * 1000;
    let mut due: Vec<(&'static str, u64)> = carry.pages.iter().map(|r| ("reminder", at_s((r.sent.max(0) as u64) + incident::page::REMINDER_S as u64))).collect();
    due.push(("republish", at_s(ap::republish_at(&ap::seen(&snap.section_snapshot), now_ms / 1000))));
    due
}

super::hosted!(IncidentAlarms, extra = { const QUIET: &'static [&'static str] = &[PUBLISH]; fn due_on(_cfg: &Cfg, carry: &Carry, input: &Input<Snapshot>, now_ms: u64) -> Option<u64> { due_on(_cfg, carry, input, now_ms) } }, failure = super::kit::plain_failure);

#[cfg(test)]
mod due_tests {
    use super::*;

    const SET: &[(&str, &str)] = &[(CADENCE_KEY, "60")];

    #[test_id(thvqqt5)]
    #[test]
    fn each_cause_names_its_own_time() {
        let page = Carry { pages: vec![PageRow { sent: 50, ..PageRow::default() }], ..Carry::default() };
        let all = dues(&page, &Snapshot::default(), 0).into_iter().collect::<std::collections::BTreeMap<_, _>>();
        assert_eq!(all["reminder"], (50 + 86_400 + 1) * 1_000, "a page reminds at its sent time plus the window");
        assert_eq!(all["republish"], 301_000, "the section reaches its target latency");
    }
}
