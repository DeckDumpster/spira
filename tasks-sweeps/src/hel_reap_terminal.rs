//! # hel.reap_terminal — contract
//!
//! Family C of the scheduler consolidation, ported. The sections below are the contract page `wiki/projects/spira/designs/tasks/hel-reap-terminal.md`.
//!
//! ## Tick
//!
//! - **Calendar:** `OnCalendar=*-*-* *:20:00`, `RandomizedDelaySec=120`, `AccuracySec=2min`,
//!   `Persistent=true` (unit file). The jitter comes from `Ctx::rand_u64`, which is seeded.
//! - **Catch-up:** an overdue tick fires **once**. `last_fired` is carried in an emitted
//!   `hel.reap_terminal.state` event, because `Timer` does not survive a restart
//!   (`runtime/src/event.rs:290-300`).
//! - **Single-flight:** one pass at a time. A pass is one observe followed by at most N removals,
//!   each its own effect, so no effect runs as long as the unit's `TimeoutStartSec=900`.
//! - **Wake:** none besides the calendar. A `lifecycle.terminal` event could wake it later; that is
//!   not proposed here.
//!
//! ## Observe
//!
//! `hel.reap_terminal.observe` (class `host`, deadline 120 s; the 120 s matches the store read
//! today, `hel/src/main.rs:143-144`). Snapshot:
//! `{halted, rows:{id→state}, entries:[{name, is_dir, is_git, repo, unsaved:No|Yes|Unknown, age_secs, held:Option<why>}]}`.
//! - `halted`: `run/world.halted`, which replaces `ExecStartPre=world guard`
//!   (`spira_world::halt_stamp_in`). The in-process precedent is `spira-runtime/src/world.rs:524`.
//! - `rows`: the entries' rows by id (`spira-lc list --ids`). **An empty live list or a failed
//!   read refuses the whole pass**: a bead with no row is scratch, so a store that lost its rows must not reap. The snapshot carries `rows_ok:false`,
//!   and decide acts on nothing.
//! - `entries`: a read of `run/worktree` (`terminal.rs`), with these fields. Git, the
//!   age walk and the `/proc` scan are not asked for an entry the cheap rules keep (a dot-name, a
//!   holder (a pid or unit record, a lease or `.spira-keep`), a live row), and a refused pass asks none:
//!   - `repo_of` from git-common-dir (`terminal.rs:72-76`, `hel/src/git.rs:237`);
//!   - `unsaved` from `rev-list HEAD --not <landrefs> --branches --glob=refs/archive/*`
//!     (`terminal.rs:60-69`, landrefs via `spira_config::repos`, `real.rs:182-194`);
//!   - `age` as the newest mtime, with a walk capped at 200 000 entries; a tree too big counts as
//!     fresh (`terminal.rs:78`, `terminal.rs:80-100`);
//!   - `held` as a `.spira-keep` marker or a live dwarf lease or `run/hold-<id>.pid` for the name (`terminal::held_by`).
//!
//! ## Decide
//!
//! `hel::terminal::decide(name, state, is_git, unsaved, age, max_age, held)` (`terminal.rs:35-56`).
//! It is already pure, and is reused as is. The rules, in order:
//! 1. a dot-name is the harness tree;
//! 2. held means keep;
//! 3. a terminal state (LANDED, SUPERSEDED, DROPPED, DONE; `spira-store/src/lc_state.rs:85-87`)
//!    means remove as `Terminal`;
//! 4. a live row means keep;
//! 5. no row and younger than `max_age` means keep;
//! 6. otherwise it is `Scratch`.
//!
//! A git checkout with unsaved or unknown commits is kept. **Carry:** `{last_fired}` only. **Fixtures:**
//! `terminal.rs` unit tests, plus `hel/src/tests.rs`.
//!
//! ## Act
//!
//! | Effect | Class | Deadline | Idempotency key | Refuses |
//! |---|---|---|---|---|
//! | `hel.reap_terminal.destroy_worktree` | git | 120 s | `name:path` | it goes through `reap::destroy_worktree` (`hel/src/reap.rs:331`), which refuses a path outside `run/worktree` (`reap.rs:342-346`), a live holder or a WORKING row (`reap.rs:178-196`, and a store that does not answer counts as held), and a failed salvage (`reap.rs:362-364`; that salvage forks `tar` at `reap.rs:260`) |
//! | `hel.reap_terminal.remove_scratch` | host | 60 s | `name` | an entry not directly under the root; a symlink is unlinked, never followed (`terminal.rs:184-191`); a git entry with no resolvable repo (`terminal.rs:160`) |
//! | `hel.reap_terminal.prune` | git | 30 s | `repo:pass` | — (`reap.rs:282`), once per repo that lost a worktree (`terminal.rs:173-175`) |
//!
//! The witness inside `destroy_worktree` today asks `spira-lc show` per bead (the `ClaimProbe for
//! Real`, `real.rs:325-330`). In the task it reads the snapshot's `rows`, and the effect
//! re-checks through `LcClient`.
//!
//! ## Silence
//!
//! On an idle tick (everything KEEP, a halted world, or a standing refused list), the only output is
//! the observe probe: `Input::Fire` changes nothing, so no row is written and no turn committed.
//! The `KEEP` lines (`terminal.rs:145`) become wide-event counts. The git facts of an entry the
//! cheap rules leave undecided are held until a ref or a worktree registration moves.
//!
//! ## Replaces
//!
//! - `spira-reap-terminal-prod.{service,timer}` and `ExecStartPre=world guard`.
//! - Children removed: `spira-lc list` and `spira-lc show`. `git` and `tar` stay.
//! - Pinned keys: `SPIRA_SCRATCH_MAX_AGE_HOURS` (default 24, `main.rs:139`,
//!   `spira/conf.d/SPIRA_SCRATCH_MAX_AGE_HOURS:8`), `SPIRA_RUN` (`real.rs:346`), `SPIRA_REAPLOG`
//!   (`real.rs:336`), `SPIRA_HOME`/`SPIRA_RELEASE` (`main.rs:79`), `SPIRA_METRICS_ENDPOINT`.
//! - **Catalogue note:** the catalogue lists `spira-lc list/state`. The code forks `list` and
//!   `show`, not `state`, on this path (`main.rs:144`, `real.rs:328-329`).
//!
//! ## Reverse
//!
//! Roll back the release, or use `Observe` mode, in which every removal is `effect.shadowed`. A
//! removed worktree is recoverable from the salvage patch and tar (`reap.rs:198`).
//!

