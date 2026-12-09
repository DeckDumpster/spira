//! # asks.verify — contract
//!
//! Family B of the scheduler consolidation, ported. The sections below are the contract page `wiki/projects/spira/designs/tasks/asks-verify.md`.
//!
//! ## Tick
//!
//! - Cadence **15 min** (unit: `OnBootSec=7min`, `OnUnitActiveSec=15min`, `AccuracySec=2min`;
//!   `Persistent=true` inert). First tick 7 min after boot.
//! - No other wake. Single-flight: a pass can take minutes (each check up to 120 s), and a tick during one is dropped.
//!
//! ## Observe
//!
//! `asks.verify.observe` returns:
//!
//! ```text
//! Snapshot { asks: Vec<Ask{ id, works: Vec<String>, cmd }>, mislabelled: Vec<(id, kind, title)> }
//! ```
//!
//! - Source: **one** fetch of every bead, `spira-lc content list --all --limit 0 --json`
//!   guarded by `.beads` existing. In-process: `content list` over `LcClient` (S7a),
//!   narrowed server-side with `--label-any $SPIRA_ASK_LABEL`.
//! - `asks`: ask-labelled, not closed, not epic, carrying `^\s*VERIFY:\s*(.+)$` in the
//!   description; `works` from `work-bead:<id>` labels.
//! - `mislabelled`: ask-labelled open epics.
//! - Unreachable store → snapshot error; decide does nothing.
//!
//! The VERIFY command itself is **not** an observe: it is arbitrary operator shell and runs as
//! an effect (below), its exit code returning as that effect's outcome.
//!
//! ## Decide
//!
//! Two steps, both pure:
//!
//! 1. `decide(&Snapshot) -> Vec<Check{id, cmd}>` — one check per ask; each mislabelled epic is a
//!    condition on the topic, replacing the every-15-min `MISLABELLED` stdout.
//! 2. On a check's outcome: `rc == 0` → `Close{id, reason: "Verified already done — its own
//!    VERIFY check now passes: <cmd> → exit 0. Evidence: <first 400 bytes>"}`
//!    then for each work bead not terminal (`LANDED|SUPERSEDED|
//!    DROPPED|DONE`, `:79`) a `Withdraw{work, actor: claude}` `rc != 0` → nothing.
//!
//! A `close` or `withdraw` lost at a restart is asked again as it was.
//!
//! ## Act
//!
//! | Effect | Class | Deadline | Idempotency key | Refuses |
//! |---|---|---|---|---|
//! | `asks.verify.check` | host | 120 s (`SPIRA_VERIFY_TIMEOUT`) | `<ask id>/<hash(cmd)>/<tick>` | an empty command; it is read-only by convention only — a child `bash -c`, the one fork that stays |
//! | `asks.verify.close` | store | 15 s | `<ask id>/close` | an already-closed ask (lifecycle exit is quiet); actor fixed `claude` |
//! | `asks.verify.withdraw` | store | 15 s | `<work id>/withdraw/<ask id>` | terminal work bead; exit 1/3 quiet, other exit → warning line |
//!
//! `check` runs under the S3 `host` class cap; a 120 s check must not hold a `store` permit.
//!
//! ## Topics
//!
//! A `MISLABELLED` line is a condition, retained on `watch/asks.verify/<id>` while the epic
//! carries the ask label.
//!
//! ## Silence
//!
//! An idle tick (no ask carries VERIFY, or every check fails, and the mislabelled set is
//! unchanged) emits the observe probe and the check effects' outcomes only — no journaled
//! `Emit`. Today it prints a summary and the `(none yet …)` hint every pass;
//! dropped. Open question: a check per ask per tick is itself
//! traffic — `check` outcomes should be `Probe`-class (unjournaled) when `rc != 0`.
//!
//! ## Replaces
//!
//! - `spira-verify-asks-prod.{service,timer}` (`CPUQuota=25%`, `Nice=10`,
//!   `TimeoutStartSec=600`). No watchd row.
//! - Children per pass: `. conf.sh`; `spira-lc content list`; two `python3`;
//!   per ask `timeout 120 bash -c <cmd>`; on satisfied `spira-lc close`, `spira-lc state`,
//!   `spira-lc withdraw-ask`. **Catalogue lists `lib.sh, spira-lc, bd`: the code sources
//!   `conf.sh` (not `lib.sh`), uses no `bd`, and forks `python3` and `bash -c`.**
//! - Pinned keys: `SPIRA_DB`/`COCKPIT_DB`, `SPIRA_ASK_LABEL`,
//!   `SPIRA_VERIFY_TIMEOUT` (env default 120, not registered; joins `Settings::KEYS`),
//!   `SPIRA_LC_BIN` (test seam).
//!
//! ## Reverse
//!
//! Release rollback restores the unit and the script. `Observe` mode shadows `close` and
//! `withdraw`; `check` still runs (it is the read), matching the script without `--apply`.
//!

use std::collections::{BTreeMap, BTreeSet};

