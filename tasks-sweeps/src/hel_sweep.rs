//! `hel.sweep`'s row: its decision is the `hel-sweep` decider's, called on the decider contract;
//! here are the observe that reads git, the pidfiles, the forge and the branches' rows for it, and
//! the runners of the sends, archives, worktree frees, prunes and landing records it asks for.
//!
//! It is woken by what it reads (the store's `lifecycle/`, `planning/`, `readiness/` and
//! `deliveries/`, its files, the land-ref, `spira/*` branch and world-state topics and a
//! `pull_request` delivery), no sooner than [`MIN_GAP_MS`] after its last turn, and by the wake
//! the decider asks for at a pass's budget end. No calendar and no period. A pass walks the
//! repositories one observe at a time; a send leg runs as a transient unit and ends on its
//! `unit.ran`. A deleted branch is recoverable from `refs/archive/*` and the salvage under `run/`.

use std::collections::BTreeMap;

use decider::Decider;
use runtime::event::{EventKind, Registration};
use task_kernel::decide::{Decides, Wiring};

pub use deciders::hel_sweep::*;

/// How long one observe may keep asking git for facts: half its deadline, so the snapshot is
/// built and answered inside it. Branches not reached are judged first on the next observe.
pub const OBSERVE_SLICE: std::time::Duration =
    std::time::Duration::from_millis(OBSERVE_DEADLINE_MS / 2);

/// The decider on its own stream, with the store read it declares made by the scheduler.
pub fn registration(pinned: BTreeMap<String, String>) -> Registration {
    let decide = Decide::default();
    let asks = decide.declares().to_vec();
    let config = Decide::configure(&decider::Values::of(
        pinned.iter().map(|(k, v)| (k.as_str(), v.as_str())),
    ))
    .unwrap_or_else(|e| panic!("{NAME}: {e}"));
    let wiring = Wiring {
        stream: STREAM,
        wake: TICK,
        state: STATE,
        heard: HEARD,
        source: None,
    };
    Registration::new(NAME, Decides::new(decide, config, wiring))
        .with_facts(&asks)
        .with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
}

pub fn boot() -> (&'static str, &'static str, EventKind) {
    (NAME, STREAM, EventKind::new(TICK, ""))
}

const ROW_PARTS: &[runtime::rows::Part] = &[
    runtime::rows::Part::Field("phase"),
    runtime::rows::Part::Field("last_fired"),
    runtime::rows::Part::Field("pass"),
    runtime::rows::Part::Field("tally"),
    runtime::rows::Part::Map {
        name: "jobs",
        drop: &[],
    },
    runtime::rows::Part::Map {
        name: "refused",
        drop: &[],
    },
    runtime::rows::Part::Map {
        name: "cursors",
        drop: &[],
    },
];

/// What the observe reads off the disk: the holder records, the repository map and each worktree directory.
pub fn files(s: &impl task_kernel::Settings) -> Vec<std::path::PathBuf> {
    let mut files = vec![];
    files.extend(
        hel::reap::HOLDER_RECORDS
            .iter()
            .map(|p| s.run_dir().join(p)),
    );
    files.extend(task_kernel::dirs::repo_map_files(s));
    files.extend(task_kernel::dirs::worktree_dirs(s));
    files
}

/// The facts a refusal is later judged against: the base and its commit, the row states, and what
/// a scan resumed after `cursor`, and cut after its `last` branch or not, listed.
fn read_inputs(
    snap: &mut Snapshot,
    root: &std::path::Path,
    base: hel::ports::Base,
    cursor: Option<&str>,
    cut: bool,
    last: Option<&str>,
    rows: Result<Vec<spira_store::lc_state::Row>, String>,
) {
    let sha = land_sha(root, &base.landref);
    snap.inputs_unread = rows.is_err() || sha.is_empty();
    snap.rows = rows
        .unwrap_or_default()
        .into_iter()
        .map(|r| (r.bead_id, r.state))
        .collect();
    snap.base = Base {
        landref: base.landref,
        landrefs: base.landrefs,
        remote: base.remote.unwrap_or_default(),
        sha,
    };
    snap.resumed_after = cursor.unwrap_or_default().to_string();
    snap.cut_at = last.filter(|_| cut).unwrap_or_default().to_string();
}