use std::collections::BTreeMap;

use runtime::event::EventKindTag;
use serde::{Deserialize, Serialize};

use task_kernel::kit::{Act, Cadence, Cfg, Decision, Input, Spec};

pub const NAME: &str = "hel.reap_terminal";
pub const STREAM: &str = "task.hel.reap_terminal";
pub const TICK: EventKindTag = "hel.reap_terminal.tick";
pub const STATE: EventKindTag = "hel.reap_terminal.state";

pub const OBSERVE: &str = "hel.reap_terminal.observe";
pub const DESTROY_WORKTREE: &str = "hel.reap_terminal.destroy_worktree";
pub const REMOVE_SCRATCH: &str = "hel.reap_terminal.remove_scratch";
pub const PRUNE: &str = "hel.reap_terminal.prune";
pub const EFFECTS: &[&str] = &[OBSERVE, DESTROY_WORKTREE, REMOVE_SCRATCH, PRUNE];

/// `OnCalendar=*-*-* *:20:00`.
pub const CADENCE_KEY: &str = "SPIRA_RUNTIME_HEL_REAP_TERMINAL_CALENDAR";
/// `RandomizedDelaySec=120`.
pub const JITTER_KEY: &str = "SPIRA_RUNTIME_HEL_REAP_TERMINAL_JITTER_SECS";
pub const KEYS: &[&str] = &[
    CADENCE_KEY,
    JITTER_KEY,
    "SPIRA_SCRATCH_MAX_AGE_HOURS",
    "SPIRA_RUN",
    "SPIRA_REAPLOG",
    "SPIRA_RELEASE",
];