use runtime::event::{fnv1a, EventKindTag};
use serde::{Deserialize, Serialize};

use task_kernel::answers::WATCH_PUBLISH;
use task_kernel::kit::{Act, Cadence, Cfg, Decision, Input, Spec};
use task_kernel::watch_topics::Watched;

pub const NAME: &str = "asks.verify";
pub const STREAM: &str = "task.asks.verify";
pub const TICK: EventKindTag = "asks.verify.tick";
pub const STATE: EventKindTag = "asks.verify.state";

pub const OBSERVE: &str = "asks.verify.observe";
pub const CHECK: &str = "asks.verify.check";
pub const CLOSE: &str = "asks.verify.close";
pub const WITHDRAW: &str = "asks.verify.withdraw";
pub const EFFECTS: &[&str] = &[OBSERVE, CHECK, CLOSE, WITHDRAW, WATCH_PUBLISH];

/// Work-bead states a withdraw skips.
pub const TERMINAL: &[&str] = &["LANDED", "SUPERSEDED", "DROPPED", "DONE"];

pub const CADENCE_KEY: &str = "SPIRA_RUNTIME_ASKS_VERIFY_SECS";
pub const KEYS: &[&str] = &[
    CADENCE_KEY,
    "SPIRA_DB",
    "SPIRA_ASK_LABEL",
    "SPIRA_VERIFY_TIMEOUT",
];

pub const SPEC: Spec = Spec {
    name: NAME,
    stream: STREAM,
    tick: TICK,
    state: STATE,
    probe: OBSERVE,
    probe_deadline_ms: 15_000,
    cadence_key: CADENCE_KEY,
    calendar: false,
    effects: EFFECTS,
    keys: KEYS,
    probe_input_key: None,
    jitter_key: None,
};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Ask {
    pub id: String,
    pub works: Vec<String>,
    /// The `VERIFY:` command.
    pub cmd: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Snapshot {
    pub asks: Vec<Ask>,
    /// (id, kind, title) of ask-labelled open epics.
    pub mislabelled: Vec<(String, String, String)>,
    /// Lifecycle state of each work bead the asks name.
    pub work_states: BTreeMap<String, String>,
}

/// The `check` runner's answer.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CheckOutcome {
    pub id: String,
    pub rc: i32,
    pub output: String,
}

/// Per ask (T3).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    #[default]
    Open,
    Checking,
    Satisfied,
    Closed,
    Withdrawn,
    StillOpen,
}

/// `state × event → state` per ask. `closed` without `satisfied` is refused naming `checking`.
pub const TRANSITIONS: &[(Phase, &str, Phase)] = &[
    (Phase::Open, "check", Phase::Checking),
    (Phase::StillOpen, "check", Phase::Checking),
    (Phase::Checking, "rc:0", Phase::Satisfied),
    (Phase::Checking, "rc:nonzero", Phase::StillOpen),
    (Phase::Satisfied, "close:ok", Phase::Closed),
    (Phase::Closed, "withdraw:ok", Phase::Withdrawn),
];

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub asks: BTreeMap<String, Phase>,
    /// Each ask in flight as last observed: its command (the close reason quotes it) and the
    /// work beads, already filtered to the non-terminal ones, a satisfied close withdraws.
    pub checks: BTreeMap<String, Ask>,
    pub watch: Watched,
}

pub struct AsksVerify {
    pub cadence: Cadence,
    pub cfg: Cfg,
}

fn phase_name(p: Phase) -> &'static str {
    match p {
        Phase::Open => "open",
        Phase::Checking => "checking",
        Phase::Satisfied => "satisfied",
        Phase::Closed => "closed",
        Phase::Withdrawn => "withdrawn",
        Phase::StillOpen => "still_open",
    }
}

/// A `close` act's input and a `withdraw`'s.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Job {
    pub id: String,
    pub work: String,
    pub reason: String,
    pub cmd: String,
    pub timeout_secs: u64,
}

fn act(name: &str, key: String, j: &Job, deadline_ms: u64, probe: bool) -> Act {
    Act {
        name: name.into(),
        key,
        input: serde_json::to_string(j).unwrap_or_default(),
        deadline_ms,
        probe,
    }
}

/// The close reason, the evidence cut at 400 bytes on a char boundary.
pub fn close_reason(cmd: &str, output: &str) -> String {
    let mut end = output.len().min(400);
    while !output.is_char_boundary(end) {
        end -= 1;
    }
    format!(
        "Verified already done — its own VERIFY check now passes: {cmd} → exit 0. Evidence: {}",
        &output[..end]
    )
}

fn mislabelled_line((id, kind, title): &(String, String, String)) -> String {
    format!("MISLABELLED {id} ({kind}) — {title}: an {kind} cannot be answered; strip the ask label or write the question")
}

