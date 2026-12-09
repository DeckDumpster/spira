//! # content.close — contract
//!
//! Family B of the scheduler consolidation, ported. The sections below are the contract page `wiki/projects/spira/designs/tasks/reconcile-content.md`.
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

// ---- the task's row ----

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: crate::Host> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::Only(&["lifecycle/", "planning/", "asks/"]),
        plane: runtime::Plane::Work,
        signal: &[],
        boot: ReconcileContent::boot,
        cadence_ms: task_kernel::kit::cadence_ms::<ReconcileContent, S>,
        files: |_| vec![],
        units: |_| vec![],
        forge: &[],
        topics: task_kernel::topics::HEARS_WORLD,
        period: None,
        effects: EFFECTS,
        runners: &[
            (OBSERVE, |e, _, s| {
                observe(&crate::lc(e), e.run_dir(), &s.input)
            }),
            (SKEW_CHECK, |e, _, _| skew_check(&crate::lc(e))),
            (CLOSE, |e, _, s| close(&crate::lc(e), &s.input)),
        ],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: task_kernel::kit::build::<ReconcileContent, S>,
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    ("content.close.close", runtime::pools::EffectClass::Store),
    ("content.close.observe", runtime::pools::EffectClass::Store),
    (
        "content.close.skew_check",
        runtime::pools::EffectClass::Store,
    ),
];

#[cfg(test)]
mod tests {
    use super::*;
    use runtime::units::{Exit, UnitHandle, UnitRan};

    fn cfg() -> Cfg {
        Cfg::new()
    }

    fn close(id: &str) -> Close {
        Close {
            id: id.into(),
            why: "landed".into(),
            reason: "landed".into(),
        }
    }

    fn carry(seq: Option<u64>, beads: &[(&str, Phase)]) -> Carry {
        Carry {
            through_seq: seq,
            beads: beads.iter().map(|(i, p)| (i.to_string(), *p)).collect(),
            pending: vec![],
        }
    }

    fn head(seq: Option<u64>) -> Input<Snapshot> {
        Input::Observed(Snapshot {
            through_seq: seq,
            ..Default::default()
        })
    }

    fn since(seq: u64, work: Vec<Close>) -> Snapshot {
        Snapshot {
            pass: Pass::Since,
            through_seq: Some(seq),
            work,
            ..Default::default()
        }
    }

    fn outcome(effect: &str, ok: bool, body: &str) -> Input<Snapshot> {
        Input::Outcome {
            effect: effect.into(),
            ok,
            body: body.into(),
        }
    }

    fn act(name: &str, input: &str) -> Act {
        Act {
            name: name.into(),
            input: input.into(),
            deadline_ms: 1,
            key: "k".into(),
            probe: false,
        }
    }

    #[test_id(trs892v)]
    #[test]
    fn a_halted_world_makes_the_observe_a_no_op() {
        let c = carry(Some(1), &[]);
        let snap = Snapshot {
            world_halted: true,
            through_seq: Some(9),
            ..Default::default()
        };
        let (next, acts) = decide(&cfg(), &c, &Input::Observed(snap), 0).unwrap();
        assert_eq!((next, acts), (c, vec![]));
    }

    #[test_id(t44lar4)]
    #[test]
    fn a_first_head_read_starts_the_cursor_at_the_head_and_scans_nothing() {
        let (next, acts) = decide(&cfg(), &Carry::default(), &head(Some(7)), 0).unwrap();
        assert_eq!(next.through_seq, Some(7));
        assert!(acts.is_empty());
    }

    #[test_id(tzl00d1)]
    #[test]
    fn a_head_read_with_no_head_changes_nothing() {
        let c = carry(Some(3), &[]);
        assert_eq!(decide(&cfg(), &c, &head(None), 0).unwrap(), (c, vec![]));
    }

    #[test_id(t7z2zsz)]
    #[test]
    fn a_head_equal_to_the_carried_seq_stops_after_the_head_read() {
        let c = carry(Some(5), &[]);
        assert_eq!(decide(&cfg(), &c, &head(Some(5)), 0).unwrap(), (c, vec![]));
    }

    #[test_id(tu5mkoa)]
    #[test]
    fn a_moved_head_asks_for_a_scan_from_the_carried_seq_naming_the_owed_beads() {
        let c = carry(
            Some(5),
            &[
                ("a", Phase::Open),
                ("b", Phase::Failed),
                ("c", Phase::Closed),
                ("d", Phase::CloseRequested),
            ],
        );
        let (next, acts) = decide(&cfg(), &c, &head(Some(9)), 0).unwrap();
        assert_eq!(next, c);
        assert_eq!(
            acts,
            [Act {
                name: OBSERVE.into(),
                key: "content.close:scan".into(),
                input: "since:5 a b".into(),
                deadline_ms: 30_000,
                probe: true,
            }]
        );
    }

