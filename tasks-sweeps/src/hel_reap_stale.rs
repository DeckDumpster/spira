//! # hel.reap_stale — contract
//!
//! Family C of the scheduler consolidation, ported. The sections below are the contract page `wiki/projects/spira/designs/tasks/hel-reap-stale.md`.
//!
//! ## Tick
//!
//! - **Cadence:** 1 h (`OnUnitActiveSec=1h`, `AccuracySec=5min`), and the first tick is 10 min
//!   after boot (`OnBootSec=10min`). No calendar, and no `Persistent`.
//! - **Single-flight.** Each removal is its own effect. One pass today can run up to
//!   `TimeoutStartSec=1800`, which no single effect may do.
//!
//! ## Observe
//!
//! `hel.reap_stale.observe` (class `git`, deadline 120 s). The snapshot covers every registered
//! repository:
//! `{halted, repos:[{name, root, landrefs, worktrees:[{id, path, branch, holder, bead_state, merged_into, idle_secs}]}]}`.
//! - `halted` comes from `run/world.halted` and replaces `ExecStartPre=world guard`
//!   (`spira_world::halt_stamp_in`; in-process precedent `spira-runtime/src/world.rs:524`).
//! - `repos` is the repository registry `spira_config::repos::Registry`, read in-process
//!   (`hel/src/real.rs:58-67`). `Real::new` still forks the lib.sh context seam first
//!   (`real.rs:47`, `hel/src/seam.rs:62-66`), only for `reaplog` and `gh_timeout`, which this pass
//!   never uses. **The task drops it.**
//! - `worktrees` is `git worktree list` per root (`hel/src/git.rs:137`), filtered to
//!   `run/worktree/<id>`. Dot-names are skipped (`stale.rs:97-102`).
//! - `holder` is a live dwarf lease, `run/hold-<id>.pid`, or a `run/hold-<id>.unit` whose cgroup
//!   directory exists, for the id, or `.spira-keep` in the tree (`hel::stale::holder`); `/proc` is
//!   never walked. A rowless tree with none of these is refused at `destroy_worktree`, not removed.
//! - `bead_state` today is **bd's** `status` from `bdjson list` through the seam (`stale.rs:109-110`,
//!   `real.rs:199`), overridden by `spira-lc state` when that reads LANDED or DROPPED
//!   (`stale.rs:111`, `hel/src/reap.rs:163-171`). This re-derives state from raw bd.
//!   **Law-a-watcher-asks-the-component-that-decides puts the lifecycle row in charge:** the task
//!   reads `LcClient` `list` (S7) and maps a terminal row to finished. bd `closed` is not
//!   consulted. That is a behaviour change, and T5 must show it (a bd-closed bead with a live row
//!   is no longer reaped on that ground).
//! - `merged_into` is the first landref, in order, whose merged branches hold the tree's branch.
//!   Git is asked only for an **undecided** tree (on a branch, no holder, a state that is not finished, idle
//!   for at least `MERGED_GRACE_SECS`), because decide reads it for no other: one
//!   `for-each-ref --merged` per landref (`Git::branches_merged_into`) per repository that has an
//!   undecided tree. Every other tree carries null. The landrefs are
//!   resolved only for such a repository; otherwise `landrefs` is empty.
//! - `idle_secs` is the newest mtime of the tree directory and of the admin dir's `HEAD` and
//!   `index` (`stale.rs:52-66`). It costs no git, and with `bead_state` it is read before
//!   `merged_into`, to decide whether git is asked at all.
//!
//! ## Decide
//!
//! The decision is `hel::stale::decide(bead_state, merged_into, idle, idle_secs)` (`stale.rs:34-49`).
//! It is already pure. The rules, in order:
//! 1. A state of `closed`, `LANDED` or `DROPPED` means BeadFinished.
//! 2. A merged branch that has been idle for at least 1 h (`MERGED_GRACE_SECS`, `stale.rs:17`)
//!    means BranchMerged.
//! 3. Idle for at least the window means Idle.
//! 4. Otherwise keep.
//!
//! The window is 48 h (`DEFAULT_IDLE_SECS`, `stale.rs:12`). For a tree with no bead it is the
//! smaller of that and 4 h (`UNBEADED_IDLE_SECS`, `stale.rs:14`, `stale.rs:115`). A holder always
//! keeps the tree (`stale.rs:104-107`).
//! - **Carry:** none. The task is stateless, and no `state` event is ever emitted.
//! - **Fixtures:** the tests in `stale.rs:143-172`, plus one fixture per verdict that carries a
//!   live pid.
//!
//! ## Act
//!
//! | Effect | Class | Deadline | Idempotency key | Refuses |
//! |---|---|---|---|---|
//! | `hel.reap_stale.destroy_worktree` | git | 120 s | `id:path` | It goes through `reap::destroy_worktree` (`reap.rs:331`). It refuses a path outside `run/worktree` (`reap.rs:342-346`) and a live holder or a WORKING row (`reap.rs:178-196`; the claim probe forks `spira-lc show` today, `real.rs:325-330`). A salvage failure also refuses (`reap.rs:362-364`; tar at `reap.rs:260`) |
//! | `hel.reap_stale.prune` | git | 30 s | `repo:pass` | Nothing. One per repository per non-dry pass (`stale.rs:136-138`, `reap.rs:282`) |
//!
//! ## Silence
//!
//! An idle tick, where every worktree is kept or the world is halted, issues the probe and
//! nothing more. Its git reads (`worktree list`, the merged reads) are held until a ref or a
//! worktree registration moves, so a pass with neither moved starts no git. The summary line `reap-stale: N removed, K kept, F failed` (`hel/src/main.rs:195`)
//! becomes wide-event fields, not a journal line.
//!
//! **Gap:** today `prune` runs every pass, even when nothing was removed (`stale.rs:136-138`).
//! The task issues `prune` only when a removal succeeded, which keeps the idle tick silent. T5
//! records the difference.
//!
//! ## Replaces
//!
//! - `spira-worktree-reaper-prod.{service,timer}`, together with `ExecStartPre=world guard`.
//! - Children removed: the `bash -s hel.seam.sh` context seam and the beads seam (lib.sh and
//!   `bdjson`), `spira-lc list` (prefetch, `real.rs:205`), `spira-lc state` per worktree
//!   (`reap.rs:164`) and `spira-lc show` (the witness). The children that stay are `git` and
//!   `tar`.
//! - Pinned keys: `SPIRA_RUN` (`real.rs:346`), `SPIRA_REAPLOG` (`real.rs:336`), `SPIRA_HOME` and
//!   `SPIRA_RELEASE` (`main.rs:187`), and `SPIRA_METRICS_ENDPOINT`. One new key,
//!   `hel.reap_stale.idle_hours`, defaults to 48. Today the idle window is fixed at 48 h, because
//!   the unit passes no `--idle-hours` (`main.rs:177-183`).
//! - **Catalogue note:** the catalogue lists only `git worktree` as a child. The code also forks
//!   lib.sh and bd through the seam, `spira-lc list`, `spira-lc state` and `spira-lc show`, and
//!   `tar`.
//!
//! ## Reverse
//!
//! A release rollback restores the unit and its timer. Alternatively, use `Observe` mode. Removed
//! trees are recoverable from the salvage patch and tar in `run/` (`reap.rs:198`).
//!