/// One check per ask; on `rc == 0` a close then a withdraw per non-terminal work bead. The
/// check is a probe (an `rc != 0` is the common answer and journals nothing); an ask that
/// stays open re-checks each tick without a state change.
pub fn decide(cfg: &Cfg, carry: &Carry, input: &Input<Snapshot>, now_ms: u64) -> Decision<Carry> {
    let timeout_secs: u64 = cfg
        .get("SPIRA_VERIFY_TIMEOUT")
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(120);
    let mut next = carry.clone();
    let mut acts = vec![];
    match input {
        Input::Fire => {}
        Input::Observed(s) => {
            let held = s
                .mislabelled
                .iter()
                .map(|m| carry.watch.kept(&m.0, &m.0, || mislabelled_line(m)))
                .collect();
            acts.extend(next.watch.pass(NAME, held, now_ms).map(Act::from));
            let present: BTreeSet<&str> = s.asks.iter().map(|a| a.id.as_str()).collect();
            next.asks.retain(|id, p| {
                present.contains(id.as_str()) || matches!(p, Phase::Satisfied | Phase::Closed)
            });
            next.checks
                .retain(|id, _| next.asks.contains_key(id) || present.contains(id.as_str()));
            for a in &s.asks {
                let phase = carry.asks.get(&a.id).copied().unwrap_or_default();
                if matches!(phase, Phase::Satisfied | Phase::Closed) {
                    continue;
                }
                let works = a
                    .works
                    .iter()
                    .filter(|w| {
                        !s.work_states
                            .get(*w)
                            .is_some_and(|st| TERMINAL.contains(&st.as_str()))
                    })
                    .cloned()
                    .collect();
                next.checks.insert(
                    a.id.clone(),
                    Ask {
                        id: a.id.clone(),
                        works,
                        cmd: a.cmd.clone(),
                    },
                );
                if phase == Phase::Open || phase == Phase::Withdrawn {
                    next.asks.insert(a.id.clone(), Phase::Checking);
                }
                acts.push(act(
                    CHECK,
                    format!("{}/{:016x}/{now_ms}", a.id, fnv1a(&a.cmd)),
                    &Job {
                        id: a.id.clone(),
                        cmd: a.cmd.clone(),
                        timeout_secs,
                        ..Job::default()
                    },
                    timeout_secs * 1000,
                    true,
                ));
            }
        }
        Input::Outcome { effect, ok, body } if effect == CHECK => {
            let Ok(c) = serde_json::from_str::<CheckOutcome>(body) else {
                return Ok((next, acts));
            };
            if !ok {
                return Ok((next, acts));
            }
            let phase = carry.asks.get(&c.id).copied().unwrap_or_default();
            if !matches!(phase, Phase::Checking | Phase::StillOpen) {
                return Err(format!(
                    "{NAME}: {} is in state {}, not checking; its check outcome is refused",
                    c.id,
                    phase_name(phase)
                ));
            }
            if c.rc == 0 {
                let cmd = carry
                    .checks
                    .get(&c.id)
                    .map(|a| a.cmd.clone())
                    .unwrap_or_default();
                next.asks.insert(c.id.clone(), Phase::Satisfied);
                acts.push(act(
                    CLOSE,
                    format!("{}/close", c.id),
                    &Job {
                        id: c.id.clone(),
                        reason: close_reason(&cmd, &c.output),
                        ..Job::default()
                    },
                    15_000,
                    false,
                ));
            } else if phase == Phase::Checking {
                next.asks.insert(c.id.clone(), Phase::StillOpen);
            }
        }
        Input::Outcome { effect, ok, body } if effect == CLOSE => {
            let id = body.split(": ").next().unwrap_or_default().to_string();
            let phase = carry.asks.get(&id).copied().unwrap_or_default();
            if phase != Phase::Satisfied {
                return Err(format!(
                    "{NAME}: {id} is in state {}, not satisfied; a close is refused",
                    phase_name(phase)
                ));
            }
            if !ok {
                next.asks.insert(id, Phase::StillOpen);
                return Ok((next, acts));
            }
            next.asks.insert(id.clone(), Phase::Closed);
            for w in carry
                .checks
                .get(&id)
                .map(|a| a.works.clone())
                .unwrap_or_default()
            {
                acts.push(act(
                    WITHDRAW,
                    format!("{w}/withdraw/{id}"),
                    &Job {
                        id: id.clone(),
                        work: w,
                        ..Job::default()
                    },
                    15_000,
                    false,
                ));
            }
            if acts.is_empty() {
                next.asks.remove(&id);
                next.checks.remove(&id);
            }
        }
        Input::Outcome { effect, body, .. } if effect == WITHDRAW => {
            let id = body
                .split(['/', ':'])
                .next()
                .unwrap_or_default()
                .to_string();
            let phase = carry.asks.get(&id).copied().unwrap_or_default();
            if phase != Phase::Closed {
                return Err(format!(
                    "{NAME}: {id} is in state {}, not closed; a withdraw is refused",
                    phase_name(phase)
                ));
            }
            next.asks.remove(&id);
            next.checks.remove(&id);
        }
        Input::Outcome { effect, .. } if effect == OBSERVE => {}
        Input::Outcome { effect, .. } => {
            return Err(format!("{NAME}: no outcome of {effect} is expected"))
        }
        Input::Lost(a) if [CLOSE, WITHDRAW].contains(&a.name.as_str()) => acts.push(a.clone()),
        Input::Lost(_) => {}
        Input::Ran(r) => return Err(format!("{NAME}: no unit is expected, got {r:?}")),
    }
    Ok((next, acts))
}