pub const SPEC: Spec = Spec {
    name: NAME,
    stream: STREAM,
    tick: TICK,
    state: STATE,
    probe: OBSERVE,
    probe_deadline_ms: 120_000,
    cadence_key: CADENCE_KEY,
    calendar: true,
    effects: EFFECTS,
    keys: KEYS,
    probe_input_key: None,
    jitter_key: Some(JITTER_KEY),
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Unsaved {
    No,
    Yes,
    #[default]
    Unknown,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Entry {
    pub name: String,
    pub is_dir: bool,
    pub is_git: bool,
    pub repo: Option<String>,
    pub unsaved: Unsaved,
    pub age_secs: u64,
    pub held: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Snapshot {
    pub halted: bool,
    /// An empty or failed lifecycle list refuses the whole pass.
    pub rows_ok: bool,
    pub rows: BTreeMap<String, String>,
    pub entries: Vec<Entry>,
}

/// The pass machine (T3). `Observing` is read from older journals and never entered.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    #[default]
    Idle,
    Observing,
    Reaping,
    Refused,
}

/// `state × event → state`. A tick while `reaping` is refused, naming `reaping`.
pub const TRANSITIONS: &[(Phase, &str, Phase)] = &[
    (Phase::Idle, "tick", Phase::Idle),
    (Phase::Idle, "observed:work", Phase::Reaping),
    (Phase::Idle, "observed:idle", Phase::Idle),
    (Phase::Idle, "rows:empty", Phase::Refused),
    (Phase::Refused, "tick", Phase::Refused),
    (Phase::Refused, "observed:idle", Phase::Idle),
    (Phase::Reaping, "outcome", Phase::Reaping),
    (Phase::Reaping, "done", Phase::Idle),
];

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub phase: Phase,
    pub last_fired: Option<u64>,
    /// Removals asked and not yet answered, by entry name.
    pub open: Vec<String>,
    /// Each open checkout's repository, so a removal that succeeds prunes it.
    pub roots: BTreeMap<String, String>,
    /// Repositories that lost a worktree this pass: pruned once the last removal answers.
    pub prune: Vec<String>,
}

pub struct HelReapTerminal {
    pub cadence: Cadence,
    pub cfg: Cfg,
}

fn phase_name(p: Phase) -> &'static str {
    match p {
        Phase::Idle => "idle",
        Phase::Observing => "observing",
        Phase::Reaping => "reaping",
        Phase::Refused => "refused",
    }
}

fn max_age(cfg: &Cfg) -> Result<std::time::Duration, String> {
    let k = "SPIRA_SCRATCH_MAX_AGE_HOURS";
    let raw = cfg
        .get(k)
        .ok_or_else(|| format!("{k} is read but not declared"))?;
    raw.trim()
        .parse::<u64>()
        .map(|h| std::time::Duration::from_secs(h * 3_600))
        .map_err(|_| format!("{k} must be a whole number of hours, got {raw:?}"))
}

fn unsaved_of(u: Unsaved) -> hel::terminal::Unsaved {
    match u {
        Unsaved::No => hel::terminal::Unsaved::No,
        Unsaved::Yes => hel::terminal::Unsaved::Yes,
        Unsaved::Unknown => hel::terminal::Unsaved::Unknown,
    }
}

fn act(name: &str, key: String, input: String, deadline_ms: u64) -> Act {
    Act {
        name: name.into(),
        key,
        input,
        deadline_ms,
        probe: false,
    }
}

/// One answered removal: the entry leaves `open`; a checkout that went marks its repository
/// for the pass's prune; the last answer ends the pass and prunes.
fn answered(carry: &Carry, body: &str, ok: bool) -> (Carry, Vec<Act>) {
    let mut next = carry.clone();
    let name = next
        .open
        .iter()
        .position(|n| n == body.trim())
        .or(if next.open.is_empty() { None } else { Some(0) })
        .map(|i| next.open.remove(i));
    if let Some(root) = name.and_then(|n| next.roots.remove(&n)) {
        if ok && !next.prune.contains(&root) {
            next.prune.push(root);
        }
    }
    if !next.open.is_empty() {
        return (next, vec![]);
    }
    let acts = next
        .prune
        .iter()
        .map(|r| act(PRUNE, format!("prune:{r}"), r.clone(), 30_000))
        .collect();
    (
        Carry {
            last_fired: next.last_fired,
            ..Carry::default()
        },
        acts,
    )
}