use runtime::event::EventKindTag;
use serde::{Deserialize, Serialize};

use task_kernel::kit::{Act, Cadence, Cfg, Decision, Input, Spec};

pub const NAME: &str = "hel.reap_stale";
pub const STREAM: &str = "task.hel.reap_stale";
pub const TICK: EventKindTag = "hel.reap_stale.tick";
pub const STATE: EventKindTag = "hel.reap_stale.state";

pub const OBSERVE: &str = "hel.reap_stale.observe";
pub const DESTROY_WORKTREE: &str = "hel.reap_stale.destroy_worktree";
pub const PRUNE: &str = "hel.reap_stale.prune";
pub const EFFECTS: &[&str] = &[OBSERVE, DESTROY_WORKTREE, PRUNE];

/// `MERGED_GRACE_SECS` and `UNBEADED_IDLE_SECS` (`stale.rs`).
pub const MERGED_GRACE_SECS: u64 = 3_600;
pub const UNBEADED_IDLE_SECS: u64 = 4 * 3_600;

pub const CADENCE_KEY: &str = "SPIRA_RUNTIME_HEL_REAP_STALE_SECS";
/// The idle window (48 h today, fixed); a new key.
pub const IDLE_HOURS_KEY: &str = "SPIRA_RUNTIME_HEL_REAP_STALE_IDLE_HOURS";
pub const KEYS: &[&str] = &[
    CADENCE_KEY,
    IDLE_HOURS_KEY,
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
    calendar: false,
    effects: EFFECTS,
    keys: KEYS,
    probe_input_key: None,
    jitter_key: None,
};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Worktree {
    pub id: String,
    pub path: String,
    pub branch: String,
    pub holder: Option<String>,
    /// The lifecycle row's state (`LcClient list`), not bd's status.
    pub bead_state: Option<String>,
    pub merged_into: Option<String>,
    pub idle_secs: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Repo {
    pub name: String,
    pub root: String,
    pub landrefs: Vec<String>,
    pub worktrees: Vec<Worktree>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Snapshot {
    pub halted: bool,
    pub repos: Vec<Repo>,
}

/// The pass machine (T3).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    #[default]
    Idle,
    Observing,
    Reaping,
    Halted,
}

/// `state × event → state`. A tick while `reaping` is refused, naming `reaping`.
pub const TRANSITIONS: &[(Phase, &str, Phase)] = &[
    (Phase::Idle, "tick", Phase::Observing),
    (Phase::Observing, "observed:work", Phase::Reaping),
    (Phase::Observing, "observed:idle", Phase::Idle),
    (Phase::Observing, "halted", Phase::Halted),
    (Phase::Halted, "tick", Phase::Observing),
    (Phase::Reaping, "outcome", Phase::Reaping),
    (Phase::Reaping, "done", Phase::Idle),
];

/// None: the task is stateless between passes; `phase` is in-pass only.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub phase: Phase,
}

