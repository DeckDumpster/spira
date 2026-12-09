//! # content.close — contract
//!
//! Family B of the scheduler consolidation, ported. The sections below are the contract page `wiki/projects/spira/designs/tasks/reconcile-content.md`;
//! its Acceptance section is the test file `tests/it/task_b_reconcile_content.rs`.
//!
//! ## Tick
//!
//! - `Timer`, every 10 min (`OnUnitActiveSec=10min`, `OnBootSec=5min`, `AccuracySec=1min`;
//!   `TimeoutStartSec=300`). Boot tick at +5 min. Single-flight.
//! - **Proposed** (`unverified` that it is safe): a `lifecycle.applied` notification from the
//!   store's `watch` long-poll (S7b) also wakes it. Today nothing does.
//!
//! ## Observe
//!
//! `content.close.observe` is a Probe, asked in two phases. The tick asks with no input and
//! reads only the halt stamp and the event head (`pass: Head`). `decide` then asks again, as a
//! probe act, for `since:<carried seq> [<id>…]` when the head moved. Its snapshot:
//!
//! ```text
//! Snapshot { world_halted: bool,
//!            pass: Pass,                               // Head | Since
//!            through_seq: Option<u64>,                 // from event-seq / the verb
//!            named: Vec<String>,                       // the ids the scan named
//!            work: Vec<Close>, asks: Result<Vec<Close>>, epics: Result<Vec<Close>> }
//! Close { id, why, reason }
//! ```
//!
//! Everything comes from store verbs over the socket, never from bd directly:
//!
//! | Read | Store verb | Cited at |
//! |---|---|---|
//! | lifecycle records | `list`, `list --ids` | `reconcile_content.rs:52-77` |
//! | scope since the carried seq | `event-seq --since N` | `reconcile_content.rs:131-138` |
//! | open planning items | `plan items --ids … --open`, `plan items --type epic --open` | `reconcile_content.rs:26-49,170` |
//! | asks closed since the seq, or named | `show-ask` | `closed_asks` in `reconcile_content.rs` |
//! | open asks (every pass) | `list-asks --state OPEN`; by id, `show-ask` | `moot_asks` in `reconcile_content.rs` |
//! | epic children | `plan children` (`unverified` verb name) | `moved_epics` in `reconcile_content.rs` |
//!
//! `world_halted` comes from the halt stamp (`spira_world::halt_stamp_in`). The halt stamp is
//! a tick precondition: a halted world makes the tick a no-op, as the ExecStartPre does today.
//!
//! ## Decide
//!
//! Every pass, incremental ones included, also lists each OPEN ask whose work item is LANDED,
//! SUPERSEDED or DROPPED, as `would withdraw ask <ask> (work item <id> <STATE>)`. It is a close
//! under the **ask** id, so it takes the same path as any other. A DONE item's ask stays open.
//!
//! The computation of the closes is already a pure function of `Machine` answers. Splitting
//! `reconcile_content` at its `apply` branch (`reconcile_content.rs:176`) gives the decide:
//!
//! ```text
//! decide(carry: Carry { through_seq: Option<u64> }, snap /* pass: Head|Since */)
//!     -> (Carry, Vec<Close>)
//! ```
//!
//! - **Scope.** A tick whose event head equals the carried `through_seq` stops after the head
//!   read. Otherwise it runs `--dry-run --since-seq <carried>`, naming every bead whose close
//!   failed, was lost or was held by a red skew check. With no seq carried, the cursor starts at
//!   the head; the whole sweep is the operator's `spira-lc reconcile-content --apply`.
//! - **Fixtures.** The existing `callers/tests.rs:962,992,1032,1054` cases: an epic closes only
//!   when every child is terminal; every terminal state closes; `--since-seq` reads only the
//!   changed beads; a store that is down means no bd read and cannot tell.
//!
//! ## Act
//!
//! | Effect | Class | Deadline | Idempotency key | Refuses |
//! |---|---|---|---|---|
//! | `content.close.skew_check` → store `skew-check` | store | 5 s | none (read gate) | exit 3 when the planes disagree; the batch is held and named by the scan of the next moved head (`reconcile_content.rs:176-180`, `skew.rs:95-101`) |
//! | `content.close.close` → `bd close <id> --force --reason R` (`bd.rs:154-159`) | store (content) | 60 s, `WRITE_SECS` (`bd.rs:62`) | `content-close/<id>`. Idempotent: a failed close that `bd_facts::open_among` (`bd.rs:99-107`) shows already closed counts as success | an id the probe did not list; any close while the skew check is red |
//!
//! Notes on the act:
//!
//! - A `close` of an ask id listed for withdrawal makes the store's apply withdraw the ask
//!   (`close-ask --exit withdrawn`, actor `reconcile-content`) and then close its decision
//!   bead. An ask that closed in between keeps its own exit, and that is success.
//! - One `close` effect per bead, not one per batch, so a single failure does not hold back the
//!   rest. Today a failure sets exit 3 and the pass continues (`reconcile_content.rs:193-196`).
//! - The bd fork lives inside the runner until design step 5 moves content behind the socket's
//!   `content` verb (S7a). Until then the static scan allow-lists the runner module, not the task
//!   module.
//!
//! Per bead:
//!
//! | State | Event | Next |
//! |---|---|---|
//! | open, failed | close | close_requested |
//! | close_requested | close:ok | closed |
//! | close_requested | close:failed | failed |
//! | close_requested | close:lost (a restart; the next scan names it) | open |
//!
//! A `skew_check` lost at a restart is asked again, so the closes it holds are carried across.
//!
//! ## Silence
//!
//! A tick that finds the head unchanged emits nothing. The carry moves when the cursor moves: one
//! `content.close.state` Emit per changed tick, whether or not anything closes.
//!
//! ## Replaces
//!
//! - The units `spira-reconcile-content-prod.{service,timer}`, its ExecStartPre `world guard`,
//!   and `StandardOutput=append:$SPIRA_RUN/reconcile-content.log`.
//! - Children per run:
//!   - 1 `world`
//!   - 1 `spira-lc`
//!   - N `timeout bd -C $SPIRA_DB close`
//!   - N `bd list` (settle check)
//! - Config keys pinned: `SPIRA_DB`, `SPIRA_RUN` (the halt stamp).
//!
//! ## Reverse
//!
//! Release rollback restores the unit. Alternatively, set the task to `Observe`: the closes are
//! shadowed as `effect.shadowed` with their ids, and nothing writes bd's status. The manual verb
//! `spira-lc reconcile-content --apply` stays available either way.
//!