/// The failure of an observe whose repository's bead read the store did not answer.
pub fn store_failure(repo: &str, store_text: &str) -> String {
    format!("{NAME}: {repo}: the store did not answer the branch read: {store_text}")
}

/// The pinned values the runners read.
pub struct Pinned {
    pub submitted_label: String,
    pub gh: String,
    pub gh_timeout: String,
    pub pace: std::time::Duration,
}

impl Pinned {
    pub fn read(get: &dyn Fn(&str) -> Result<String, String>) -> Result<Pinned, String> {
        Ok(Pinned {
            submitted_label: get("SPIRA_SUBMITTED_LABEL")?,
            gh: get("SPIRA_GH")?,
            gh_timeout: get("SPIRA_GH_TIMEOUT")?,
            pace: std::time::Duration::from_millis(
                get(PACE_KEY)?.trim().parse::<u64>().map_err(|e| {
                    format!("{PACE_KEY} must be a whole number of milliseconds: {e}")
                })?,
            ),
        })
    }
}

/// A registered repository's checkout by name.
fn root_of(real: &hel::real::Real, repo: &str) -> Result<std::path::PathBuf, String> {
    real.repos()
        .into_iter()
        .find(|r| r.name == repo)
        .and_then(|r| r.root)
        .ok_or_else(|| format!("repository {repo:?} has no configured checkout — refusing"))
}

/// The hel world `hel.sweep` reads and acts through: [`crate::hel_reap_stale::world_with`] with the
/// pinned forge program and timeout.
pub fn world(
    run: &std::path::Path,
    release: &str,
    lc: &spira_store::lc_call::LcClient,
    p: &Pinned,
    registry_under: impl FnOnce(&std::path::Path) -> spira_config::repos::Registry,
) -> Result<hel::real::Real, String> {
    Ok(
        crate::hel_reap_stale::world_with(run, release, lc, registry_under)?
            .with_gh(&p.gh, &p.gh_timeout),
    )
}

/// Every input of a repository's observe: git's ([`spira_config::git_refs::repository_key`]), the
/// store's lifecycle, readiness and planning revision, the holder pidfiles, the registry entry, its
/// base and the resume cursor it was handed. `None` when one cannot be told, and the repository is observed.
fn skip_key(
    real: &hel::real::Real,
    r: &hel::ports::Repo,
    root: &std::path::Path,
    base: Option<&hel::ports::Base>,
    label: &str,
    cursor: Option<&str>,
    store_rev: Option<u64>,
) -> Option<String> {
    let git = spira_config::git_refs::repository_key(root)?;
    let holders = hel::reap::holders_stamp(&real.run())?;
    Some(format!(
        "{git}|{}|{holders}|{r:?}|{base:?}|{label}|{:?}|{}",
        store_rev?,
        cursor,
        hel::sweep::forge_epoch()
    ))
}

const SNAPSHOT_QUESTION: &str = "hel.sweep snapshot";

/// The runner of [`OBSERVE`]: the reads of the repository the input names, the first registered
/// one when it names none (`hel::sweep::scan_repo_held`, git and the fetch in-process through hel;
/// the rows over the socket), resumed after the cursor the input hands it, and the names of the
/// repositories after it. `store_rev` is the revision the store's rows last changed at, `None`
/// when it cannot be told.
pub fn observe(
    real: &hel::real::Real,
    lc: &spira_store::lc_call::LcClient,
    refs: &spira_pub::refs::RefBus,
    p: &Pinned,
    input: &str,
    store_rev: Option<u64>,
) -> Result<String, String> {
    let asked: ObserveIn =
        serde_json::from_str(input).map_err(|e| format!("{OBSERVE}: bad input: {e}"))?;
    let json = |s: &Snapshot| serde_json::to_string(s).map_err(|e| e.to_string());
    if real.run().join("world.halted").exists() {
        return json(&Snapshot {
            halted: true,
            ..Snapshot::default()
        });
    }
    let names: Vec<hel::ports::Repo> = real.repos();
    let at = if asked.repo.trim().is_empty() {
        0
    } else {
        names
            .iter()
            .position(|r| r.name == asked.repo.trim())
            .ok_or_else(|| format!("repository {:?} is not registered — refusing", asked.repo))?
    };
    let Some(r) = names.get(at) else {
        return json(&Snapshot {
            unread: true,
            ..Snapshot::default()
        });
    };
    real.forget();
    let cursor = asked.cursors.get(&r.name).map(String::as_str);
    let mut snap = observe_repo(real, lc, refs, p, r, cursor, store_rev)?;
    snap.repos = names.iter().skip(at + 1).map(|r| r.name.clone()).collect();
    json(&snap)
}