/// `hel::terminal::decide` per entry, reused as is.
pub fn decide(cfg: &Cfg, carry: &Carry, input: &Input<Snapshot>, now_ms: u64) -> Decision<Carry> {
    match input {
        Input::Fire if carry.phase == Phase::Reaping => Err(format!(
            "{NAME}: a tick in state reaping: {} removal(s) have not answered",
            carry.open.len()
        )),
        Input::Fire => Ok((carry.clone(), vec![])),
        // A pass whose removals never all answered ends here: the next tick decides afresh.
        Input::Observed(_) if carry.phase == Phase::Reaping => Ok((
            Carry {
                last_fired: carry.last_fired,
                ..Carry::default()
            },
            vec![],
        )),
        Input::Observed(s) if s.halted => Ok((carry.clone(), vec![])),
        Input::Observed(s) if !s.rows_ok => Ok((
            Carry {
                phase: Phase::Refused,
                last_fired: carry.last_fired,
                ..Carry::default()
            },
            vec![],
        )),
        Input::Observed(s) => {
            let max_age = max_age(cfg)?;
            let mut next = Carry {
                last_fired: carry.last_fired,
                ..Carry::default()
            };
            let mut acts = vec![];
            for e in &s.entries {
                let held = e.held.as_ref().map(|_| "held");
                let d = hel::terminal::decide(
                    &e.name,
                    s.rows.get(&e.name).map(String::as_str),
                    e.is_git,
                    if e.is_git {
                        unsaved_of(e.unsaved)
                    } else {
                        hel::terminal::Unsaved::No
                    },
                    std::time::Duration::from_secs(e.age_secs),
                    max_age,
                    held,
                );
                let hel::terminal::Decision::Remove(why) = d else {
                    continue;
                };
                let tag = if why == hel::terminal::Why::Terminal {
                    "terminal"
                } else {
                    "scratch"
                };
                match &e.repo {
                    Some(root) => {
                        let d = super::hel_reap_stale::Destroy {
                            id: e.name.clone(),
                            path: String::new(),
                            root: root.clone(),
                            why: format!("reap-terminal: {tag}"),
                        };
                        acts.push(act(
                            DESTROY_WORKTREE,
                            format!("{}:destroy", e.name),
                            serde_json::to_string(&d).map_err(|e| e.to_string())?,
                            120_000,
                        ));
                        next.roots.insert(e.name.clone(), root.clone());
                    }
                    // A checkout whose repository does not resolve cannot go through the chokepoint.
                    None if e.is_git => continue,
                    None => acts.push(act(REMOVE_SCRATCH, e.name.clone(), e.name.clone(), 60_000)),
                }
                next.open.push(e.name.clone());
            }
            if acts.is_empty() {
                return Ok((
                    Carry {
                        phase: Phase::Idle,
                        ..next
                    },
                    vec![],
                ));
            }
            next.phase = Phase::Reaping;
            next.last_fired = Some(now_ms);
            Ok((next, acts))
        }
        Input::Outcome { effect, ok, body }
            if (effect == DESTROY_WORKTREE || effect == REMOVE_SCRATCH)
                && carry.phase == Phase::Reaping =>
        {
            Ok(answered(carry, body, *ok))
        }
        // A prune answers after its pass ended, as does a removal that outlived its pass.
        Input::Outcome { effect, .. }
            if effect == PRUNE || effect == DESTROY_WORKTREE || effect == REMOVE_SCRATCH =>
        {
            Ok((carry.clone(), vec![]))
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

/// What the observe reads off the disk: the worktree root.
pub fn files(s: &impl task_kernel::Settings) -> Vec<std::path::PathBuf> {
    let mut files = vec![];
    files.extend(task_kernel::dirs::dirs_to_depth(
        &s.run_dir().join("worktree"),
        1,
    ));
    files
}

/// The earliest moment an entry the pass kept stops being kept: a row-less one when it passes the scratch
/// age, and an entry a keep marker or holder record holds, looked at again a cadence on.
pub fn due(cfg: &Cfg, snap: &Snapshot, now_ms: u64) -> Option<u64> {
    let max_age = max_age(cfg).ok()?.as_secs();
    if snap.halted || !snap.rows_ok {
        return None;
    }
    let ageing = snap
        .entries
        .iter()
        .filter(|e| {
            e.held.is_none()
                && !e.name.starts_with('.')
                && !snap.rows.contains_key(&e.name)
                && e.age_secs < max_age
        })
        .map(|e| now_ms + (max_age - e.age_secs) * 1000);
    let held = snap
        .entries
        .iter()
        .any(|e| e.held.is_some())
        .then(|| task_kernel::kit::first_cadence_ms(cfg, &SPEC).map(|gap| now_ms + gap))
        .flatten();
    ageing.chain(held).min()
}

/// The runner of [`OBSERVE`]: one lifecycle `list` over the socket (an empty or failed list
/// refuses the pass), `hel::terminal::scan` in-process, and the world's halt stamp.
pub fn observe(
    real: &hel::real::Real,
    lc: &spira_store::lc_call::LcClient,
) -> Result<String, String> {
    if real.run().join("world.halted").exists() {
        return serde_json::to_string(&Snapshot {
            halted: true,
            ..Snapshot::default()
        })
        .map_err(|e| e.to_string());
    }
    let names = hel::terminal::names(real)?;
    let alive = spira_store::lc_state::list_live_on(lc).is_ok_and(|r| !r.is_empty());
    let Some(read) = alive
        .then(|| spira_store::lc_state::list_ids_on(lc, &names).ok())
        .flatten()
    else {
        return serde_json::to_string(&Snapshot {
            rows_ok: false,
            ..Snapshot::default()
        })
        .map_err(|e| e.to_string());
    };
    let rows: BTreeMap<String, String> = read.into_iter().map(|r| (r.bead_id, r.state)).collect();
    let listed = hel::terminal::scan(
        real,
        &rows.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
    )?;
    let entries = listed
        .into_iter()
        .map(|e| Entry {
            name: e.name,
            is_dir: e.is_dir,
            is_git: e.is_git,
            repo: e.repo.map(|r| r.display().to_string()),
            unsaved: match e.unsaved {
                hel::terminal::Unsaved::No => Unsaved::No,
                hel::terminal::Unsaved::Yes => Unsaved::Yes,
                hel::terminal::Unsaved::Unknown => Unsaved::Unknown,
            },
            age_secs: e.age.as_secs(),
            held: e.held.map(str::to_string),
        })
        .collect();
    serde_json::to_string(&Snapshot {
        halted: false,
        rows_ok: true,
        rows,
        entries,
    })
    .map_err(|e| e.to_string())
}

/// The runner of [`DESTROY_WORKTREE`]: `reap::destroy_worktree` on `<run>/worktree/<name>`.
pub fn destroy(real: &hel::real::Real, input: &str) -> Result<String, String> {
    hel::reap::with_actor(&format!("spira-runtime {DESTROY_WORKTREE}"), || {
        destroy_unnamed(real, input)
    })
}

fn destroy_unnamed(real: &hel::real::Real, input: &str) -> Result<String, String> {
    use hel::ports::World;
    let mut d: super::hel_reap_stale::Destroy =
        serde_json::from_str(input).map_err(|e| e.to_string())?;
    if d.id.is_empty() || d.id.contains('/') || d.id.starts_with('.') {
        return Err(format!("{:?} is not an entry name — refusing", d.id));
    }
    d.path = real.worktrees().join(&d.id).display().to_string();
    super::hel_reap_stale::destroy_unnamed(
        real,
        &serde_json::to_string(&d).map_err(|e| e.to_string())?,
    )
}

/// The runner of [`REMOVE_SCRATCH`]: a non-git entry directly under the worktree root.
pub fn remove_scratch(real: &hel::real::Real, name: &str) -> Result<String, String> {
    use hel::ports::World;
    let name = name.trim();
    if name.is_empty() || name.contains('/') || name.starts_with('.') {
        return Err(format!("{name:?} is not an entry name — refusing"));
    }
    let root = real.worktrees();
    let path = root.join(name);
    if path.join(".git").exists() {
        return Err(format!(
            "{name} is a git checkout — refusing to remove it as scratch"
        ));
    }
    if hel::terminal::remove_scratch(&root, &path) {
        Ok(name.to_string())
    } else {
        Err(format!("{name}: scratch removal did not complete"))
    }
}

/// The runner of [`PRUNE`]: `git worktree prune` on one repository.
pub fn prune(real: &hel::real::Real, root: &str) -> Result<String, String> {
    hel::reap::with_actor(&format!("spira-runtime {PRUNE}"), || {
        prune_unnamed(real, root)
    })
}

fn prune_unnamed(real: &hel::real::Real, root: &str) -> Result<String, String> {
    use hel::ports::World;
    real.prune(std::path::Path::new(root.trim()));
    Ok(format!("pruned {root}"))
}

const ROW_PARTS: &[runtime::rows::Part] = &[
    runtime::rows::Part::Field("phase"),
    runtime::rows::Part::Field("last_fired"),
    runtime::rows::Part::Field("open"),
    runtime::rows::Part::Map {
        name: "roots",
        drop: &[],
    },
    runtime::rows::Part::Field("prune"),
];

task_kernel::hosted!(
    HelReapTerminal,
    catch_up = task_kernel::kit::catch_up_always,
    extra = {
        fn due_after(cfg: &Cfg, _carry: &Carry, snapshot: &Snapshot, now_ms: u64) -> Option<u64> {
            due(cfg, snapshot, now_ms)
        }
    }
);

// ---- the task's row ----

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: crate::Host> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::Looks {
            wakes: &["lifecycle/", "planning/", "readiness/", "deliveries/"],
            looks: &["locks/lifecycle/"],
        },
        plane: runtime::Plane::Work,
        signal: &[],
        boot: HelReapTerminal::boot,
        cadence_ms: task_kernel::kit::cadence_ms::<HelReapTerminal, S>,
        files,
        units: |_| vec![],
        forge: &[],
        topics: task_kernel::topics::HEARS_WORLD,
        period: None,
        effects: EFFECTS,
        runners: &[
            (OBSERVE, |e, _, _| {
                observe(&crate::hel_reap_stale::hel_world(e)?, &crate::lc(e))
            }),
            (DESTROY_WORKTREE, |e, _, s| {
                destroy(&crate::hel_reap_stale::hel_world(e)?, &s.input)
            }),
            (REMOVE_SCRATCH, |e, _, s| {
                remove_scratch(&crate::hel_reap_stale::hel_world(e)?, &s.input)
            }),
            (PRUNE, |e, _, s| {
                prune(&crate::hel_reap_stale::hel_world(e)?, &s.input)
            }),
        ],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: task_kernel::kit::build::<HelReapTerminal, S>,
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    (
        "hel.reap_terminal.destroy_worktree",
        runtime::pools::EffectClass::Git,
    ),
    (
        "hel.reap_terminal.observe",
        runtime::pools::EffectClass::Store,
    ),
    ("hel.reap_terminal.prune", runtime::pools::EffectClass::Git),
    (
        "hel.reap_terminal.remove_scratch",
        runtime::pools::EffectClass::Host,
    ),
];

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> Cfg {
        [
            (CADENCE_KEY, "*-*-* *:20:00"),
            (JITTER_KEY, "0"),
            ("SPIRA_SCRATCH_MAX_AGE_HOURS", "5"),
            ("SPIRA_RUN", "r"),
            ("SPIRA_REAPLOG", "l"),
            ("SPIRA_RELEASE", "x"),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
    }

    const AGE: u64 = 5 * 3_600;

    fn entry(name: &str, repo: Option<&str>, is_git: bool, age_secs: u64) -> Entry {
        Entry {
            name: name.into(),
            is_dir: true,
            is_git,
            repo: repo.map(String::from),
            unsaved: Unsaved::No,
            age_secs,
            held: None,
        }
    }

    fn snap(rows: &[(&str, &str)], entries: Vec<Entry>) -> Snapshot {
        Snapshot {
            halted: false,
            rows_ok: true,
            rows: rows
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            entries,
        }
    }

    fn observe_at(carry: &Carry, s: Snapshot, now: u64) -> (Carry, Vec<Act>) {
        decide(&cfg(), carry, &Input::Observed(s), now).unwrap()
    }

    fn answer(carry: &Carry, effect: &str, ok: bool, body: &str) -> (Carry, Vec<Act>) {
        let input = Input::Outcome {
            effect: effect.into(),
            ok,
            body: body.into(),
        };
        decide(&cfg(), carry, &input, 9).unwrap()
    }

    fn reaping(open: &[&str], roots: &[(&str, &str)]) -> Carry {
        Carry {
            phase: Phase::Reaping,
            last_fired: Some(1),
            open: open.iter().map(|s| s.to_string()).collect(),
            roots: roots
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            prune: vec![],
        }
    }

    #[test_id(tgtp227)]
    #[test]
    fn a_terminal_checkout_is_destroyed_through_its_repository_and_remembered_for_the_prune() {
        let (c, acts) = observe_at(
            &Carry::default(),
            snap(&[("t", "LANDED")], vec![entry("t", Some("repo"), true, 0)]),
            77,
        );
        assert_eq!(acts.len(), 1);
        assert_eq!(
            (acts[0].name.as_str(), acts[0].key.as_str()),
            (DESTROY_WORKTREE, "t:destroy")
        );
        let d: crate::hel_reap_stale::Destroy = serde_json::from_str(&acts[0].input).unwrap();
        assert_eq!(
            (d.root.as_str(), d.why.as_str()),
            ("repo", "reap-terminal: terminal")
        );
        assert_eq!(c.phase, Phase::Reaping);
        assert_eq!(c.open, ["t"]);
        assert_eq!(c.roots.get("t").map(String::as_str), Some("repo"));
        assert_eq!(c.last_fired, Some(77));
    }

    #[test_id(tkluyzf)]
    #[test]
    fn a_row_less_scratch_directory_goes_only_once_past_the_scratch_age() {
        let old = observe_at(
            &Carry::default(),
            snap(&[], vec![entry("s", None, false, AGE)]),
            1,
        );
        assert_eq!(old.1.len(), 1);
        assert_eq!(
            (
                old.1[0].name.as_str(),
                old.1[0].input.as_str(),
                old.1[0].deadline_ms
            ),
            (REMOVE_SCRATCH, "s", 60_000)
        );
        let young = observe_at(
            &Carry::default(),
            snap(&[], vec![entry("s", None, false, AGE - 1)]),
            1,
        );
        assert_eq!((young.0.phase, young.1.len()), (Phase::Idle, 0));
    }

    #[test_id(tx6wpoh)]
    #[test]
    fn a_live_held_hidden_or_unsaved_entry_is_kept() {
        let mut held = entry("h", None, false, AGE);
        held.held = Some("keep".into());
        let mut unsaved = entry("u", Some("r"), true, 0);
        unsaved.unsaved = Unsaved::Yes;
        let mut unknown = entry("k", Some("r"), true, 0);
        unknown.unsaved = Unsaved::Unknown;
        let (c, acts) = observe_at(
            &Carry::default(),
            snap(
                &[
                    ("live", "WORKING"),
                    ("u", "LANDED"),
                    ("k", "LANDED"),
                    ("h", "LANDED"),
                ],
                vec![
                    entry("live", None, false, AGE),
                    entry(".harness", None, false, AGE),
                    held,
                    unsaved,
                    unknown,
                ],
            ),
            1,
        );
        assert!(acts.is_empty());
        assert_eq!(c.phase, Phase::Idle);
    }

    #[test_id(tw3g92w)]
    #[test]
    fn a_checkout_whose_repository_does_not_resolve_is_left_and_a_plain_directory_is_not() {
        let (_, acts) = observe_at(
            &Carry::default(),
            snap(&[("g", "LANDED")], vec![entry("g", None, true, 0)]),
            1,
        );
        assert!(acts.is_empty());
        let (_, acts) = observe_at(
            &Carry::default(),
            snap(&[("d", "LANDED")], vec![entry("d", None, false, 0)]),
            1,
        );
        assert_eq!(acts.len(), 1);
    }

    #[test_id(tgluqet)]
    #[test]
    fn a_halted_world_changes_nothing_and_an_unlisted_lifecycle_refuses_the_pass() {
        let prior = Carry {
            last_fired: Some(4),
            ..Carry::default()
        };
        let halted = Snapshot {
            halted: true,
            ..Snapshot::default()
        };
        assert_eq!(observe_at(&prior, halted, 1), (prior.clone(), vec![]));
        let (c, acts) = observe_at(&prior, Snapshot::default(), 1);
        assert_eq!(
            (c.phase, c.last_fired, acts.len()),
            (Phase::Refused, Some(4), 0)
        );
    }

    #[test_id(tk9ntrx)]
    #[test]
    fn a_pass_that_removes_nothing_goes_back_to_idle_without_stamping_a_firing() {
        let (c, acts) = observe_at(
            &Carry {
                phase: Phase::Refused,
                ..Carry::default()
            },
            snap(&[], vec![]),
            50,
        );
        assert_eq!((c.phase, c.last_fired, acts.len()), (Phase::Idle, None, 0));
    }

    #[test_id(tqnzpsz)]
    #[test]
    fn a_scratch_age_that_is_not_a_number_of_hours_refuses_the_observe() {
        let mut c = cfg();
        c.insert("SPIRA_SCRATCH_MAX_AGE_HOURS".into(), "soon".into());
        let e = decide(
            &c,
            &Carry::default(),
            &Input::Observed(snap(&[], vec![])),
            0,
        )
        .unwrap_err();
        assert!(e.contains("whole number of hours"), "{e}");
    }

    #[test_id(ty7ujti)]
    #[test]
    fn a_tick_is_refused_while_removals_are_unanswered_and_otherwise_changes_nothing() {
        let busy = reaping(&["a", "b"], &[]);
        let e = decide(&cfg(), &busy, &Input::Fire, 0).unwrap_err();
        assert!(e.contains("2 removal(s)"), "{e}");
        let idle = Carry::default();
        assert_eq!(
            decide(&cfg(), &idle, &Input::Fire, 0).unwrap(),
            (idle.clone(), vec![])
        );
    }

    #[test_id(tk5vbwr)]
    #[test]
    fn an_observe_in_an_unfinished_pass_abandons_it_and_keeps_only_the_last_firing() {
        let busy = reaping(&["a"], &[("a", "r")]);
        let (c, acts) = observe_at(&busy, snap(&[], vec![]), 0);
        assert_eq!(
            (c, acts.len()),
            (
                Carry {
                    last_fired: Some(1),
                    ..Carry::default()
                },
                0
            )
        );
    }

    #[test_id(tzhrwu4)]
    #[test]
    fn the_last_answered_removal_prunes_each_repository_that_lost_a_checkout_once() {
        let busy = reaping(&["a", "b"], &[("a", "r"), ("b", "r")]);
        let (c, acts) = answer(&busy, DESTROY_WORKTREE, true, "a");
        assert!(acts.is_empty());
        assert_eq!(c.open, ["b"]);
        assert_eq!(c.prune, ["r"]);
        let (c, acts) = answer(&c, DESTROY_WORKTREE, true, "b");
        assert_eq!(acts.len(), 1);
        assert_eq!(
            (
                acts[0].name.as_str(),
                acts[0].key.as_str(),
                acts[0].input.as_str(),
                acts[0].deadline_ms
            ),
            (PRUNE, "prune:r", "r", 30_000)
        );
        assert_eq!(
            c,
            Carry {
                last_fired: Some(1),
                ..Carry::default()
            }
        );
    }

    #[test_id(t0b5b8i)]
    #[test]
    fn a_refused_removal_closes_its_slot_without_a_prune_and_a_scratch_one_needs_none() {
        let busy = reaping(&["a"], &[("a", "r")]);
        let (c, acts) = answer(&busy, DESTROY_WORKTREE, false, "a");
        assert!((c.phase, acts.len()) == (Phase::Idle, 0));
        let (c, acts) = answer(&reaping(&["s"], &[]), REMOVE_SCRATCH, true, "s");
        assert!((c.phase, acts.len()) == (Phase::Idle, 0));
    }

    #[test_id(te22x4z)]
    #[test]
    fn an_answer_after_the_pass_ended_changes_nothing_and_an_unknown_effect_is_refused() {
        let idle = Carry::default();
        for effect in [PRUNE, DESTROY_WORKTREE, REMOVE_SCRATCH] {
            assert_eq!(answer(&idle, effect, true, "x"), (idle.clone(), vec![]));
        }
        let input = Input::Outcome {
            effect: "stray".into(),
            ok: true,
            body: String::new(),
        };
        assert!(decide(&cfg(), &idle, &input, 0)
            .unwrap_err()
            .contains("not expected"));
    }

    #[test_id(tnkbnsv)]
    #[test]
    fn a_removal_lost_at_restart_is_answered_as_a_failed_one() {
        let busy = reaping(&["a"], &[("a", "r")]);
        let lost = Act {
            name: DESTROY_WORKTREE.into(),
            input: String::new(),
            deadline_ms: 1,
            key: "a:destroy".into(),
            probe: false,
        };
        let (c, acts) = decide(&cfg(), &busy, &Input::Lost(lost), 0).unwrap();
        assert!((c.phase, acts.len()) == (Phase::Idle, 0));
    }

    #[test_id(t65niza)]
    #[test]
    fn the_next_look_is_when_the_youngest_row_less_entry_reaches_the_scratch_age() {
        let s = snap(
            &[("row", "WORKING")],
            vec![
                entry("a", None, false, AGE - 60),
                entry("b", None, false, AGE - 600),
                entry("row", None, false, 0),
                entry(".dot", None, false, 0),
                entry("old", None, false, AGE),
            ],
        );
        assert_eq!(due(&cfg(), &s, 1_000), Some(1_000 + 60_000));
    }

    #[test_id(t33akeh)]
    #[test]
    fn a_held_entry_is_looked_at_again_a_cadence_on_and_a_halted_or_refused_pass_asks_for_nothing()
    {
        let mut held = entry("h", None, false, 0);
        held.held = Some("keep".into());
        let s = snap(&[], vec![held]);
        let at = due(&cfg(), &s, 1_000).unwrap();
        assert!(at > 1_000);
        let mut halted = s.clone();
        halted.halted = true;
        assert_eq!(due(&cfg(), &halted, 1_000), None);
        let mut refused = s;
        refused.rows_ok = false;
        assert_eq!(due(&cfg(), &refused, 1_000), None);
    }

    #[test_id(t4pq14e)]
    #[test]
    fn the_files_it_watches_follow_the_settings_run_directory() {
        let s = crate::tests::pins(&[], &[]);
        assert_eq!(
            files(&s),
            [std::path::Path::new("run-here/worktree").to_path_buf()]
        );
    }
}