use std::collections::BTreeMap;

use runtime::event::EventKindTag;
use serde::{Deserialize, Serialize};

use task_kernel::kit::{Act, Cadence, Cfg, Decision, Input, Spec};

pub const NAME: &str = "content.close";
pub const STREAM: &str = "task.content.close";
pub const TICK: EventKindTag = "content.close.tick";
pub const STATE: EventKindTag = "content.close.state";

pub const OBSERVE: &str = "content.close.observe";
pub const SKEW_CHECK: &str = "content.close.skew_check";
pub const CLOSE: &str = "content.close.close";
pub const EFFECTS: &[&str] = &[OBSERVE, SKEW_CHECK, CLOSE];

pub const CADENCE_KEY: &str = "SPIRA_RUNTIME_CONTENT_CLOSE_SECS";
pub const KEYS: &[&str] = &[CADENCE_KEY, "SPIRA_DB", "SPIRA_RUN"];

pub const SPEC: Spec = Spec {
    name: NAME,
    stream: STREAM,
    tick: TICK,
    state: STATE,
    probe: OBSERVE,
    probe_deadline_ms: 30_000,
    cadence_key: CADENCE_KEY,
    calendar: false,
    effects: EFFECTS,
    keys: KEYS,
    probe_input_key: None,
    jitter_key: None,
};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Close {
    pub id: String,
    pub why: String,
    pub reason: String,
}

/// What a snapshot answers: the event head alone, or a scan from a seq.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Pass {
    #[default]
    Head,
    Since,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Snapshot {
    pub pass: Pass,
    pub world_halted: bool,
    pub through_seq: Option<u64>,
    pub named: Vec<String>,
    pub work: Vec<Close>,
    pub asks: Vec<Close>,
    pub epics: Vec<Close>,
    /// The store's cannot-tell on the ask or epic read, when it said so.
    pub cannot_tell: Option<String>,
}