/// One repository's snapshot.
fn observe_repo(
    real: &hel::real::Real,
    lc: &spira_store::lc_call::LcClient,
    refs: &spira_pub::refs::RefBus,
    p: &Pinned,
    r: &hel::ports::Repo,
    cursor: Option<&str>,
    store_rev: Option<u64>,
) -> Result<Snapshot, String> {
    use hel::ports::World;
    // A repository the pass cannot read is skipped, as today: its snapshot carries nothing.
    let unread = || Snapshot {
        repo: r.name.clone(),
        unread: true,
        ..Snapshot::default()
    };
    let Some(root) = r.root.as_deref() else {
        return Ok(unread());
    };
    let base = real.base(root);
    // Taken before the reads, so a change that lands during them is read again.
    let take = || {
        skip_key(
            real,
            r,
            root,
            base.as_ref(),
            &p.submitted_label,
            cursor,
            store_rev,
        )
    };
    // A miss reads nothing here and holds nothing.
    let held_at = |key: &Option<String>| {
        key.as_ref().and_then(|k| {
            spira_config::git_refs::held::<Snapshot>(root, SNAPSHOT_QUESTION, k, || {
                Err(String::new())
            })
            .ok()
        })
    };
    let mut key = take();
    if let Some(held) = held_at(&key) {
        return Ok(held);
    }
    // Told from the ref files; where they cannot say, the scan lists and fetches itself.
    let tips = spira_config::git_refs::spira_tips(root);
    if let Some((remote, landref)) = base
        .as_ref()
        .and_then(|b| Some((b.remote.as_deref()?, &b.landref)))
    {
        if tips.as_ref().is_some_and(|t| !t.is_empty()) {
            refs.fetching(&r.name, root, landref, || hel::git::Git(root).fetch(remote));
            key = take();
            if let Some(held) = held_at(&key) {
                return Ok(held);
            }
        }
    }
    let hel::sweep::Scan {
        base,
        branches,
        orphans,
        cut,
        complete,
    } = match hel::sweep::scan_repo_held(
        real,
        root,
        &p.submitted_label,
        tips.is_none(),
        cursor,
        OBSERVE_SLICE,
    ) {
        Ok(scan) => scan,
        Err(hel::sweep::ScanError::Skip(_)) => return Ok(unread()),
        Err(hel::sweep::ScanError::Store(e)) => return Err(store_failure(&r.name, &e)),
    };
    let mut snap = Snapshot {
        repo: r.name.clone(),
        ..Snapshot::default()
    };
    let ids: Vec<String> = branches
        .iter()
        .map(|b| b.id.clone())
        .chain(orphans.iter().map(|o| o.id.clone()))
        .collect();
    let rows = spira_store::lc_state::list_ids_on(lc, &ids).map_err(|e| e.to_string());
    read_inputs(
        &mut snap,
        root,
        base,
        cursor,
        cut,
        branches.last().map(|b| b.br.as_str()),
        rows,
    );
    for b in branches {
        if let Some(why) = &b.held {
            snap.holders.insert(b.id.clone(), why.clone());
        }
        if !b.labels.is_empty() || b.superseded {
            snap.beads.insert(
                b.id.clone(),
                Bead {
                    labels: b.labels.clone(),
                    supersedes: if b.superseded {
                        vec!["supersedes".into()]
                    } else {
                        vec![]
                    },
                },
            );
        }
        snap.branches.push(Branch {
            ahead: b
                .ahead
                .unwrap_or(u64::from(u32::MAX))
                .min(u64::from(u32::MAX)) as u32,
            content_on_base: b.content_on_base,
            merges_clean: b.merges_clean,
            cherry_unapplied: u32::from(b.cherry_unapplied),
            landed_by_subject: b.landed_by_subject,
            has_own_commit: b.has_own_commit,
            only_stacked_base: b.only_stacked_base,
            base_names: if b.base_names {
                vec![b.id.clone()]
            } else {
                vec![]
            },
            worktree: b.worktree.map(|w| w.display().to_string()),
            pr_merged_tip: b.pr_merged_tip,
            pr_failure: b.pr_failure.map(|f| f.to_string()),
            id: b.id,
            br: b.br,
            tip: b.tip,
        });
    }
    for o in orphans {
        if let Some(why) = &o.held {
            snap.holders.insert(o.id.clone(), why.clone());
        }
        snap.orphans.push(Orphan {
            id: o.id,
            path: o.path.display().to_string(),
            br: o.br,
        });
    }
    // Only a whole read of the whole repository, with every question answered, is held.
    if complete && !real.unanswered() && !cut && cursor.is_none() && !snap.inputs_unread {
        if let Some(k) = &key {
            let _ = spira_config::git_refs::held(root, SNAPSHOT_QUESTION, k, || Ok(snap.clone()));
        }
    }
    Ok(snap)
}