    #[test_id(tjlyuet)]
    #[test]
    fn a_scan_that_lists_a_close_holds_it_and_asks_the_skew_check_keyed_by_the_time() {
        let c = carry(Some(5), &[]);
        let snap = since(9, vec![close("x")]);
        let (next, acts) = decide(&cfg(), &c, &Input::Observed(snap), 1234).unwrap();
        assert_eq!(next.through_seq, Some(9));
        assert_eq!(next.pending, [close("x")]);
        assert_eq!(acts.len(), 1);
        assert_eq!(acts[0].name, SKEW_CHECK);
        assert_eq!(acts[0].key, "content.close:skew-check:1234");
        assert_eq!(acts[0].deadline_ms, 5_000);
        assert!(!acts[0].probe);
    }

    #[test_id(t3defjf)]
    #[test]
    fn a_scan_lists_work_asks_and_epics_alike() {
        let snap = Snapshot {
            asks: vec![close("ask")],
            epics: vec![close("epic")],
            ..since(9, vec![close("w")])
        };
        let (next, _) = decide(&cfg(), &carry(Some(5), &[]), &Input::Observed(snap), 0).unwrap();
        let ids: Vec<_> = next.pending.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["w", "ask", "epic"]);
    }

    #[test_id(twrh74g)]
    #[test]
    fn a_scan_that_lists_nothing_moves_the_cursor_and_asks_for_nothing() {
        let (next, acts) = decide(
            &cfg(),
            &carry(Some(5), &[]),
            &Input::Observed(since(9, vec![])),
            0,
        )
        .unwrap();
        assert_eq!(next.through_seq, Some(9));
        assert!(acts.is_empty());
    }

    #[test_id(tnj5fi5)]
    #[test]
    fn a_scan_never_moves_the_cursor_backwards() {
        let (next, _) = decide(
            &cfg(),
            &carry(Some(9), &[]),
            &Input::Observed(since(4, vec![])),
            0,
        )
        .unwrap();
        assert_eq!(next.through_seq, Some(9));
    }

    #[test_id(tbvh48e)]
    #[test]
    fn a_cannot_tell_scan_keeps_the_cursor_so_the_next_scan_names_the_same_ground() {
        let snap = Snapshot {
            cannot_tell: Some("store down".into()),
            ..since(9, vec![close("x")])
        };
        let c = carry(Some(5), &[("gone", Phase::Open)]);
        let (next, _) = decide(&cfg(), &c, &Input::Observed(snap), 0).unwrap();
        assert_eq!(next.through_seq, Some(5));
        assert_eq!(next.beads, c.beads);
        assert_eq!(next.pending, [close("x")]);
    }

    #[test_id(tcwynuq)]
    #[test]
    fn a_named_bead_the_store_no_longer_lists_is_owed_nothing() {
        let snap = Snapshot {
            named: vec!["gone".into(), "kept".into()],
            ..since(9, vec![close("kept")])
        };
        let c = carry(
            Some(5),
            &[
                ("gone", Phase::Open),
                ("kept", Phase::Failed),
                ("quiet", Phase::Open),
            ],
        );
        let (next, _) = decide(&cfg(), &c, &Input::Observed(snap), 0).unwrap();
        assert!(!next.beads.contains_key("gone"));
        assert!(next.beads.contains_key("kept"));
        assert!(next.beads.contains_key("quiet"));
    }

    #[test_id(thg0umn)]
    #[test]
    fn a_listed_bead_already_closed_or_in_flight_is_not_closed_again() {
        let c = carry(
            Some(5),
            &[("done", Phase::Closed), ("busy", Phase::CloseRequested)],
        );
        let snap = since(9, vec![close("done"), close("busy")]);
        let (next, acts) = decide(&cfg(), &c, &Input::Observed(snap), 0).unwrap();
        assert!(next.pending.is_empty());
        assert!(acts.is_empty());
    }

    #[test_id(t5zi07p)]
    #[test]
    fn a_failed_bead_listed_again_is_held_for_another_close() {
        let c = carry(Some(5), &[("f", Phase::Failed)]);
        let (next, acts) =
            decide(&cfg(), &c, &Input::Observed(since(9, vec![close("f")])), 0).unwrap();
        assert_eq!(next.pending, [close("f")]);
        assert_eq!(acts.len(), 1);
    }

    #[test_id(tr508f0)]
    #[test]
    fn a_fresh_listing_replaces_a_held_close_of_the_same_id() {
        let mut c = carry(Some(5), &[]);
        c.pending = vec![
            Close {
                reason: "old".into(),
                ..close("x")
            },
            close("y"),
        ];
        let (next, _) =
            decide(&cfg(), &c, &Input::Observed(since(9, vec![close("x")])), 0).unwrap();
        assert_eq!(next.pending, [close("y"), close("x")]);
    }

    #[test_id(tmhlxl4)]
    #[test]
    fn closed_ids_are_pruned_past_the_keep_bound_unless_still_listed() {
        let mut c = carry(Some(5), &[]);
        for i in 0..=CLOSED_KEEP {
            c.beads.insert(format!("b{i:05}"), Phase::Closed);
        }
        c.beads.insert("open".into(), Phase::Open);
        let snap = since(9, vec![close("b00001")]);
        let (next, _) = decide(&cfg(), &c, &Input::Observed(snap), 0).unwrap();
        assert!(next.beads.contains_key("b00001"));
        assert!(!next.beads.contains_key("b00002"));
        assert!(next.beads.contains_key("open"));
    }

    #[test_id(trdsoct)]
    #[test]
    fn closed_ids_are_kept_while_the_carry_is_within_the_bound() {
        let c = carry(Some(5), &[("old", Phase::Closed)]);
        let (next, _) = decide(&cfg(), &c, &Input::Observed(since(9, vec![])), 0).unwrap();
        assert!(next.beads.contains_key("old"));
    }

    #[test_id(tcw3tz8)]
    #[test]
    fn a_green_skew_check_asks_one_close_per_held_bead_keyed_by_its_id() {
        let mut c = carry(Some(9), &[("f", Phase::Failed)]);
        c.pending = vec![close("x"), close("f")];
        let (next, acts) = decide(&cfg(), &c, &outcome(SKEW_CHECK, true, ""), 0).unwrap();
        assert!(next.pending.is_empty());
        assert_eq!(next.beads["x"], Phase::CloseRequested);
        assert_eq!(next.beads["f"], Phase::CloseRequested);
        let keys: Vec<_> = acts.iter().map(|a| a.key.as_str()).collect();
        assert_eq!(keys, ["content-close/x", "content-close/f"]);
        assert!(acts
            .iter()
            .all(|a| a.name == CLOSE && a.deadline_ms == 60_000 && !a.probe));
        assert_eq!(
            serde_json::from_str::<Close>(&acts[0].input).unwrap(),
            close("x")
        );
    }

    #[test_id(tl6lhom)]
    #[test]
    fn a_red_skew_check_closes_nothing_and_leaves_the_batch_owed_to_the_next_scan() {
        let mut c = carry(Some(9), &[]);
        c.pending = vec![close("x")];
        let (next, acts) = decide(&cfg(), &c, &outcome(SKEW_CHECK, false, "skew"), 0).unwrap();
        assert!(acts.is_empty());
        assert!(next.pending.is_empty());
        assert_eq!(next.beads["x"], Phase::Open);
    }

    #[test_id(tmk323t)]
    #[test]
    fn a_green_skew_check_over_a_bead_already_closed_is_refused_by_name() {
        let mut c = carry(Some(9), &[("x", Phase::Closed)]);
        c.pending = vec![close("x")];
        let err = decide(&cfg(), &c, &outcome(SKEW_CHECK, true, ""), 0).unwrap_err();
        assert!(
            err.contains("x is closed; a second close is refused"),
            "{err}"
        );
    }

    #[test_id(tl5z1x8)]
    #[test]
    fn a_close_outcome_settles_the_bead_it_names_as_closed_or_failed() {
        let c = carry(
            Some(9),
            &[("x", Phase::CloseRequested), ("y", Phase::CloseRequested)],
        );
        let (ok, _) = decide(&cfg(), &c, &outcome(CLOSE, true, "x"), 0).unwrap();
        assert_eq!(ok.beads["x"], Phase::Closed);
        assert_eq!(ok.beads["y"], Phase::CloseRequested);
        let (bad, _) = decide(&cfg(), &c, &outcome(CLOSE, false, "y: bd said no"), 0).unwrap();
        assert_eq!(bad.beads["y"], Phase::Failed);
        assert_eq!(bad.beads["x"], Phase::CloseRequested);
    }

    #[test_id(tu4v8pz)]
    #[test]
    fn a_close_outcome_for_a_bead_not_awaiting_one_is_refused() {
        let c = carry(Some(9), &[("x", Phase::Closed)]);
        let err = decide(&cfg(), &c, &outcome(CLOSE, true, "x"), 0).unwrap_err();
        assert!(
            err.contains("a close outcome for x, which is closed"),
            "{err}"
        );
        let err = decide(&cfg(), &c, &outcome(CLOSE, true, "ghost"), 0).unwrap_err();
        assert!(err.contains("ghost, which is open"), "{err}");
    }

    #[test_id(tw5po7p)]
    #[test]
    fn an_outcome_of_an_effect_the_task_does_not_expect_is_refused() {
        let err = decide(&cfg(), &Carry::default(), &outcome(OBSERVE, true, ""), 0).unwrap_err();
        assert!(
            err.contains("no outcome of content.close.observe is expected"),
            "{err}"
        );
    }

    #[test_id(tauclxi)]
    #[test]
    fn a_skew_check_lost_at_a_restart_is_asked_again_as_it_was() {
        let a = act(SKEW_CHECK, "");
        let c = carry(Some(1), &[]);
        let (next, acts) = decide(&cfg(), &c, &Input::Lost(a.clone()), 0).unwrap();
        assert_eq!((next, acts), (c, vec![a]));
    }

    #[test_id(tq7n65b)]
    #[test]
    fn a_close_lost_at_a_restart_returns_its_bead_to_open_for_the_next_scan() {
        let a = act(CLOSE, &serde_json::to_string(&close("x")).unwrap());
        let c = carry(
            Some(1),
            &[("x", Phase::CloseRequested), ("y", Phase::Closed)],
        );
        let (next, acts) = decide(&cfg(), &c, &Input::Lost(a), 0).unwrap();
        assert!(acts.is_empty());
        assert_eq!(next.beads["x"], Phase::Open);
        assert_eq!(next.beads["y"], Phase::Closed);
    }

    #[test_id(tumdsvo)]
    #[test]
    fn a_lost_close_for_a_bead_no_longer_requested_leaves_it_as_it_is() {
        let a = act(CLOSE, &serde_json::to_string(&close("x")).unwrap());
        let c = carry(Some(1), &[("x", Phase::Closed)]);
        let (next, _) = decide(&cfg(), &c, &Input::Lost(a), 0).unwrap();
        assert_eq!(next, c);
    }

    #[test_id(t9pfaaa)]
    #[test]
    fn a_lost_close_whose_input_does_not_decode_is_refused() {
        let err = decide(
            &cfg(),
            &Carry::default(),
            &Input::Lost(act(CLOSE, "not json")),
            0,
        )
        .unwrap_err();
        assert!(err.contains("does not decode"), "{err}");
    }

    #[test_id(tcctm03)]
    #[test]
    fn another_effect_lost_changes_nothing() {
        let c = carry(Some(1), &[]);
        let lost = Input::Lost(act("other", ""));
        assert_eq!(decide(&cfg(), &c, &lost, 0).unwrap(), (c, vec![]));
    }

    #[test_id(tt2kum2)]
    #[test]
    fn a_tick_changes_nothing_and_a_unit_end_is_refused() {
        let c = carry(Some(1), &[]);
        assert_eq!(
            decide(&cfg(), &c, &Input::Fire, 0).unwrap(),
            (c.clone(), vec![])
        );
        let r = UnitRan {
            handle: UnitHandle::of("content.close", "leg").unwrap(),
            exit: Exit::Code(0),
            duration_ms: 1,
        };
        let err = decide(&cfg(), &c, &Input::Ran(r), 0).unwrap_err();
        assert!(err.contains("no unit is expected"), "{err}");
    }

    #[test_id(t3mqoxe)]
    #[test]
    fn a_close_outcome_names_its_bead_by_the_text_before_the_first_colon_space() {
        assert_eq!(closed_id("sp-1"), "sp-1");
        assert_eq!(closed_id("  sp-1\n"), "sp-1");
        assert_eq!(closed_id("sp-1: bd: refused"), "sp-1");
    }

    #[test_id(tux4yrj)]
    #[test]
    fn the_dry_run_parses_each_would_close_and_would_withdraw_line_and_skips_the_rest() {
        let out = "scanning\nwould close sp-1 (landed)\n  would withdraw ask ask-2 (work item sp-1 LANDED)\nwould close sp-3\nnoise would close sp-9 (x)\n";
        let c = |id: &str, why: &str| Close {
            id: id.into(),
            why: why.into(),
            reason: why.into(),
        };
        assert_eq!(
            parse_dry_run(out),
            [
                c("sp-1", "landed"),
                c("ask-2", "work item sp-1 LANDED"),
                c("sp-3", "")
            ]
        );
    }
}