/// Per bead.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    #[default]
    Open,
    CloseRequested,
    Closed,
    Failed,
}

/// `state × event → state` per bead (T3). A second close on a closed id is refused by name.
pub const TRANSITIONS: &[(Phase, &str, Phase)] = &[
    (Phase::Open, "close", Phase::CloseRequested),
    (Phase::CloseRequested, "close:ok", Phase::Closed),
    (Phase::CloseRequested, "close:failed", Phase::Failed),
    (Phase::CloseRequested, "close:lost", Phase::Open),
    (Phase::Failed, "close", Phase::CloseRequested),
];

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub through_seq: Option<u64>,
    /// An `Open` or `Failed` bead is owed a close: the next scan names it.
    pub beads: BTreeMap<String, Phase>,
    /// Closes held until the skew check answers.
    pub pending: Vec<Close>,
}

pub struct ReconcileContent {
    pub cadence: Cadence,
    pub cfg: Cfg,
}

/// How many closed ids the carry keeps once they leave the store's listing; a closed id is
/// kept so a listing that lags the close never closes it twice.
pub const CLOSED_KEEP: usize = 1_000;

fn phase_name(p: Phase) -> &'static str {
    match p {
        Phase::Open => "open",
        Phase::CloseRequested => "close_requested",
        Phase::Closed => "closed",
        Phase::Failed => "failed",
    }
}