/// The runner of [`PR_TIP`]: the merged PR's head for one branch (`gh pr view`, hel's one
/// forge child), for an operator or the simulator; the observe folds the same read in.
pub fn pr_tip(real: &hel::real::Real, input: &str) -> Result<String, String> {
    use hel::ports::World;
    let t: Target = serde_json::from_str(input).map_err(|e| e.to_string())?;
    Ok(real
        .pr_merged_tip(&root_of(real, &t.repo)?, &t.br)
        .unwrap_or_default())
}

/// The runner of [`SEND`]: the witness re-checked, the content-on-base evidence recorded
/// first when asked, then the leg (`hel reap-landed-branch`, the verified deletion) started
/// as a transient unit named for `repo:br:tip`; it ends on that unit's `unit.ran`.
pub fn send(
    real: &hel::real::Real,
    lc: &spira_store::lc_call::LcClient,
    units: Option<&dyn runtime::units::Units>,
    p: &Pinned,
    release: &str,
    input: &str,
) -> Result<String, String> {
    use hel::ports::World;
    let units = units.ok_or("no unit manager configured")?;
    let s: Send = serde_json::from_str(input).map_err(|e| e.to_string())?;
    let root = root_of(real, &s.repo)?;
    if let Some(held) = real.witness(&s.id) {
        return Err(format!(
            "{}: {held} (mid-send) — {}",
            s.id,
            leg_key(&s.repo, &s.br, &s.tip)
        ));
    }
    if s.proof {
        let base = real
            .base(&root)
            .ok_or_else(|| format!("{}: the land ref does not resolve", s.repo))?;
        let sha = hel::git::Git(&root)
            .rev_parse(&base.landref)
            .unwrap_or_default();
        evidence_before_delete(lc, &s.id, &sha)?;
    }
    let started = start_leg(units, release, &real.run(), &root, &s)?;
    real.rest(p.pace);
    Ok(started)
}

/// The leg's unit: `hel` is the release's own binary by absolute path (a transient unit has no
/// `PATH` to find it on), under the environment `hel reap-landed-branch` resolves its world from.
fn start_leg(
    units: &dyn runtime::units::Units,
    release: &str,
    run: &std::path::Path,
    root: &std::path::Path,
    s: &Send,
) -> Result<String, String> {
    use std::os::unix::fs::PermissionsExt;
    let hel = spira_config::release_env::release_root(Some(release))?
        .join("bin")
        .join("hel");
    if !hel
        .metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    {
        return Err(format!(
            "{}: {} is not an executable file — refusing to send",
            s.id,
            hel.display()
        ));
    }
    let home = std::env::var("HOME").map_err(|_| {
        "HOME is not set — hel reads its pinned tool environment from it; there is no fallback"
            .to_string()
    })?;
    let mut env = spira_config::release_env::child_path_env(
        Some(release),
        Some(&home),
        &spira_config::process::cfg("SPIRA_PATH")?,
    )?;
    env.extend([
        ("SPIRA_RUN".to_string(), run.display().to_string()),
        ("HOME".to_string(), home),
    ]);
    if let Ok(spec) = spira_config::process::spec() {
        env.push((spira_config::process::TOML_ENV.to_string(), spec));
    }
    let argv = vec![
        hel.display().to_string(),
        "reap-landed-branch".into(),
        s.id.clone(),
        s.br.clone(),
        root.display().to_string(),
        s.why.clone(),
        s.caller.clone(),
    ];
    let unit = runtime::units::UnitSpec {
        task: NAME.into(),
        key: leg_key(&s.repo, &s.br, &s.tip),
        argv,
        env,
        cwd: Some(root.to_path_buf()),
    };
    runtime::units::effect(
        units,
        runtime::units::UNIT_START,
        &serde_json::to_string(&unit).map_err(|e| e.to_string())?,
    )
}