/// The `VERIFY:` command in a description: the first line that reads `VERIFY: <cmd>`.
pub fn verify_cmd(description: &str) -> Option<String> {
    description.lines().find_map(|l| {
        l.trim_start()
            .strip_prefix("VERIFY:")
            .map(|c| c.trim().to_string())
            .filter(|c| !c.is_empty())
    })
}

/// Two passes over one `content list --json` answer: the open, ask-labelled,
/// non-epic beads that carry a check, and the ask-labelled open epics.
pub fn parse_rows(
    doc: &serde_json::Value,
    label: &str,
) -> (Vec<Ask>, Vec<(String, String, String)>) {
    let rows = doc
        .as_array()
        .or_else(|| doc["issues"].as_array())
        .cloned()
        .unwrap_or_default();
    let (mut asks, mut bogus) = (vec![], vec![]);
    for r in rows {
        let labels: Vec<String> = r["labels"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|l| l.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        if !labels.iter().any(|l| l == label)
            || spira_config::nonwork::row_closed(spira_config::nonwork::Kind::Ask, &r)
        {
            continue;
        }
        let id = r["id"].as_str().unwrap_or_default().to_string();
        let kind = r["issue_type"].as_str().unwrap_or_default();
        if kind == "epic" {
            bogus.push((
                id,
                kind.to_string(),
                r["title"]
                    .as_str()
                    .unwrap_or_default()
                    .chars()
                    .take(60)
                    .collect(),
            ));
            continue;
        }
        if let Some(cmd) = verify_cmd(r["description"].as_str().unwrap_or_default()) {
            let works = labels
                .iter()
                .filter_map(|l| l.strip_prefix("work-bead:"))
                .filter(|w| !w.is_empty())
                .map(str::to_string)
                .collect();
            asks.push(Ask { id, works, cmd });
        }
    }
    (asks, bogus)
}

/// The observe: one `content list` of the open beads carrying the ask label, and the lifecycle
/// states of the work beads the asks name, both over the socket.
pub fn observe(e: &impl crate::Host, label: &str) -> Result<String, String> {
    observe_on(&crate::lc(e), label)
}

pub fn observe_on(lc: &spira_store::lc_call::LcClient, label: &str) -> Result<String, String> {
    let text = lc
        .answer(&[
            "content",
            "list",
            "--limit",
            "0",
            "--json",
            "--label-any",
            label,
        ])
        .map_err(String::from)?;
    let doc: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| format!("content list: {e}"))?;
    let (asks, mislabelled) = parse_rows(&doc, label);
    let mut work_states = BTreeMap::new();
    if asks.iter().any(|a| !a.works.is_empty()) {
        let works: Vec<String> = asks.iter().flat_map(|a| a.works.iter().cloned()).collect();
        for row in spira_store::lc_state::list_ids_on(lc, &works)? {
            work_states.insert(row.bead_id, row.state);
        }
    }
    serde_json::to_string(&Snapshot {
        asks,
        mislabelled,
        work_states,
    })
    .map_err(|e| e.to_string())
}

/// The runner of [`CLOSE`]. A close lost at a restart is asked again though it may have run,
/// so a refused close of an ask whose bead reads closed is success.
fn close(lc: &spira_store::lc_call::LcClient, j: &Job) -> Result<String, String> {
    let r = lc
        .call_stdin(
            &[
                "close",
                j.id.as_str(),
                "--reason-file",
                "-",
                "--actor",
                "claude",
            ],
            &j.reason,
        )
        .map_err(|why| format!("{}: {why}", j.id))?;
    if r.code == 0 || shows_closed(lc, &j.id) {
        Ok(j.id.clone())
    } else {
        Err(format!("{}: close exited {}: {}", j.id, r.code, r.why()))
    }
}

/// `content show`, not `show`: an ask has no lifecycle row.
fn shows_closed(lc: &spira_store::lc_call::LcClient, id: &str) -> bool {
    let Ok(text) = lc.answer(&["content", "show", id, "--json"]) else {
        return false;
    };
    let Ok(doc) = serde_json::from_str::<serde_json::Value>(&text) else {
        return false;
    };
    let row = doc.as_array().and_then(|a| a.first()).unwrap_or(&doc);
    spira_config::nonwork::row_closed(spira_config::nonwork::Kind::Ask, row)
}