pub struct HelReapStale {
    pub cadence: Cadence,
    pub cfg: Cfg,
}

fn phase_name(p: Phase) -> &'static str {
    match p {
        Phase::Idle => "idle",
        Phase::Observing => "observing",
        Phase::Reaping => "reaping",
        Phase::Halted => "halted",
    }
}

/// The `destroy_worktree` effect's input.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Destroy {
    pub id: String,
    pub path: String,
    pub root: String,
    pub why: String,
}

/// A lifecycle state as `hel::stale::decide` reads it: every terminal row is finished.
fn finished_as(state: &str) -> &str {
    match state {
        "SUPERSEDED" | "DONE" => "DROPPED",
        s => s,
    }
}

fn idle_secs(cfg: &Cfg) -> Result<u64, String> {
    let raw = cfg
        .get(IDLE_HOURS_KEY)
        .ok_or_else(|| format!("{IDLE_HOURS_KEY} is read but not declared"))?;
    raw.trim()
        .parse::<u64>()
        .ok()
        .filter(|h| *h > 0)
        .map(|h| h * 3_600)
        .ok_or_else(|| {
            format!("{IDLE_HOURS_KEY} must be a positive whole number of hours, got {raw:?}")
        })
}

/// `hel::stale::decide` per worktree.
pub fn decide(cfg: &Cfg, carry: &Carry, input: &Input<Snapshot>, now_ms: u64) -> Decision<Carry> {
    match input {
        Input::Fire if carry.phase == Phase::Reaping => Err(format!(
            "{NAME}: a tick in state reaping: the pass in flight has not ended"
        )),
        Input::Fire => Ok((
            Carry {
                phase: Phase::Observing,
            },
            vec![],
        )),
        // A pass whose outcomes never all came back ends here: the next tick decides afresh.
        Input::Observed(_) if carry.phase == Phase::Reaping => Ok((Carry::default(), vec![])),
        Input::Observed(s) if s.halted => Ok((
            Carry {
                phase: Phase::Halted,
            },
            vec![],
        )),
        Input::Observed(s) => {
            let window = idle_secs(cfg)?;
            let mut acts = vec![];
            for r in &s.repos {
                for t in &r.worktrees {
                    let state = t.bead_state.as_deref().map(finished_as);
                    let Some(why) = hel::stale::reason(&hel::stale::verdict(
                        state,
                        t.merged_into.as_deref(),
                        t.idle_secs,
                        t.holder.is_some(),
                        window,
                    )) else {
                        continue;
                    };
                    let d = Destroy {
                        id: t.id.clone(),
                        path: t.path.clone(),
                        root: r.root.clone(),
                        why: format!("reaper: {why}"),
                    };
                    acts.push(Act {
                        name: DESTROY_WORKTREE.into(),
                        key: format!("{}:{}", t.id, t.path),
                        input: serde_json::to_string(&d).map_err(|e| e.to_string())?,
                        deadline_ms: 120_000,
                        probe: false,
                    });
                }
            }
            Ok((
                Carry {
                    phase: if acts.is_empty() {
                        Phase::Idle
                    } else {
                        Phase::Reaping
                    },
                },
                acts,
            ))
        }
        // Prune only after a removal succeeded (today it runs every pass).
        Input::Outcome {
            effect,
            ok: true,
            body,
        } if effect == DESTROY_WORKTREE => Ok((
            carry.clone(),
            vec![Act {
                name: PRUNE.into(),
                key: format!("prune:{body}"),
                input: body.clone(),
                deadline_ms: 30_000,
                probe: false,
            }],
        )),
        Input::Outcome {
            effect, ok: false, ..
        } if effect == DESTROY_WORKTREE => Ok((carry.clone(), vec![])),
        Input::Outcome { effect, .. } if effect == PRUNE => Ok((Carry::default(), vec![])),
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

/// [`world_with`] over a registry read afresh from the process's environment.
pub fn world(
    run: &std::path::Path,
    release: &str,
    lc: &spira_store::lc_call::LcClient,
) -> Result<hel::real::Real, String> {
    world_with(run, release, lc, |home| {
        spira_config::repos::Registry::from_env(std::env::vars().collect(), home)
    })
}

/// The hel world for this run, its store calls over `lc`, its registry of repositories as the host builds it under the release's home.
pub fn world_with(
    run: &std::path::Path,
    release: &str,
    lc: &spira_store::lc_call::LcClient,
    registry_under: impl FnOnce(&std::path::Path) -> spira_config::repos::Registry,
) -> Result<hel::real::Real, String> {
    let home = hel::locate_home(None, Some(release))
        .ok_or("SPIRA_RELEASE does not resolve to a release — refusing")?;
    let registry = registry_under(&home);
    Ok(hel::real::Real::minimal(home, run.to_path_buf(), None)
        .with_registry(registry)
        .with_reaplog(hel::real::reaplog_path_in(run))
        .with_lc(lc.clone()))
}

/// What the observe reads off the disk: each repository's worktree directory and the repository map.
pub fn files(s: &impl task_kernel::Settings) -> Vec<std::path::PathBuf> {
    let mut files = vec![];
    files.extend(task_kernel::dirs::worktree_dirs(s));
    files.extend(task_kernel::dirs::repo_map_files(s));
    files
}

/// The earliest moment a tree the pass kept becomes removable: the end of its idle window, or the merged grace
/// at which its merge can first be judged; a tree a holder holds is looked at again a cadence on.
pub fn due(cfg: &Cfg, snap: &Snapshot, now_ms: u64) -> Option<u64> {
    let window = idle_secs(cfg).ok()?;
    if snap.halted {
        return None;
    }
    let mut due = None::<u64>;
    let mut at =
        |secs: u64| due = Some(due.map_or(now_ms + secs * 1000, |d| d.min(now_ms + secs * 1000)));
    for t in snap.repos.iter().flat_map(|r| r.worktrees.iter()) {
        if t.holder.is_some() {
            if let Some(gap) = task_kernel::kit::first_cadence_ms(cfg, &SPEC) {
                at(gap / 1000);
            }
            continue;
        }
        if t.bead_state
            .as_deref()
            .map(finished_as)
            .is_some_and(|s| matches!(s, "closed" | "LANDED" | "DROPPED"))
        {
            continue;
        }
        let window = if t.bead_state.is_none() {
            window.min(UNBEADED_IDLE_SECS)
        } else {
            window
        };
        if t.idle_secs < window {
            at(window - t.idle_secs);
        }
        // A merge is first judged once the tree has idled the grace.
        if !t.branch.is_empty() && t.idle_secs < MERGED_GRACE_SECS {
            at(MERGED_GRACE_SECS - t.idle_secs);
        }
    }
    due
}

/// The runner of [`OBSERVE`]: `hel::stale::scan` in-process, with each tree's lifecycle row
/// (the held projection's rows) as its state, and the world's halt stamp. Git is asked whether
/// a branch is merged only for an undecided tree, with one merged read per land ref.
pub fn observe(
    real: &hel::real::Real,
    lc: &spira_store::lc_call::LcClient,
) -> Result<String, String> {
    let run = real.run();
    if run.join("world.halted").exists() {
        return serde_json::to_string(&Snapshot {
            halted: true,
            repos: vec![],
        })
        .map_err(|e| e.to_string());
    }
    let live = store_view::call_held(lc, &["list", "--live"])?;
    if live.code != 0 {
        return Err(format!("spira-lc list --live exited {}", live.code));
    }
    let mut rows = spira_store::lc_state::index(spira_store::lc_state::parse_rows(&live.out)?);
    let unread = std::cell::Cell::new(None::<String>);
    let memo = std::cell::RefCell::new(&mut rows);
    let asked = std::cell::RefCell::new(std::collections::HashSet::<String>::new());
    let state_of = |id: &str| {
        if !memo.borrow().contains_key(id) && asked.borrow_mut().insert(id.to_string()) {
            match store_view::rows_by_ids(lc, &[id.to_string()]) {
                Ok(found) => memo
                    .borrow_mut()
                    .extend(spira_store::lc_state::index(found)),
                Err(e) => unread.set(Some(e)),
            }
        }
        memo.borrow().get(id).map(|r| r.state.clone())
    };
    let scanned = hel::stale::scan(real, &real.repos(), &state_of);
    if let Some(e) = unread.take() {
        return Err(format!("lifecycle state unreadable: {e}"));
    }
    let repos = scanned
        .into_iter()
        .map(|r| Repo {
            name: r.name,
            root: r.root.display().to_string(),
            landrefs: r.landrefs,
            worktrees: r
                .trees
                .into_iter()
                .map(|t| Worktree {
                    id: t.id,
                    path: t.path.display().to_string(),
                    branch: t.branch.unwrap_or_default(),
                    holder: t.holder,
                    bead_state: t.state,
                    merged_into: t.merged_into,
                    idle_secs: t.idle_secs,
                })
                .collect(),
        })
        .collect();
    serde_json::to_string(&Snapshot {
        halted: false,
        repos,
    })
    .map_err(|e| e.to_string())
}

/// The runner of [`DESTROY_WORKTREE`]: `reap::destroy_worktree` through the hel world (the
/// path fence, the holder witnesses and the salvage apply); answers with the id.
pub fn destroy(real: &hel::real::Real, input: &str) -> Result<String, String> {
    hel::reap::with_actor(&format!("spira-runtime {DESTROY_WORKTREE}"), || {
        destroy_unnamed(real, input)
    })
}

pub(super) fn destroy_unnamed(real: &hel::real::Real, input: &str) -> Result<String, String> {
    use hel::ports::World;
    let d: Destroy = serde_json::from_str(input).map_err(|e| e.to_string())?;
    if real.destroy_worktree(
        &d.id,
        std::path::Path::new(&d.path),
        std::path::Path::new(&d.root),
        &d.why,
    ) {
        Ok(d.id)
    } else {
        Err(format!(
            "{} not removed, see {}",
            d.id,
            real.reaplog_path().display()
        ))
    }
}

/// The runner of [`PRUNE`]: `git worktree prune` on every registered repository.
pub fn prune(real: &hel::real::Real) -> Result<String, String> {
    hel::reap::with_actor(&format!("spira-runtime {PRUNE}"), || prune_unnamed(real))
}

fn prune_unnamed(real: &hel::real::Real) -> Result<String, String> {
    use hel::ports::World;
    let roots: Vec<std::path::PathBuf> = real.repos().into_iter().filter_map(|r| r.root).collect();
    for root in &roots {
        real.prune(root);
    }
    Ok(format!("pruned {} repositor(ies)", roots.len()))
}

const ROW_PARTS: &[runtime::rows::Part] = &[runtime::rows::Part::Field("phase")];

task_kernel::hosted!(
    HelReapStale,
    catch_up = task_kernel::kit::no_catch_up,
    extra = {
        fn due_after(cfg: &Cfg, _carry: &Carry, snapshot: &Snapshot, now_ms: u64) -> Option<u64> {
            due(cfg, snapshot, now_ms)
        }
    }
);

/// The hel world the hel tasks act through: this run, the pinned release, the store's socket.
pub fn hel_world(e: &impl crate::Host) -> Result<hel::real::Real, String> {
    let lc = crate::lc(e);
    world_with(e.run_dir(), &crate::pinned("SPIRA_RELEASE")?, &lc, |home| {
        e.held_registry(e.run_dir(), home)
    })
}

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
        boot: HelReapStale::boot,
        cadence_ms: task_kernel::kit::cadence_ms::<HelReapStale, S>,
        files,
        units: |_| vec![],
        forge: &[],
        topics: &[
            task_kernel::topics::LAND_REF_TOPICS,
            spira_pub::topics::WORLD_STATE,
        ],
        period: None,
        effects: EFFECTS,
        runners: &[
            (OBSERVE, |e, _, _| observe(&hel_world(e)?, &crate::lc(e))),
            (DESTROY_WORKTREE, |e, _, s| {
                destroy(&hel_world(e)?, &s.input)
            }),
            (PRUNE, |e, _, _| prune(&hel_world(e)?)),
        ],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: task_kernel::kit::build::<HelReapStale, S>,
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    (
        "hel.reap_stale.destroy_worktree",
        runtime::pools::EffectClass::Git,
    ),
    ("hel.reap_stale.observe", runtime::pools::EffectClass::Store),
    ("hel.reap_stale.prune", runtime::pools::EffectClass::Git),
];

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> Cfg {
        [
            (CADENCE_KEY, "600"),
            (IDLE_HOURS_KEY, "10"),
            ("SPIRA_RUN", "r"),
            ("SPIRA_REAPLOG", "l"),
            ("SPIRA_RELEASE", "x"),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
    }

    fn tree(id: &str, state: Option<&str>, idle_secs: u64) -> Worktree {
        Worktree {
            id: id.into(),
            path: format!("w/{id}"),
            branch: format!("b/{id}"),
            bead_state: state.map(String::from),
            idle_secs,
            ..Worktree::default()
        }
    }

    fn snap(trees: Vec<Worktree>) -> Snapshot {
        Snapshot {
            halted: false,
            repos: vec![Repo {
                name: "r".into(),
                root: "root".into(),
                landrefs: vec![],
                worktrees: trees,
            }],
        }
    }

    fn observed(carry: Phase, s: Snapshot) -> (Carry, Vec<Act>) {
        decide(&cfg(), &Carry { phase: carry }, &Input::Observed(s), 5).unwrap()
    }

    fn outcome(carry: Phase, effect: &str, ok: bool, body: &str) -> Decision<Carry> {
        let input = Input::Outcome {
            effect: effect.into(),
            ok,
            body: body.into(),
        };
        decide(&cfg(), &Carry { phase: carry }, &input, 5)
    }

    #[test_id(to6y4yj)]
    #[test]
    fn a_tick_starts_observing_and_one_in_a_reaping_pass_is_refused() {
        let (c, acts) = decide(&cfg(), &Carry::default(), &Input::Fire, 0).unwrap();
        assert_eq!(c.phase, Phase::Observing);
        assert!(acts.is_empty());
        let e = decide(
            &cfg(),
            &Carry {
                phase: Phase::Reaping,
            },
            &Input::Fire,
            0,
        )
        .unwrap_err();
        assert!(e.contains("reaping"), "{e}");
    }

    #[test_id(tw61y9t)]
    #[test]
    fn a_finished_idle_or_merged_tree_is_destroyed_and_a_fresh_or_held_one_is_kept() {
        let mut merged = tree("m", Some("WORKING"), 3_600);
        merged.merged_into = Some("main".into());
        let mut held = tree("h", Some("DONE"), 999_999);
        held.holder = Some("1".into());
        let (c, acts) = observed(
            Phase::Observing,
            snap(vec![
                tree("done", Some("DONE"), 0),
                tree("idle", Some("WORKING"), 10 * 3_600),
                tree("fresh", Some("WORKING"), 3_599),
                merged,
                held,
            ]),
        );
        let keys: Vec<_> = acts.iter().map(|a| a.key.as_str()).collect();
        assert_eq!(keys, ["done:w/done", "idle:w/idle", "m:w/m"]);
        assert!(acts.iter().all(|a| a.name == DESTROY_WORKTREE && !a.probe));
        let d: Destroy = serde_json::from_str(&acts[0].input).unwrap();
        assert_eq!(
            (d.root.as_str(), d.why.as_str()),
            ("root", "reaper: bead is DROPPED")
        );
        assert_eq!(c.phase, Phase::Reaping);
    }

    #[test_id(tzswzcd)]
    #[test]
    fn a_tree_with_no_bead_idles_out_at_the_shorter_window() {
        let (_, acts) = observed(
            Phase::Observing,
            snap(vec![tree("loose", None, UNBEADED_IDLE_SECS)]),
        );
        assert_eq!(acts.len(), 1);
        let (_, kept) = observed(
            Phase::Observing,
            snap(vec![tree("beaded", Some("WORKING"), UNBEADED_IDLE_SECS)]),
        );
        assert!(kept.is_empty());
    }

    #[test_id(tqx360z)]
    #[test]
    fn a_pass_with_nothing_to_remove_returns_to_idle_and_a_halted_world_halts() {
        let (c, acts) = observed(Phase::Observing, snap(vec![tree("a", Some("WORKING"), 1)]));
        assert_eq!((c.phase, acts.len()), (Phase::Idle, 0));
        let halted = Snapshot {
            halted: true,
            repos: vec![],
        };
        let (c, acts) = observed(Phase::Observing, halted);
        assert_eq!((c.phase, acts.len()), (Phase::Halted, 0));
    }

    #[test_id(t69jlqz)]
    #[test]
    fn an_observe_arriving_in_a_reaping_pass_ends_that_pass_and_acts_on_nothing() {
        let (c, acts) = observed(Phase::Reaping, snap(vec![tree("d", Some("DONE"), 0)]));
        assert_eq!((c.phase, acts.len()), (Phase::Idle, 0));
    }

    #[test_id(ttisbow)]
    #[test]
    fn an_idle_window_that_is_not_a_positive_number_of_hours_refuses_the_observe() {
        for bad in ["0", "x", ""] {
            let mut c = cfg();
            c.insert(IDLE_HOURS_KEY.into(), bad.into());
            let e = decide(&c, &Carry::default(), &Input::Observed(snap(vec![])), 0).unwrap_err();
            assert!(e.contains("positive whole number"), "{bad}: {e}");
        }
    }

    #[test_id(tn0xsnn)]
    #[test]
    fn a_removed_tree_asks_for_a_prune_and_a_refused_one_asks_for_nothing() {
        let reaping = Phase::Reaping;
        let (c, acts) = outcome(reaping, DESTROY_WORKTREE, true, "id1").unwrap();
        assert_eq!(c.phase, reaping);
        assert_eq!(acts.len(), 1);
        assert_eq!(
            (acts[0].name.as_str(), acts[0].key.as_str()),
            (PRUNE, "prune:id1")
        );
        let (c, acts) = outcome(reaping, DESTROY_WORKTREE, false, "no").unwrap();
        assert_eq!((c.phase, acts.len()), (reaping, 0));
    }

    #[test_id(tmfl69d)]
    #[test]
    fn the_prune_outcome_ends_the_pass_and_a_stray_outcome_is_refused() {
        let (c, acts) = outcome(Phase::Reaping, PRUNE, true, "").unwrap();
        assert_eq!((c.phase, acts.len()), (Phase::Idle, 0));
        let e = outcome(Phase::Idle, "other", true, "").unwrap_err();
        assert!(e.contains("not expected"), "{e}");
    }

    #[test_id(tejc5rs)]
    #[test]
    fn a_lost_removal_is_a_failed_one_and_a_unit_is_never_expected() {
        let lost = Act {
            name: DESTROY_WORKTREE.into(),
            input: String::new(),
            deadline_ms: 1,
            key: "k".into(),
            probe: false,
        };
        let (c, acts) = decide(
            &cfg(),
            &Carry {
                phase: Phase::Reaping,
            },
            &Input::Lost(lost),
            0,
        )
        .unwrap();
        assert_eq!((c.phase, acts.len()), (Phase::Reaping, 0));
    }

    #[test_id(tqpz8zc)]
    #[test]
    fn the_next_look_is_when_the_soonest_kept_tree_becomes_removable() {
        let now = 1_000;
        let s = snap(vec![
            tree("a", Some("WORKING"), 3_000),
            tree("b", Some("WORKING"), 10 * 3_600 - 100),
        ]);
        assert_eq!(due(&cfg(), &s, now), Some(now + 100_000));
        let s = snap(vec![tree("a", Some("WORKING"), 3_000)]);
        assert_eq!(due(&cfg(), &s, now), Some(now + 600_000));
    }

    #[test_id(tuko92n)]
    #[test]
    fn a_held_tree_is_looked_at_again_a_cadence_on_and_a_finished_or_halted_one_never() {
        let mut held = tree("h", Some("WORKING"), 0);
        held.holder = Some("1".into());
        assert_eq!(due(&cfg(), &snap(vec![held]), 7), Some(7 + 600_000));
        assert_eq!(
            due(&cfg(), &snap(vec![tree("d", Some("DONE"), 0)]), 7),
            None
        );
        let mut halted = snap(vec![tree("a", Some("WORKING"), 0)]);
        halted.halted = true;
        assert_eq!(due(&cfg(), &halted, 7), None);
    }

    #[test_id(tmz50pw)]
    #[test]
    fn the_cadence_is_read_from_the_settings_it_is_handed_and_a_key_they_lack_refuses_the_build() {
        let row = Row::<crate::tests::Pins, crate::tests::Nowhere>::TASK;
        let keys = row.keys.concat();
        let s = crate::tests::pins(&keys, &[(CADENCE_KEY, "4242")]);
        assert_eq!((row.cadence_ms)(&s), 4_242_000);
        let mut lacking = crate::tests::pins(&keys, &[]);
        lacking.0.remove(CADENCE_KEY);
        assert!(std::panic::catch_unwind(|| (row.build)(&lacking)).is_err());
    }

    #[test_id(tcc6z0s)]
    #[test]
    fn an_idle_tick_asks_for_the_observe_and_nothing_else_and_journals_nothing() {
        let idle = serde_json::to_string(&Snapshot::default()).unwrap();
        task_kernel::kit::testing::t2_silent::<HelReapStale>(
            &[(CADENCE_KEY, "3600"), (IDLE_HOURS_KEY, "48")],
            &idle,
        );
    }
}