/// The runner of [`CONTENT_ON_BASE`]: the evidence verb on its own, for one branch.
pub fn content_on_base(
    real: &hel::real::Real,
    lc: &spira_store::lc_call::LcClient,
    input: &str,
) -> Result<String, String> {
    use hel::ports::World;
    let t: Target = serde_json::from_str(input).map_err(|e| e.to_string())?;
    let root = root_of(real, &t.repo)?;
    let base = real
        .base(&root)
        .ok_or_else(|| format!("{}: the land ref does not resolve", t.repo))?;
    let sha = hel::git::Git(&root)
        .rev_parse(&base.landref)
        .unwrap_or_default();
    record_content_on_base(lc, &t.id, &sha).map(|_| String::new())
}

fn record_content_on_base(
    lc: &spira_store::lc_call::LcClient,
    id: &str,
    land_sha: &str,
) -> Result<spira_store::lifecycle_row::LandedRecord, String> {
    spira_store::lifecycle_row::content_on_base_on(lc, id, &format!("merge-tree:{land_sha}"), "hel")
}

/// The branch is what brings the sweep back: deleted while its row holds an ask, the landing is never recorded.
fn evidence_before_delete(
    lc: &spira_store::lc_call::LcClient,
    id: &str,
    land_sha: &str,
) -> Result<(), String> {
    match record_content_on_base(lc, id, land_sha)? {
        spira_store::lifecycle_row::LandedRecord::Nothing { state }
            if !spira_store::lc_state::is_terminal(&state) =>
        {
            Err(format!(
                "{id}: {state} and holding an ask — branch kept until it is lifted"
            ))
        }
        _ => Ok(()),
    }
}

fn record_landed(
    lc: &spira_store::lc_call::LcClient,
    id: &str,
    sha: &str,
) -> Result<String, String> {
    use spira_store::lifecycle_row::{landed_record_on, LandedRecord};
    Ok(match landed_record_on(lc, id, sha, "hel")? {
        LandedRecord::Recorded => "recorded".into(),
        LandedRecord::Nothing { state } => format!("nothing to record ({state})"),
    })
}

/// The runner of [`CLOSE_ON_LAND`]: record the landing of a handed-on bead at the land ref's sha.
pub fn close_on_land(
    real: &hel::real::Real,
    lc: &spira_store::lc_call::LcClient,
    input: &str,
) -> Result<String, String> {
    use hel::ports::World;
    let t: Target = serde_json::from_str(input).map_err(|e| e.to_string())?;
    let root = root_of(real, &t.repo)?;
    let base = real
        .base(&root)
        .ok_or_else(|| format!("{}: the land ref does not resolve", t.repo))?;
    record_landed(lc, &t.id, &land_sha(&root, &base.landref))
}

/// Empty when neither the ref files nor git can say; git is asked only when the files cannot.
fn land_sha(root: &std::path::Path, landref: &str) -> String {
    spira_config::git_refs::sha_of(root, landref)
        .or_else(|| hel::git::Git(root).rev_parse(landref))
        .unwrap_or_default()
}

/// The runner of [`ARCHIVE`]: park the tip at `refs/archive/<br>` and read it back; answers
/// with the job key so the send leg chains.
pub fn archive(real: &hel::real::Real, input: &str) -> Result<String, String> {
    let t: Target = serde_json::from_str(input).map_err(|e| e.to_string())?;
    hel::sweep::archive_tip(&root_of(real, &t.repo)?, &t.br, &t.tip)?;
    Ok(format!("{ARCHIVE}:{}:{}", t.repo, t.id))
}

/// The runner of [`FREE_WORKTREE`] and [`ORPHAN_WORKTREE`]: `reap::destroy_worktree` through
/// the hel world (fence, witnesses, salvage); answers with the job key.
pub fn destroy_worktree(real: &hel::real::Real, kind: &str, input: &str) -> Result<String, String> {
    hel::reap::with_actor(&format!("spira-runtime {kind}"), || {
        destroy_worktree_unnamed(real, kind, input)
    })
}