/// Every act's runner, by `spec.name`. The check is the one child that stays: the operator's
/// `bash -c <cmd>`, bounded, through `runtime::ports::Proc`.
pub fn run(e: &impl crate::Host, spec: &runtime::EffectSpec) -> Result<String, String> {
    use runtime::ports::Proc;
    let j: Job = serde_json::from_str(&spec.input).unwrap_or_default();
    match spec.name.as_str() {
        CHECK => {
            if j.cmd.trim().is_empty() {
                return Err(format!("{}: an empty VERIFY command is refused", j.id));
            }
            let out = runtime::ports::SysProc.run(&runtime::ports::ProcSpec {
                prog: "bash".into(),
                args: vec!["-c".into(), j.cmd.clone()],
                stdin: vec![],
                deadline: std::time::Duration::from_secs(j.timeout_secs.max(1)),
            });
            let (rc, output) = match out {
                Ok(o) => (
                    o.code.unwrap_or(124),
                    format!(
                        "{}{}",
                        String::from_utf8_lossy(&o.stdout),
                        String::from_utf8_lossy(&o.stderr)
                    ),
                ),
                Err(why) => (124, why),
            };
            serde_json::to_string(&CheckOutcome {
                id: j.id,
                rc,
                output,
            })
            .map_err(|e| e.to_string())
        }
        CLOSE => close(&crate::lc(e), &j),
        WITHDRAW => {
            let client = crate::lc(e);
            let lc = mail::lc::Routed {
                client: Ok(&client),
                unserved: &mail::lc::LcProgram,
            };
            match mail::lc::lift_ask(&lc, &j.work, mail::lc::Lift::Withdraw, "claude") {
                None => Ok(format!("{}/{}", j.id, j.work)),
                Some(w) => Err(format!("{}/{}: {w}", j.id, j.work)),
            }
        }
        other => Err(format!("{NAME}: no runner for {other}")),
    }
}

const ROW_PARTS: &[runtime::rows::Part] = &[
    runtime::rows::Part::Map {
        name: "asks",
        drop: &[],
    },
    runtime::rows::Part::Map {
        name: "checks",
        drop: &[],
    },
    runtime::rows::Part::Field("watch"),
];

/// An ask that is still open after its check is checked again a cadence later; with none open
/// nothing is owed.
fn due_on(cfg: &Cfg, carry: &Carry, input: &Input<Snapshot>, now_ms: u64) -> Option<u64> {
    let checked = matches!(input, Input::Outcome { effect, .. } if effect == CHECK);
    let open = carry
        .asks
        .values()
        .any(|p| matches!(p, Phase::Checking | Phase::StillOpen));
    let cadence_ms = cfg.get(CADENCE_KEY)?.trim().parse::<u64>().ok()? * 1000;
    (checked && open).then_some(now_ms + cadence_ms)
}

task_kernel::hosted!(
    AsksVerify,
    extra = {
        fn due_on(cfg: &Cfg, carry: &Carry, input: &Input<Snapshot>, now_ms: u64) -> Option<u64> {
            due_on(cfg, carry, input, now_ms)
        }
    },
    failure = task_kernel::kit::plain_failure
);

// ---- the task's row ----

/// What this task needs of the host beyond the group's `Host`.
pub trait Needs: 'static {
    /// The label an ask carries.
    fn ask_label(&self) -> &str;
}

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: crate::Host + Needs> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::Only(&["planning/", "lifecycle/"]),
        plane: runtime::Plane::Work,
        signal: &[],
        boot: AsksVerify::boot,
        cadence_ms: task_kernel::kit::cadence_ms::<AsksVerify, S>,
        files: |_| vec![],
        units: |_| vec![],
        forge: &[],
        topics: &[],
        period: None,
        effects: EFFECTS,
        runners: &[
            (OBSERVE, |e, _, s| {
                e.watch_track(&s.input);
                observe(e, e.ask_label())
            }),
            (CHECK, |e, _, s| run(e, s)),
            (CLOSE, |e, _, s| run(e, s)),
            (WITHDRAW, |e, _, s| run(e, s)),
        ],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: task_kernel::kit::build::<AsksVerify, S>,
    };
}