/// The closes `reconcile_content` computes, split at its `apply` branch: the probe lists them
/// (the store's dry run), the batch waits on the skew check, and each close is its own effect.
pub fn decide(_: &Cfg, carry: &Carry, input: &Input<Snapshot>, now_ms: u64) -> Decision<Carry> {
    match input {
        Input::Fire => Ok((carry.clone(), vec![])),
        Input::Observed(snap) => {
            if snap.world_halted {
                return Ok((carry.clone(), vec![]));
            }
            if snap.pass == Pass::Head {
                let Some(head) = snap.through_seq else {
                    return Ok((carry.clone(), vec![]));
                };
                let Some(seq) = carry.through_seq else {
                    return Ok((
                        Carry {
                            through_seq: Some(head),
                            ..carry.clone()
                        },
                        vec![],
                    ));
                };
                if head == seq {
                    return Ok((carry.clone(), vec![]));
                }
                let owed = carry
                    .beads
                    .iter()
                    .filter(|(_, p)| matches!(p, Phase::Open | Phase::Failed))
                    .map(|(id, _)| format!(" {id}"))
                    .collect::<String>();
                return Ok((
                    carry.clone(),
                    vec![Act {
                        name: OBSERVE.into(),
                        key: format!("{NAME}:scan"),
                        input: format!("since:{seq}{owed}"),
                        deadline_ms: SPEC.probe_deadline_ms,
                        probe: true,
                    }],
                ));
            }
            let mut next = carry.clone();
            let listed: Vec<&Close> = snap
                .work
                .iter()
                .chain(&snap.asks)
                .chain(&snap.epics)
                .collect();
            if snap.cannot_tell.is_none() {
                next.through_seq = carry.through_seq.max(snap.through_seq);
                // A named bead the store no longer lists is owed nothing.
                next.beads.retain(|id, p| {
                    !matches!(p, Phase::Open | Phase::Failed)
                        || !snap.named.contains(id)
                        || listed.iter().any(|c| &c.id == id)
                });
            }
            let fresh: Vec<Close> = listed
                .iter()
                .filter(|c| {
                    matches!(
                        carry.beads.get(&c.id).copied().unwrap_or_default(),
                        Phase::Open | Phase::Failed
                    )
                })
                .map(|c| (*c).clone())
                .collect();
            if next.beads.len() > CLOSED_KEEP {
                next.beads
                    .retain(|id, p| *p != Phase::Closed || listed.iter().any(|c| &c.id == id));
            }
            if fresh.is_empty() {
                return Ok((next, vec![]));
            }
            // The cursor is past these, so a batch still waiting on its skew check is kept.
            next.pending.retain(|c| !fresh.iter().any(|f| f.id == c.id));
            next.pending.extend(fresh);
            Ok((
                next,
                vec![Act {
                    name: SKEW_CHECK.into(),
                    key: format!("{NAME}:skew-check:{now_ms}"),
                    input: String::new(),
                    deadline_ms: 5_000,
                    probe: false,
                }],
            ))
        }
        Input::Outcome { effect, ok, .. } if effect == SKEW_CHECK => {
            let mut next = Carry {
                pending: vec![],
                ..carry.clone()
            };
            if !ok {
                for c in &carry.pending {
                    next.beads.entry(c.id.clone()).or_default();
                }
                return Ok((next, vec![]));
            }
            let mut acts = vec![];
            for c in &carry.pending {
                match carry.beads.get(&c.id).copied().unwrap_or_default() {
                    Phase::Open | Phase::Failed => {}
                    p => {
                        return Err(format!(
                            "{NAME}: {} is {}; a second close is refused",
                            c.id,
                            phase_name(p)
                        ))
                    }
                }
                next.beads.insert(c.id.clone(), Phase::CloseRequested);
                acts.push(Act {
                    name: CLOSE.into(),
                    key: format!("content-close/{}", c.id),
                    input: serde_json::to_string(c).map_err(|e| e.to_string())?,
                    deadline_ms: CLOSE_DEADLINE_MS,
                    probe: false,
                });
            }
            Ok((next, acts))
        }
        Input::Outcome { effect, ok, body } if effect == CLOSE => {
            let id = closed_id(body);
            match carry.beads.get(id).copied().unwrap_or_default() {
                Phase::CloseRequested => {
                    let mut next = carry.clone();
                    next.beads.insert(
                        id.to_string(),
                        if *ok { Phase::Closed } else { Phase::Failed },
                    );
                    Ok((next, vec![]))
                }
                p => Err(format!(
                    "{NAME}: a close outcome for {id}, which is {}",
                    phase_name(p)
                )),
            }
        }
        Input::Outcome { effect, .. } => Err(format!("{NAME}: no outcome of {effect} is expected")),
        Input::Lost(a) if a.name == SKEW_CHECK => Ok((carry.clone(), vec![a.clone()])),
        Input::Lost(a) if a.name == CLOSE => {
            let c: Close = serde_json::from_str(&a.input)
                .map_err(|e| format!("{NAME}: a lost close's input does not decode: {e}"))?;
            let mut next = carry.clone();
            if next.beads.get(&c.id) == Some(&Phase::CloseRequested) {
                next.beads.insert(c.id, Phase::Open);
            }
            Ok((next, vec![]))
        }
        Input::Lost(_) => Ok((carry.clone(), vec![])),
        Input::Ran(r) => Err(format!("{NAME}: no unit is expected, got {r:?}")),
    }
}

/// The id a close outcome names: the success body is the id, and a failure starts `<id>: `.
pub fn closed_id(body: &str) -> &str {
    let b = body.trim();
    b.split_once(": ").map_or(b, |(id, _)| id)
}

/// A close's deadline: bd's write bound (`WRITE_SECS`), which the store's apply rides.
pub const CLOSE_DEADLINE_MS: u64 = 60_000;

/// The store's dry run as closes: each `would close <id> (<why>)` line, and each
/// `would withdraw ask <id> (<why>)` line under the ask's id. The reason is the store's own,
/// written when it closes the id.
pub fn parse_dry_run(out: &str) -> Vec<Close> {
    out.lines()
        .filter_map(|l| {
            let l = l.trim();
            l.strip_prefix("would close ")
                .or_else(|| l.strip_prefix("would withdraw ask "))
        })
        .map(|rest| {
            let (id, why) = rest.split_once(' ').unwrap_or((rest, ""));
            let why = why
                .trim()
                .trim_start_matches('(')
                .trim_end_matches(')')
                .to_string();
            Close {
                id: id.to_string(),
                reason: why.clone(),
                why,
            }
        })
        .collect()
}