fn destroy_worktree_unnamed(
    real: &hel::real::Real,
    kind: &str,
    input: &str,
) -> Result<String, String> {
    use hel::ports::World;
    let t: Target = serde_json::from_str(input).map_err(|e| e.to_string())?;
    let root = root_of(real, &t.repo)?;
    if kind == ORPHAN_WORKTREE && hel::git::Git(&root).branch_exists(&t.br) {
        return Err(format!(
            "{}: branch {} exists again — not an orphan",
            t.id, t.br
        ));
    }
    let why = if kind == ORPHAN_WORKTREE {
        format!("orphan: branch {} is gone", t.br)
    } else {
        format!("branch {} kept as superseded; worktree freed", t.id)
    };
    if real.destroy_worktree(&t.id, std::path::Path::new(&t.path), &root, &why) {
        Ok(format!("{kind}:{}:{}", t.repo, t.id))
    } else {
        Err(format!(
            "{}: worktree {} was not removed — see {}",
            t.id,
            t.path,
            real.reaplog_path().display()
        ))
    }
}

/// Whether a `spira/*` branch of the checkout at `root` sorts after the cursor `after`; none
/// does when there is no cursor.
pub fn unwalked(root: &std::path::Path, after: &str) -> bool {
    !after.is_empty()
        && hel::git::Git(root)
            .spira_branches()
            .iter()
            .any(|b| b.as_str() > after)
}

/// The runner of [`PRUNE`]: `git worktree prune` on one repository, answering whether a branch
/// sorts after the cursor it was handed.
pub fn prune(real: &hel::real::Real, input: &str) -> Result<String, String> {
    hel::reap::with_actor(&format!("spira-runtime {PRUNE}"), || {
        prune_unnamed(real, input)
    })
}

fn prune_unnamed(real: &hel::real::Real, input: &str) -> Result<String, String> {
    use hel::ports::World;
    let t: Target = serde_json::from_str(input).map_err(|e| e.to_string())?;
    let root = root_of(real, &t.repo)?;
    real.prune(&root);
    serde_json::to_string(&Pruned {
        unwalked: unwalked(&root, &t.after),
        repo: t.repo,
        after: t.after,
    })
    .map_err(|e| e.to_string())
}

/// The hel world `hel.sweep` acts through: the hel world with the pinned forge program.
pub fn sweep_world(e: &impl crate::Host) -> Result<hel::real::Real, String> {
    world(
        e.run_dir(),
        &crate::pinned("SPIRA_RELEASE")?,
        &crate::lc(e),
        &Pinned::read(&crate::pinned)?,
        |home| e.held_registry(e.run_dir(), home),
    )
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
        boot,
        cadence_ms: |_| MIN_GAP_MS,
        files,
        units: |_| vec![],
        forge: &[runtime::ForgeKind::PullRequest],
        topics: &[
            task_kernel::topics::LAND_REF_TOPICS,
            task_kernel::topics::SPIRA_BRANCH_TOPICS,
            spira_pub::topics::WORLD_STATE,
        ],
        period: None,
        effects: EFFECTS,
        runners: &[
            (CONTENT_ON_BASE, |e, _, s| {
                content_on_base(&sweep_world(e)?, &crate::lc(e), &s.input)
            }),
            (CLOSE_ON_LAND, |e, _, s| {
                close_on_land(&sweep_world(e)?, &crate::lc(e), &s.input)
            }),
        ],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: |s| registration(task_kernel::shape::pin(s, NAME, KEYS)),
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    ("hel.sweep.archive", runtime::pools::EffectClass::Git),
    (
        "hel.sweep.close_on_land",
        runtime::pools::EffectClass::Store,
    ),
    (
        "hel.sweep.content_on_base",
        runtime::pools::EffectClass::Store,
    ),
    ("hel.sweep.free_worktree", runtime::pools::EffectClass::Git),
    ("hel.sweep.observe", runtime::pools::EffectClass::Store),
    (
        "hel.sweep.orphan_worktree",
        runtime::pools::EffectClass::Git,
    ),
    ("hel.sweep.pr_tip", runtime::pools::EffectClass::Forge),
    ("hel.sweep.prune", runtime::pools::EffectClass::Git),
    ("hel.sweep.send", runtime::pools::EffectClass::Git),
];