#[cfg(test)]
impl Needs for crate::tests::Nowhere {
    fn ask_label(&self) -> &str {
        ""
    }
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    ("asks.verify.check", runtime::pools::EffectClass::Host),
    ("asks.verify.close", runtime::pools::EffectClass::Store),
    ("asks.verify.observe", runtime::pools::EffectClass::Store),
    ("asks.verify.withdraw", runtime::pools::EffectClass::Store),
];

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn cfg(pairs: &[(&str, &str)]) -> Cfg {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn ask(id: &str, works: &[&str], cmd: &str) -> Ask {
        Ask {
            id: id.into(),
            works: works.iter().map(|w| w.to_string()).collect(),
            cmd: cmd.into(),
        }
    }

    fn snap(asks: Vec<Ask>) -> Input<Snapshot> {
        Input::Observed(Snapshot {
            asks,
            ..Snapshot::default()
        })
    }

    fn carry(phases: &[(&str, Phase)]) -> Carry {
        Carry {
            asks: phases.iter().map(|(i, p)| (i.to_string(), *p)).collect(),
            ..Carry::default()
        }
    }

    fn checked(id: &str, rc: i32) -> Input<Snapshot> {
        Input::Outcome {
            effect: CHECK.into(),
            ok: true,
            body: json!({"id": id, "rc": rc, "output": "out"}).to_string(),
        }
    }

    fn outcome(effect: &str, ok: bool, body: &str) -> Input<Snapshot> {
        Input::Outcome {
            effect: effect.into(),
            ok,
            body: body.into(),
        }
    }

    fn names(acts: &[Act]) -> Vec<&str> {
        acts.iter().map(|a| a.name.as_str()).collect()
    }

    fn job(a: &Act) -> Job {
        serde_json::from_str(&a.input).unwrap()
    }

    fn lost(name: &str) -> Act {
        Act {
            name: name.into(),
            key: "k".into(),
            input: "i".into(),
            deadline_ms: 1,
            probe: false,
        }
    }

    #[test_id(td55n9f)]
    #[test]
    fn a_fire_changes_nothing_and_asks_nothing() {
        let c = carry(&[("a", Phase::Checking)]);
        let (next, acts) = decide(&cfg(&[]), &c, &Input::Fire, 5).unwrap();
        assert_eq!(next, c);
        assert!(acts.is_empty());
    }

    #[test_id(tgu25lx)]
    #[test]
    fn an_observed_ask_is_checked_as_a_probe_with_the_configured_timeout() {
        let (next, acts) = decide(
            &cfg(&[("SPIRA_VERIFY_TIMEOUT", "7")]),
            &Carry::default(),
            &snap(vec![ask("a1", &["w1"], "true")]),
            1_000,
        )
        .unwrap();
        assert_eq!(next.asks["a1"], Phase::Checking);
        assert_eq!(next.checks["a1"].cmd, "true");
        assert_eq!(names(&acts), [CHECK]);
        assert!(acts[0].probe);
        assert_eq!(acts[0].deadline_ms, 7_000);
        assert!(acts[0].key.starts_with("a1/") && acts[0].key.ends_with("/1000"));
        assert_eq!(job(&acts[0]).timeout_secs, 7);
    }

    #[test_id(tn1858v)]
    #[test]
    fn a_missing_or_unparseable_timeout_is_two_minutes() {
        for c in [cfg(&[]), cfg(&[("SPIRA_VERIFY_TIMEOUT", "soon")])] {
            let (_, acts) =
                decide(&c, &Carry::default(), &snap(vec![ask("a", &[], "x")]), 0).unwrap();
            assert_eq!(acts[0].deadline_ms, 120_000);
        }
    }

    #[test_id(tsw4coa)]
    #[test]
    fn terminal_work_beads_are_dropped_from_the_checks_a_close_will_withdraw() {
        let mut s = Snapshot {
            asks: vec![ask("a", &["live", "done", "unknown"], "x")],
            ..Snapshot::default()
        };
        s.work_states.insert("live".into(), "WORKING".into());
        s.work_states.insert("done".into(), "LANDED".into());
        let (next, _) = decide(&cfg(&[]), &Carry::default(), &Input::Observed(s), 0).unwrap();
        assert_eq!(next.checks["a"].works, ["live", "unknown"]);
    }

    #[test_id(t3rgpt8)]
    #[test]
    fn an_ask_already_satisfied_or_closed_is_not_checked_again() {
        let c = carry(&[("s", Phase::Satisfied), ("c", Phase::Closed)]);
        let (next, acts) = decide(
            &cfg(&[]),
            &c,
            &snap(vec![ask("s", &[], "x"), ask("c", &[], "x")]),
            0,
        )
        .unwrap();
        assert!(acts.is_empty());
        assert_eq!(next.asks, c.asks);
    }

    #[test_id(tiq16x7)]
    #[test]
    fn an_ask_still_open_is_rechecked_without_a_state_change() {
        let c = carry(&[("a", Phase::StillOpen), ("b", Phase::Checking)]);
        let (next, acts) = decide(
            &cfg(&[]),
            &c,
            &snap(vec![ask("a", &[], "x"), ask("b", &[], "y")]),
            0,
        )
        .unwrap();
        assert_eq!(names(&acts), [CHECK, CHECK]);
        assert_eq!(next.asks, c.asks);
    }

    #[test_id(t4bgmj3)]
    #[test]
    fn an_ask_that_left_the_store_is_forgotten_unless_it_is_satisfied_or_closed() {
        let c = carry(&[
            ("gone", Phase::StillOpen),
            ("sat", Phase::Satisfied),
            ("cl", Phase::Closed),
        ]);
        let (next, _) = decide(&cfg(&[]), &c, &snap(vec![]), 0).unwrap();
        assert!(!next.asks.contains_key("gone"));
        assert!(next.asks.contains_key("sat") && next.asks.contains_key("cl"));
    }

    #[test_id(tn3i8px)]
    #[test]
    fn a_mislabelled_epic_is_published_through_the_watch() {
        let s = Snapshot {
            mislabelled: vec![("e1".into(), "epic".into(), "T".into())],
            ..Snapshot::default()
        };
        let (next, acts) = decide(&cfg(&[]), &Carry::default(), &Input::Observed(s), 9).unwrap();
        assert_ne!(next.watch, Watched::default());
        assert!(!acts.is_empty());
    }

    #[test_id(t46rfo0)]
    #[test]
    fn a_check_that_passes_satisfies_the_ask_and_asks_for_the_close_quoting_its_command() {
        let mut c = carry(&[("a", Phase::Checking)]);
        c.checks.insert("a".into(), ask("a", &["w"], "make ok"));
        let (next, acts) = decide(&cfg(&[]), &c, &checked("a", 0), 0).unwrap();
        assert_eq!(next.asks["a"], Phase::Satisfied);
        assert_eq!(names(&acts), [CLOSE]);
        assert_eq!(acts[0].key, "a/close");
        assert!(!acts[0].probe);
        assert_eq!(job(&acts[0]).reason, close_reason("make ok", "out"));
    }

    #[test_id(to44lq8)]
    #[test]
    fn a_check_that_fails_moves_a_checking_ask_to_still_open_and_keeps_a_still_open_one() {
        let (next, acts) = decide(
            &cfg(&[]),
            &carry(&[("a", Phase::Checking)]),
            &checked("a", 1),
            0,
        )
        .unwrap();
        assert_eq!(next.asks["a"], Phase::StillOpen);
        assert!(acts.is_empty());
        let (next, _) = decide(
            &cfg(&[]),
            &carry(&[("a", Phase::StillOpen)]),
            &checked("a", 2),
            0,
        )
        .unwrap();
        assert_eq!(next.asks["a"], Phase::StillOpen);
    }

    #[test_id(tc9vvy2)]
    #[test]
    fn a_check_outcome_for_an_ask_not_being_checked_is_refused() {
        let err = decide(
            &cfg(&[]),
            &carry(&[("a", Phase::Closed)]),
            &checked("a", 0),
            0,
        )
        .unwrap_err();
        assert!(err.contains("a is in state closed, not checking"), "{err}");
    }

    #[test_id(t2d22v0)]
    #[test]
    fn a_failed_or_unreadable_check_outcome_changes_nothing() {
        let c = carry(&[("a", Phase::Satisfied)]);
        let failed = outcome(CHECK, false, "{\"id\":\"a\",\"rc\":0}");
        assert_eq!(
            decide(&cfg(&[]), &c, &failed, 0).unwrap(),
            (c.clone(), vec![])
        );
        let junk = outcome(CHECK, true, "not json");
        assert_eq!(decide(&cfg(&[]), &c, &junk, 0).unwrap(), (c, vec![]));
    }

    #[test_id(tmez39q)]
    #[test]
    fn a_close_withdraws_each_recorded_work_bead() {
        let mut c = carry(&[("a", Phase::Satisfied)]);
        c.checks.insert("a".into(), ask("a", &["w1", "w2"], "x"));
        let (next, acts) = decide(&cfg(&[]), &c, &outcome(CLOSE, true, "a: closed"), 0).unwrap();
        assert_eq!(next.asks["a"], Phase::Closed);
        assert_eq!(names(&acts), [WITHDRAW, WITHDRAW]);
        assert_eq!(acts[0].key, "w1/withdraw/a");
        assert_eq!(job(&acts[1]).work, "w2");
    }

    #[test_id(teqyd3j)]
    #[test]
    fn a_close_with_no_work_to_withdraw_forgets_the_ask() {
        let mut c = carry(&[("a", Phase::Satisfied)]);
        c.checks.insert("a".into(), ask("a", &[], "x"));
        let (next, acts) = decide(&cfg(&[]), &c, &outcome(CLOSE, true, "a: closed"), 0).unwrap();
        assert!(acts.is_empty());
        assert!(next.asks.is_empty() && next.checks.is_empty());
    }

    #[test_id(t88js6z)]
    #[test]
    fn a_failed_close_reopens_the_ask_and_a_close_out_of_turn_is_refused() {
        let (next, acts) = decide(
            &cfg(&[]),
            &carry(&[("a", Phase::Satisfied)]),
            &outcome(CLOSE, false, "a: no"),
            0,
        )
        .unwrap();
        assert_eq!(next.asks["a"], Phase::StillOpen);
        assert!(acts.is_empty());
        let err = decide(
            &cfg(&[]),
            &carry(&[("a", Phase::Checking)]),
            &outcome(CLOSE, true, "a: closed"),
            0,
        )
        .unwrap_err();
        assert!(
            err.contains("a is in state checking, not satisfied"),
            "{err}"
        );
    }

    #[test_id(td6fwvp)]
    #[test]
    fn a_withdraw_after_the_close_forgets_the_ask_and_one_before_it_is_refused() {
        let mut c = carry(&[("a", Phase::Closed)]);
        c.checks.insert("a".into(), ask("a", &["w"], "x"));
        let (next, _) = decide(&cfg(&[]), &c, &outcome(WITHDRAW, true, "a/w"), 0).unwrap();
        assert!(next.asks.is_empty() && next.checks.is_empty());
        let err = decide(
            &cfg(&[]),
            &carry(&[("a", Phase::Satisfied)]),
            &outcome(WITHDRAW, true, "a:w"),
            0,
        )
        .unwrap_err();
        assert!(err.contains("a is in state satisfied, not closed"), "{err}");
    }

    #[test_id(t737z7r)]
    #[test]
    fn the_observe_outcome_is_ignored_and_a_foreign_outcome_is_refused() {
        let c = Carry::default();
        assert_eq!(
            decide(&cfg(&[]), &c, &outcome(OBSERVE, true, "{}"), 0).unwrap(),
            (c.clone(), vec![])
        );
        let err = decide(&cfg(&[]), &c, &outcome("other", true, ""), 0).unwrap_err();
        assert!(err.contains("no outcome of other is expected"), "{err}");
    }

    #[test_id(t5r2yqa)]
    #[test]
    fn a_lost_close_or_withdraw_is_asked_again_and_any_other_loss_is_dropped() {
        for n in [CLOSE, WITHDRAW] {
            let (_, acts) = decide(&cfg(&[]), &Carry::default(), &Input::Lost(lost(n)), 0).unwrap();
            assert_eq!(acts, [lost(n)]);
        }
        let (_, acts) = decide(&cfg(&[]), &Carry::default(), &Input::Lost(lost(CHECK)), 0).unwrap();
        assert!(acts.is_empty());
    }

    #[test_id(tndb3fw)]
    #[test]
    fn a_unit_end_is_refused() {
        let ran = Input::Ran(runtime::units::UnitRan {
            handle: runtime::units::UnitHandle::of(NAME, "leg").unwrap(),
            exit: runtime::units::Exit::Code(0),
            duration_ms: 1,
        });
        let err = decide(&cfg(&[]), &Carry::default(), &ran, 0).unwrap_err();
        assert!(err.contains("no unit is expected"), "{err}");
    }

    #[test_id(tp143st)]
    #[test]
    fn the_close_reason_cuts_the_evidence_at_400_bytes_on_a_char_boundary() {
        let long = "é".repeat(300);
        let r = close_reason("c", &long);
        let evidence = r.split("Evidence: ").nth(1).unwrap();
        assert_eq!(evidence.len(), 400);
        assert!(close_reason("c", "short").ends_with("Evidence: short"));
        assert!(close_reason("cmd x", "").contains("cmd x → exit 0"));
    }

    #[test_id(t9r2gbe)]
    #[test]
    fn the_verify_command_is_the_first_nonempty_verify_line() {
        assert_eq!(
            verify_cmd("text\n  VERIFY: git log\nVERIFY: other"),
            Some("git log".into())
        );
        assert_eq!(verify_cmd("VERIFY:   \nVERIFY: ok"), Some("ok".into()));
        assert_eq!(verify_cmd("no check here"), None);
    }

    #[test_id(tjkuip5)]
    #[test]
    fn rows_split_into_checkable_asks_and_mislabelled_epics() {
        let doc = json!([
            {"id":"a1","issue_type":"task","labels":["ask","work-bead:w1","work-bead:"],"description":"VERIFY: true"},
            {"id":"a2","issue_type":"task","labels":["ask"],"description":"no verify"},
            {"id":"a3","issue_type":"task","labels":["other"],"description":"VERIFY: true"},
            {"id":"e1","issue_type":"epic","labels":["ask"],"title":"An epic","description":"VERIFY: true"},
        ]);
        let (asks, bogus) = parse_rows(&doc, "ask");
        assert_eq!(asks, [ask("a1", &["w1"], "true")]);
        assert_eq!(bogus, [("e1".into(), "epic".into(), "An epic".into())]);
        let wrapped = json!({"issues": doc});
        assert_eq!(parse_rows(&wrapped, "ask").0.len(), 1);
        assert!(parse_rows(&json!("x"), "ask").0.is_empty());
    }

    #[test_id(tfm35qy)]
    #[test]
    fn a_check_outcome_with_an_ask_still_open_is_due_a_cadence_later() {
        let c = cfg(&[(CADENCE_KEY, "30")]);
        let open = carry(&[("a", Phase::StillOpen)]);
        let done = checked("a", 1);
        assert_eq!(due_on(&c, &open, &done, 1_000), Some(31_000));
        assert_eq!(
            due_on(&c, &carry(&[("a", Phase::Closed)]), &done, 1_000),
            None
        );
        assert_eq!(due_on(&c, &open, &Input::Fire, 1_000), None);
        assert_eq!(due_on(&cfg(&[]), &open, &done, 1_000), None);
        assert_eq!(
            due_on(&cfg(&[(CADENCE_KEY, "x")]), &open, &done, 1_000),
            None
        );
    }
}