/// The runner of [`OBSERVE`], by `input`: `""` reads the halt stamp and the event head;
/// `since:<N> [<id>…]` is the store's incremental dry run, with those ids named. A cannot-tell
/// on the ask or epic half still lists the work closes, as the store's own pass does.
pub fn observe(
    lc: &spira_store::lc_call::LcClient,
    run_dir: &std::path::Path,
    input: &str,
) -> Result<String, String> {
    if input.is_empty() {
        let snap = if run_dir.join("world.halted").exists() {
            Snapshot {
                world_halted: true,
                ..Snapshot::default()
            }
        } else {
            Snapshot {
                through_seq: head(lc)?,
                ..Snapshot::default()
            }
        };
        return serde_json::to_string(&snap).map_err(|e| e.to_string());
    }
    let mut words = input.split(' ');
    let since = words
        .next()
        .and_then(|w| w.strip_prefix("since:"))
        .and_then(|n| n.parse::<u64>().ok())
        .ok_or_else(|| format!("{OBSERVE}: unknown input {input:?}"))?
        .to_string();
    let named: Vec<String> = words.map(String::from).collect();
    if named.iter().any(|id| id.is_empty() || id.starts_with('-')) {
        return Err(format!("{OBSERVE}: unknown input {input:?}"));
    }
    let mut argv = vec!["reconcile-content", "--dry-run", "--since-seq", &since];
    argv.extend(named.iter().map(String::as_str));
    let r = lc
        .within(spira_store::lc_call::SWEEP_DEADLINE)
        .call(&argv)
        .map_err(String::from)?;
    let cannot_tell = match r.code {
        0 => None,
        spira_store::lc_call::CANNOT_TELL
            if r.out.contains("would close") || r.out.contains("reconcile-content: ") =>
        {
            Some(r.why())
        }
        _ => {
            return Err(format!(
                "reconcile-content --dry-run: exit {}: {}",
                r.code,
                r.why()
            ))
        }
    };
    let through_seq = r
        .out
        .lines()
        .find_map(|l| l.trim().strip_prefix("through-seq: "))
        .and_then(|n| n.trim().parse().ok());
    serde_json::to_string(&Snapshot {
        pass: Pass::Since,
        through_seq,
        named,
        work: parse_dry_run(&r.out),
        cannot_tell,
        ..Snapshot::default()
    })
    .map_err(|e| e.to_string())
}

fn head(lc: &spira_store::lc_call::LcClient) -> Result<Option<u64>, String> {
    let seq = lc.answer(&["event-seq", "--head"]).map_err(String::from)?;
    Ok(serde_json::from_str::<serde_json::Value>(seq.trim())
        .ok()
        .and_then(|v| v["seq"].as_u64()))
}

/// The runner of [`SKEW_CHECK`]: the store's `skew-check`; exit 3 (the planes disagree) fails it.
pub fn skew_check(lc: &spira_store::lc_call::LcClient) -> Result<String, String> {
    lc.answer(&["skew-check"]).map_err(String::from)
}

/// The runner of [`CLOSE`]: the store's `reconcile-content --apply <id>`, which re-derives the
/// close for that one id behind its own skew guard and writes it with its own reason. An id the
/// store no longer lists is already closed, which is success (the idempotency rule).
pub fn close(lc: &spira_store::lc_call::LcClient, input: &str) -> Result<String, String> {
    let c: Close = serde_json::from_str(input).map_err(|e| format!("close input: {e}"))?;
    if c.id.is_empty() || c.id.starts_with('-') {
        return Err(format!("{}: not a bead id", c.id));
    }
    let r = lc
        .within(spira_store::lc_call::SWEEP_DEADLINE)
        .call(&["reconcile-content", "--apply", c.id.as_str()])
        .map_err(|e| format!("{}: {e}", c.id))?;
    match r.code {
        0 => Ok(c.id),
        _ => Err(format!("{}: exit {}: {}", c.id, r.code, r.why())),
    }
}

const ROW_PARTS: &[runtime::rows::Part] = &[
    runtime::rows::Part::Field("through_seq"),
    runtime::rows::Part::Map {
        name: "beads",
        drop: &[],
    },
    runtime::rows::Part::Field("pending"),
];

task_kernel::hosted!(ReconcileContent);
