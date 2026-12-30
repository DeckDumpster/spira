//! The impure half: git, testenv-batch, the forge and the bead store. Every function here
//! either shells out to a subprocess or touches the filesystem; nothing in `core` does either,
//! so every decision the batcher makes is a fixture `core`'s replay tests can drive without a
//! container, git or the wall clock.
//!
//! Where an operation already has a tested, correct shell implementation (a bead
//! reopen, the priority sort), this seam shells out to lib.sh rather than re-deriving the
//! same bd/event-log side effects a second time in Rust.

use lifecycle::reason::{GateRedReason, ReturnedReason};
use spira_config::round_ended::{HOST_WAIT, HOST_WAIT_SINCE};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::pace::{CutError, CutKind};
use batcher::core::{Member, MergeResult};
use batcher::pathattr::{Fault, ResolutionPaths};
use batcher_pure::cut::drop_stacked_on_barred;
pub use batcher_pure::cut::{
    mark_bars_tip, Cause, HeldEject, LeftOut, MergeConflict, BATCHER_ACTOR, EJECT_HELD,
};
use batcher_pure::landing::{self, LandProgress};
use lifecycle::bead::{certifies_nothing, BeadState};
use spira_config::red_tip_record::batch_red_at;
use spira_config::results_retention::RoundsScope;
use spira_config::round_ended::ROUND_UNJUDGED;
use spira_config::round_reads;
use spira_config::scratch_tree;

/// Where a repo's landed branch goes — `repo_land`'s `queue`/`queue.forge` alias normalizes
/// to `Forge`; `queue.local` is `Local`. Carried on `Repo` so a caller never has to re-derive
/// it from the base ref's own spelling.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Land {
    Forge,
    Local,
}

#[derive(Clone, Debug)]
pub struct Repo {
    pub name: String,
    pub path: PathBuf,
    pub base: String,
    pub forge: PathBuf,
    pub land: Land,
}

/// What the round VM hypervisor can hold, in MiB; a zero host or VM size is an unknown one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hypervisor {
    pub host_mib: u64,
    pub round_vm_mib: u64,
    pub runner_mib: u64,
}

impl Hypervisor {
    /// A staged round starts only beside the certifying round and one CI runner, so both VMs
    /// and the runner must fit; an unknown size never fits.
    pub fn fits_a_staged_round(&self) -> bool {
        self.host_mib > 0
            && self.round_vm_mib > 0
            && self
                .round_vm_mib
                .saturating_mul(2)
                .saturating_add(self.runner_mib)
                <= self.host_mib
    }
}

#[derive(Clone, Debug)]
pub struct Env {
    /// The lifecycle rows one repo step reads: fetched once by `lc_rows`, dropped by `lc_forget`.
    pub lc_rows: std::sync::Arc<std::sync::Mutex<Option<Vec<serde_json::Value>>>>,
    /// The same rows as the scheduler listed them for this observe; read before any other source.
    pub lc_handed: std::sync::Arc<std::sync::Mutex<Option<Vec<serde_json::Value>>>>,
    /// The store reads the decider handed an observe as facts: while it is set, those reads are answered from it, never from the store.
    pub handed: std::sync::Arc<std::sync::Mutex<Option<std::sync::Arc<crate::handed::Handed>>>>,
    pub home: PathBuf,
    pub run: PathBuf,
    pub queue_dir: PathBuf,
    /// `SPIRA_FORGE` — the forge seam `find_repo` hands to `Repo.forge` (bare name on the
    /// launcher's PATH, sp-gypjk; resolved once, here, not re-read per repo).
    pub forge: PathBuf,
    pub tsd_bin: Option<PathBuf>,
    pub round_vm: PathBuf,
    /// The `queue` program (by name on the launcher's PATH; a unit test hands in a stub): the `round` verbs.
    pub queue_bin: PathBuf,
    /// The `rebase-stale` program (by name on the launcher's PATH).
    pub rebase_stale_bin: PathBuf,
    /// The `testenv` program (by name on the launcher's PATH): a forge repo's own declared tiers, run locally.
    pub testenv_bin: PathBuf,
    /// The `gate` program, which runs one fence of a subset tree (`gate fence-run`).
    pub gate_bin: PathBuf,
    /// The release's `test-registry` program (None when it ships none; clearing is then said, not fatal): a landing clears the rows that name its members.
    pub test_registry_bin: Option<PathBuf>,
    /// The round's slot budget for concurrent attribution (DESIGN.md §4.2):
    /// SPIRA_BATCHER_ROUND_SLOTS, else maxpar + 4.
    pub round_slots: Option<u32>,
    pub hypervisor: Hypervisor,
    /// How often the attribution loop polls the corpus and its reruns.
    pub poll: std::time::Duration,
    /// The Concierge's own proven parallelism (round.sh: SPIRA_BATCH_MAXPAR=16) — set
    /// explicitly on every corpus invocation rather than left for testenv-batch.sh's own
    /// hardware formula, which a bare guest may resolve far below what CI proved green under.
    pub maxpar: u32,
    /// Wall-clock bound on one `round-vm run` (round.sh: `timeout 3600`). cut()/stack_round()
    /// hold the round lock for the duration, so an unbounded run holds it unbounded too;
    /// enforced with `timeout` so a hang cannot outlive this call.
    pub wall_secs: u64,
    /// Seconds an attribution leg's polling wait may see no progress before it gives up.
    pub stall_secs: u64,
    pub git_name: String,
    pub git_email: String,
    pub lc_bin: Option<PathBuf>,
    pub lc_timeout: u64,
    /// `${SPIRA_VERDICTS:-$SPIRA_RUN/verdicts}` — where the round's tree certificate goes
    /// (gate::cert, queue/DESIGN.md §8 D12), resolved exactly as the gate resolves it.
    pub verdicts: PathBuf,
    /// How many times `round_eject` tries while another queue operation holds the repo's lock.
    pub land_lock_attempts: u32,
    pub land_lock_wait: Duration,
    /// The one deadline `round_land` gives `queue` to wait for the repo's lock; it is kept inside
    /// the throughput watcher's passed grace.
    pub land_lock_deadline: Duration,
    /// Seconds an open round may go undriven before the rounds loop re-drives it.
    pub orphan_redrive_after: u64,
    pub pause_lift_after: u64,
    pub round_slack: u64,
    /// The Concierge's cut-pause file; a landing clears it unless it starts with `hold:`. `None` is off.
    pub land_unpause: Option<PathBuf>,
    /// The broker a condition is raised on.
    pub bus: spira_pub::report::Bus,
    /// `SPIRA_RESULTS_KEEP_DAYS` / `SPIRA_RESULTS_PRUNE_MAX` / `SPIRA_ROUNDS_KEEP`: how a write of results prunes its folder.
    pub results_retention: spira_config::results_retention::Retention,
    /// The running release's `commit` and `repo` (its MANIFEST); an unreadable release is an `Err`, never a default.
    pub commit: Result<String, String>,
    pub repo: Result<String, String>,
    /// The Home repository's name, and `SPIRA_HOME_REPO_SHIPS_RELEASE`: whether a landing of it makes the running release.
    pub home_repo: String,
    pub home_ships_release: Result<bool, String>,
}

fn now() -> u64 {
    spira_config::vtime::now_epoch()
}

fn run(cmd: &mut impl crate::gitport::Argv, what: &str) -> Result<String, String> {
    let o = crate::gitport::output(cmd).map_err(|e| format!("{what}: {e}"))?;
    if !o.status.success() {
        let err = said_why(&String::from_utf8_lossy(&o.stderr));
        return Err(format!(
            "{what} exited {}{}",
            o.status.code().unwrap_or(-1),
            if err.is_empty() {
                String::new()
            } else {
                format!(": {err}")
            }
        ));
    }
    Ok(String::from_utf8_lossy(&o.stdout).to_string())
}

/// The last stderr line, after git's `Unable to create '<path>'` line: git puts the lock it
/// could not take first and ends on advice that does not name it.
fn said_why(stderr: &str) -> String {
    let last = stderr.lines().last().unwrap_or("").trim();
    match stderr.lines().find(|l| l.contains("Unable to create '")) {
        Some(lock) if lock.trim() != last => format!("{} / {last}", lock.trim()),
        _ => last.to_string(),
    }
}

fn run_status(cmd: &mut impl crate::gitport::Argv) -> bool {
    crate::gitport::status(cmd)
        .map(|s| s.success())
        .unwrap_or(false)
}

/// The repo registry (`spira_config::repos::Registry::from_env`, sp-k6lku "wave 4.13"),
/// resolved once, in-process — no `bash -c '. lib.sh; ...'` subprocess at all now: the
/// three separate `repo_land`/`repo_root`/`spira_landref` bash subprocesses `find_repo`
/// used to shell out to, one per lookup, are gone, and so is the one-shot snapshot
/// subprocess that replaced them, since `from_env` resolves
/// `SPIRA_HOME_REPO`/`SPIRA_REPO`/`SPIRA_REPO_DERIVED`/`SPIRA_REPO_MAP` the same way
/// conf.sh does when this (bare, unit-launched) process's own environment lacks them
/// (sp-z3eyk).
pub fn registry(env: &Env) -> spira_config::repos::Registry {
    registry_of(&env.home)
}

pub fn registry_of(home: &Path) -> spira_config::repos::Registry {
    spira_config::repos::Registry::from_env(std::env::vars().collect(), home)
}

// ---------------------------------------------------------------------------------------
// lib.sh dispatch — reuse the tested shell functions for bd mutations rather than
// re-deriving their side effects (release_claim, the requeue event, the TSD dual-write).
// ---------------------------------------------------------------------------------------

pub fn lib_call<I, S>(env: &Env, func: &str, args: I) -> Result<String, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    // FORK-EDGE: needs Rust homes for the lib.sh functions called here (land_subject; bead_reopen: release_claim, the requeue event, the TSD dual-write)
    let mut cmd = Command::new("bash");
    cmd.arg("-c")
        .arg(r#". "$1" && shift && "$0" "$@""#)
        .arg(func)
        .arg(env.home.join("lib.sh"))
        .args(args);
    // law-a-binary-resolves-the-config-it-reads (sp-kgzql): this binary's own release's
    // bin/+spira/ on the CHILD's PATH, never only inherited.
    cmd.envs(spira_config::release_env::child_path_env_for_process()?);
    run(&mut cmd, &format!("lib.sh {func}"))
}

/// The queue's own merge subject for `id` — "spira: land <id>", or with " — <title>"
/// appended when the bead has one (land_subject(), lib.sh). Falls back to the untitled form
/// if lib.sh cannot be reached, so a merge is never blocked on this.
fn land_subject(env: &Env, id: &str) -> String {
    lib_call(env, "land_subject", [id]).unwrap_or_else(|_| format!("spira: land {id}"))
}

pub fn bead_reopen(env: &Env, id: &str, cause: &str, note: &str) {
    let _ = lib_call(env, "bead_reopen", [id, cause, note]);
}

// spira-lc: the lifecycle machine, the only source of bead and delivery state here.
// `lc_probe` refuses the cut if the machine is unreachable; the cut/stack calls after it stay
// best-effort and additive (a CAS refusal is reported on stderr and leaves batch_id/version
// unset, never blocking the PR).

pub fn lcq(env: &Env, args: &[&str]) -> Result<String, String> {
    let bin = env
        .lc_bin
        .as_ref()
        .ok_or_else(|| "no spira-lc program".to_string())?;
    let client = match crate::gitport::fake_lc(bin) {
        Some(fake) => fake,
        None => spira_store::lc_call::LcClient::for_bin(&bin.to_string_lossy())?,
    }
    .within(std::time::Duration::from_secs(env.lc_timeout));
    lc_answer(client.call(args))
}

/// Raises the condition saying `repo`'s forge batcher cannot open its batch, with `why`; clears
/// it when `why` is `None`.
pub fn lc_batcher_condition(env: &Env, repo: &str, why: Option<&str>) -> Result<(), String> {
    use spira_config::batcher_condition::{KIND, OWNER};
    let args = match why {
        Some(why) => vec![
            "condition",
            "set",
            repo,
            "--owner",
            OWNER,
            "--type",
            KIND,
            "--reason",
            "OpenFailed",
            "--message",
            why,
        ],
        None => vec![
            "condition",
            "clear",
            repo,
            "--owner",
            OWNER,
            "--reason",
            "Opened",
        ],
    };
    lcq(env, &args).map(|_| ())
}

/// Sets the round's progress record to what `merge` makes of the one stored now, so the keys a
/// pass wrote stay beside the ones `merge` adds.
pub fn batch_progress_merge(
    env: &Env,
    batch: &str,
    merge: impl FnOnce(serde_json::Value) -> serde_json::Value,
) -> Result<(), String> {
    let bin = env
        .lc_bin
        .as_ref()
        .ok_or_else(|| "no spira-lc program".to_string())?;
    let client = spira_store::lc_call::LcClient::for_bin(&bin.to_string_lossy())?
        .within(std::time::Duration::from_secs(env.lc_timeout));
    batch_progress_merge_via(&client, batch, merge)
}

fn batch_progress_merge_via(
    client: &spira_store::lc_call::LcClient,
    batch: &str,
    merge: impl FnOnce(serde_json::Value) -> serde_json::Value,
) -> Result<(), String> {
    let shown: serde_json::Value =
        serde_json::from_str(&lc_answer(client.call(&["show-batch", batch]))?)
            .map_err(|e| format!("show-batch {batch}: {e}"))?;
    let body = merge(
        shown
            .get("progress")
            .cloned()
            .unwrap_or(serde_json::Value::Null),
    );
    lc_answer(client.call_stdin(&["batch-progress", batch], &body.to_string())).map(|_| ())
}

/// [`lcq`] for a read the process's store views hold (content, `show-batch`, `list --batches`):
/// answered from them when the process keeps the store's watch, else asked of the store.
pub fn lcq_held(env: &Env, args: &[&str]) -> Result<String, String> {
    match store_view::shared() {
        Some(views) => lc_answer(views.answer(args).map(|r| r.value)),
        None => lcq(env, args),
    }
}

/// `spira-lc show <id>`, from the held lifecycle rows when the process keeps the store's watch: a
/// row carries the `state` and `stack` that `show` does.
fn show_bead(env: &Env, id: &str) -> Result<String, String> {
    match store_view::shared().and_then(|views| views.show(id)) {
        Some(shown) => Ok(shown
            .map_err(|e| format!("could not say: {e}"))?
            .value
            .to_string()),
        None => lcq(env, &["show", id]),
    }
}

/// An answer as the `spira-lc` child's was read: its stdout when it applied; otherwise its exit
/// and the last line it said.
fn lc_answer(
    r: Result<spira_store::lc_call::Reply, spira_store::lc_call::LcError>,
) -> Result<String, String> {
    let r = r.map_err(|e| format!("spira-lc: {e}"))?;
    if r.code != 0 {
        let said = if r.err.trim().is_empty() {
            &r.out
        } else {
            &r.err
        };
        let last = said.lines().last().unwrap_or("").trim();
        return Err(format!(
            "spira-lc exited {}{}",
            r.code,
            if last.is_empty() {
                String::new()
            } else {
                format!(": {last}")
            }
        ));
    }
    Ok(r.out)
}

/// The SUBMITTED and CERTIFIED lifecycle rows, from one `spira-lc list --state` per repo step: the
/// pool and the sifted tips are filters of it. A row outside those states is read by id through
/// `lc_rows_of`, never by listing the store.
pub fn lc_rows(env: &Env) -> Result<Vec<serde_json::Value>, String> {
    if let Some(rows) = env
        .lc_handed
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
    {
        return Ok(rows.clone());
    }
    if let Some(views) = store_view::shared() {
        let q = store_view::RowQuery {
            states: &["SUBMITTED", "CERTIFIED"],
            ..Default::default()
        };
        if let Some(rows) = views.rows(&q) {
            return rows
                .map(|r| r.value)
                .map_err(|e| format!("could not say: {e}"));
        }
    }
    let mut held = env.lc_rows.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(rows) = held.as_ref() {
        return Ok(rows.clone());
    }
    let rows: Vec<serde_json::Value> =
        serde_json::from_str(&lcq(env, &["list", "--state", "SUBMITTED,CERTIFIED"])?)
            .map_err(|e| format!("spira-lc list: unparsed reply: {e}"))?;
    *held = Some(rows.clone());
    Ok(rows)
}

/// The facts handed to the observe now running, if one is.
pub fn handed(env: &Env) -> Option<std::sync::Arc<crate::handed::Handed>> {
    env.handed.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

pub fn lc_rows_of(env: &Env, ids: &[String]) -> Result<Vec<serde_json::Value>, String> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    if let Some(handed) = handed(env) {
        let pool = env
            .lc_handed
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .unwrap_or_default();
        let wanted = |r: &&serde_json::Value| {
            r.get("bead_id")
                .and_then(|i| i.as_str())
                .is_some_and(|i| ids.iter().any(|w| w == i))
        };
        let mut rows: Vec<serde_json::Value> = pool.iter().filter(wanted).cloned().collect();
        let rest: Vec<String> = ids
            .iter()
            .filter(|i| !rows.iter().any(|r| r["bead_id"] == **i))
            .cloned()
            .collect();
        rows.extend(handed.rows_of(&rest)?);
        rows.sort_by(|a, b| a["bead_id"].as_str().cmp(&b["bead_id"].as_str()));
        return Ok(rows);
    }
    if let Some(views) = store_view::shared() {
        let q = store_view::RowQuery {
            ids: Some(ids),
            ..Default::default()
        };
        if let Some(rows) = views.rows_held(&q) {
            return rows
                .map(|r| r.value)
                .map_err(|e| format!("could not say: {e}"));
        }
    }
    serde_json::from_str(&lcq(env, &["list", "--ids", &ids.join(",")])?)
        .map_err(|e| format!("spira-lc list --ids: unparsed reply: {e}"))
}

pub fn lc_forget(env: &Env) {
    *env.lc_rows.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

fn in_pool_states(r: &serde_json::Value) -> bool {
    matches!(
        r.get("state").and_then(|s| s.as_str()),
        Some("CERTIFIED" | "SUBMITTED")
    )
}

/// Is the machine there to answer? `spira-lc list`, parsed — the same
/// probe the queue crate makes.
pub fn lc_probe(env: &Env) -> Result<(), String> {
    lc_rows(env).map(|_| ())
}

/// A lifecycle row's `stack` column, as an object or the text of one.
fn stack_of(row: &serde_json::Value) -> BTreeMap<String, String> {
    let stack = match row.get("stack") {
        Some(serde_json::Value::String(s)) => {
            serde_json::from_str::<serde_json::Value>(s).unwrap_or(serde_json::Value::Null)
        }
        Some(other) => other.clone(),
        None => return BTreeMap::new(),
    };
    stack
        .as_object()
        .map(|o| {
            o.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                .collect()
        })
        .unwrap_or_default()
}

/// `id`'s stack (design stacked-dependents-2026-09-28 §1: `{prereq_bead_id: certified_tip}`)
/// off the lifecycle machine's own bead row — `spira-lc show`. A row with no `stack` column
/// (a bead the machine has never seen) is unstacked; a failed read or an unparseable reply is
/// also read as unstacked — never a hard error a round must refuse over, since `lc_probe`
/// already proved the machine reachable — but is said loudly on stderr.
fn read_stack(env: &Env, id: &str) -> BTreeMap<String, String> {
    let row = if handed(env).is_some() {
        match lc_rows_of(env, &[id.to_string()]) {
            Ok(rows) => rows.into_iter().next(),
            Err(e) => {
                eprintln!(
                    "batcher: LIFECYCLE: spira-lc list --ids {id} failed (read as unstacked): {e}"
                );
                return BTreeMap::new();
            }
        }
    } else {
        let out = match show_bead(env, id) {
            Ok(o) => o,
            Err(e) => {
                eprintln!("batcher: LIFECYCLE: spira-lc show {id} failed (read as unstacked): {e}");
                return BTreeMap::new();
            }
        };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&out) else {
            eprintln!("batcher: LIFECYCLE: spira-lc show {id}: unparsed reply (read as unstacked)");
            return BTreeMap::new();
        };
        v.get("bead").cloned()
    };
    let entries = row.as_ref().map(stack_of).unwrap_or_default();
    let ids: Vec<String> = entries.keys().cloned().collect();
    let finished = finished_blockers(env, &ids);
    entries
        .into_iter()
        .filter(|(k, _)| !finished.contains(k))
        .collect()
}

/// Of `ids`, those finished by the claim rule (`spira_config::edges::blocker_finished`): by their
/// lifecycle row, or with none by their content. A failed read leaves the ids live.
fn finished_blockers(env: &Env, ids: &[String]) -> std::collections::BTreeSet<String> {
    let mut finished = std::collections::BTreeSet::new();
    let Ok(rows) = lc_rows_of(env, ids) else {
        return finished;
    };
    let mut states: BTreeMap<&str, Option<lifecycle::bead::BeadState>> = BTreeMap::new();
    for r in &rows {
        let Some(id) = r.get("bead_id").and_then(|x| x.as_str()) else {
            continue;
        };
        let state = r
            .get("state")
            .and_then(|x| x.as_str())
            .and_then(lifecycle::bead::BeadState::from_str);
        states.insert(id, state);
        if spira_config::edges::blocker_finished(state, None) {
            finished.insert(id.to_string());
        }
    }
    let rowless: Vec<String> = ids
        .iter()
        .filter(|i| !states.contains_key(i.as_str()))
        .cloned()
        .collect();
    if let Ok(serde_json::Value::Array(items)) = bd_show(env, &rowless) {
        for it in &items {
            let Some(id) = it.get("id").and_then(|x| x.as_str()) else {
                continue;
            };
            let text = |k: &str| it.get(k).and_then(|x| x.as_str());
            if spira_config::edges::blocker_finished(
                None,
                Some((text("issue_type"), text("status"))),
            ) {
                finished.insert(id.to_string());
            }
        }
    }
    finished
}

// ---------------------------------------------------------------------------------------
// The round pool: the lifecycle machine's unheld SUBMITTED and CERTIFIED beads, narrowed to this repo, with
// title/priority from the bead store and express from the lifecycle row.
// ---------------------------------------------------------------------------------------

fn holds_empty(r: &serde_json::Value) -> bool {
    match r.get("holds") {
        None | Some(serde_json::Value::Null) => true,
        Some(serde_json::Value::Array(a)) => a.is_empty(),
        Some(serde_json::Value::String(t)) => serde_json::from_str::<Vec<serde_json::Value>>(t)
            .map(|a| a.is_empty())
            .unwrap_or(false),
        Some(_) => false,
    }
}

/// A pool row: id, tip, certified-at epoch, express, unlanded blockers, and whether it is provisional (SUBMITTED).
type PoolRow = (String, String, u64, bool, Vec<String>, bool);

fn left_out_dir(run: &Path, repo: &str) -> PathBuf {
    run.join("batcher-left-out").join(repo)
}

/// First sight of each (id, cause, tip) yields its line; `note` leaves it on the bead, and the
/// record is written only once that succeeds, so a failed note is tried again on the next cut.
pub(crate) fn announce_with(
    run: &Path,
    repo: &str,
    left: &[LeftOut],
    note: &mut dyn FnMut(&str, &str) -> Result<(), String>,
) -> Vec<String> {
    let dir = left_out_dir(run, repo);
    let mut lines = Vec::new();
    for l in left {
        let record = format!("{} {}\n", l.key(), l.tip);
        if fs::read_to_string(dir.join(&l.id)).ok().as_deref() == Some(record.as_str()) {
            continue;
        }
        let line = l.line(repo);
        lines.push(line.clone());
        match note(&l.id, &line) {
            Ok(()) => {
                let _ = fs::create_dir_all(&dir);
                if let Err(e) = fs::write(dir.join(&l.id), record) {
                    eprintln!("batcher {repo}: left-out record of {} unwritable ({e}); it will be noted again", l.id);
                }
            }
            Err(e) => eprintln!("batcher {repo}: {} not noted: {e}", l.id),
        }
    }
    if let Ok(entries) = fs::read_dir(&dir) {
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if !left.iter().any(|l| l.id == name) {
                let _ = fs::remove_file(e.path());
            }
        }
    }
    lines
}

/// Every bead one cut leaves out: the pool's own causes, then each prerequisite refusal, an id
/// once. `tips` holds the tip of each member that reached the refusals.
pub fn cut_left_out(
    mut left: Vec<LeftOut>,
    tips: &BTreeMap<String, String>,
    refusals: &[batcher::core::BlockedRefusal],
) -> Vec<LeftOut> {
    for r in refusals {
        if left.iter().any(|l| l.id == r.id) {
            continue;
        }
        let tip = tips.get(&r.id).cloned().unwrap_or_else(|| "none".into());
        left.push(LeftOut {
            id: r.id.clone(),
            tip,
            cause: Cause::Blocked {
                dep: r.blocker.clone(),
            },
        });
    }
    left
}

/// Notes conflicts an assemble found: records no cut prunes, and no condition moves.
pub fn announce_conflicts(env: &Env, repo: &Repo, left: &[LeftOut]) -> usize {
    let mut failed = 0;
    for l in left {
        let line = l.line(&repo.name);
        eprintln!("{line}");
        if let Err(e) = bead_note(env, &l.id, &line) {
            eprintln!("batcher {}: {} not noted: {e}", repo.name, l.id);
            failed += 1;
        }
    }
    failed
}

pub fn announce_left_out(env: &Env, repo: &Repo, left: &[LeftOut]) -> usize {
    let mut failed = settle_conditions(env, repo, left);
    let lines = announce_with(&env.run, &repo.name, left, &mut |id, text| {
        bead_note(env, id, text).inspect_err(|_| failed += 1)
    });
    for l in lines {
        eprintln!("{l}");
    }
    failed
}

fn moved_tips(pool: &[PoolRow], branches: &BTreeMap<String, String>) -> Vec<LeftOut> {
    pool.iter()
        .filter(|(id, tip, ..)| !tip_current(tip, id, branches))
        .map(|(id, tip, ..)| LeftOut {
            id: id.clone(),
            tip: tip.clone(),
            cause: Cause::TipMoved {
                branch_tip: branches
                    .get(id)
                    .cloned()
                    .unwrap_or_else(|| "no branch".into()),
            },
        })
        .collect()
}

fn hold_kinds(r: &serde_json::Value) -> Vec<String> {
    let arr = match r.get("holds") {
        Some(serde_json::Value::Array(a)) => a.clone(),
        Some(serde_json::Value::String(t)) => serde_json::from_str(t).unwrap_or_default(),
        _ => Vec::new(),
    };
    let mut kinds: Vec<String> = arr
        .iter()
        .filter_map(|k| k.as_str().map(str::to_string))
        .collect();
    if kinds.is_empty() {
        kinds.push("unknown".into());
    }
    kinds
}

fn round_red_at_tip(r: &serde_json::Value) -> Option<String> {
    let tip = r.get("round_red_tip").and_then(|t| t.as_str())?;
    (r.get("tip").and_then(|t| t.as_str()) == Some(tip)).then(|| {
        r.get("round_red_cause")
            .and_then(|c| c.as_str())
            .unwrap_or("a round")
            .to_string()
    })
}

/// Every id the repo's queue still holds, SUBMITTED or CERTIFIED, held or not.
pub fn waiting_ids(env: &Env, repo: &Repo) -> Result<std::collections::BTreeSet<String>, String> {
    let rows = lc_rows(env)?;
    Ok(rows
        .iter()
        .filter(|r| {
            r.get("repo")
                .and_then(|v| v.as_str())
                .is_none_or(|n| n == repo.name)
        })
        .filter(|r| in_pool_states(r))
        .filter_map(|r| Some(r.get("bead_id")?.as_str()?.to_string()))
        .collect())
}

fn read_pool(env: &Env, repo: &Repo) -> Result<(Vec<PoolRow>, Vec<LeftOut>), String> {
    Ok(pool_rows(&lc_rows(env)?, &repo.name, repo.land))
}

fn pool_rows(rows: &[serde_json::Value], repo: &str, land: Land) -> (Vec<PoolRow>, Vec<LeftOut>) {
    let mut left = Vec::new();
    let mut pool: Vec<PoolRow> = rows
        .iter()
        .filter(|r| {
            r.get("repo")
                .and_then(|v| v.as_str())
                .is_none_or(|name| name == repo)
        })
        .filter(|r| in_pool_states(r))
        .filter_map(|r| {
            let id = r.get("bead_id")?.as_str()?.to_string();
            let tip = r
                .get("tip")
                .and_then(|t| t.as_str())
                .unwrap_or("none")
                .to_string();
            if !holds_empty(r) {
                left.push(LeftOut {
                    id,
                    tip,
                    cause: Cause::Held(hold_kinds(r)),
                });
                return None;
            }
            if r.get("ejected_red_tip").and_then(|t| t.as_str()) == Some(tip.as_str()) {
                left.push(LeftOut {
                    id,
                    tip,
                    cause: Cause::EjectedRed,
                });
                return None;
            }
            if let Some(cause) = round_red_at_tip(r) {
                left.push(LeftOut {
                    id,
                    tip,
                    cause: Cause::RoundRed { cause },
                });
                return None;
            }
            let epoch = [r.get("since"), r.get("updated_at")]
                .into_iter()
                .flatten()
                .find_map(|v| match v {
                    serde_json::Value::Number(n) => n.as_u64(),
                    serde_json::Value::String(t) => t.parse().ok(),
                    _ => None,
                })
                .unwrap_or(0);
            let express = match r.get("express") {
                Some(serde_json::Value::Bool(b)) => *b,
                Some(serde_json::Value::Number(n)) => n.as_u64() == Some(1),
                Some(serde_json::Value::String(t)) => matches!(t.as_str(), "1" | "true"),
                _ => false,
            };
            let blocked_by = r
                .get("blocked_by")
                .and_then(|b| b.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            let provisional = r.get("state").and_then(|s| s.as_str()) == Some("SUBMITTED");
            let reason = r.get("reason").and_then(|s| s.as_str());
            // A forge cut is refused whole for one member the queue would not admit.
            if provisional
                && land == Land::Forge
                && !certifies_nothing(BeadState::Submitted, reason)
            {
                left.push(LeftOut {
                    id,
                    tip,
                    cause: Cause::Uncertified,
                });
                return None;
            }
            Some((id, tip, epoch, express, blocked_by, provisional))
        })
        .collect();
    pool.sort();
    pool.dedup_by(|a, b| a.0 == b.0);
    (pool, left)
}

/// Leaves out each provisional row that changes a path its repository's gate owns: such a
/// change enters a cut only once its own gate certified it. An owned set or a diff that cannot
/// be read holds the row out too: a control that cannot check refuses.
fn gate_own_apply(
    pool: Vec<PoolRow>,
    owned: Result<Vec<String>, String>,
    changed: &mut dyn FnMut(&PoolRow) -> Result<Vec<String>, String>,
) -> (Vec<PoolRow>, Vec<LeftOut>) {
    let unjudged = |r: PoolRow, why: String| LeftOut {
        id: r.0,
        tip: r.1,
        cause: Cause::GateUnjudged { paths: vec![why] },
    };
    let owned = match owned {
        Ok(o) if o.is_empty() => return (pool, Vec::new()),
        Ok(o) => o,
        Err(why) => {
            let (provisional, certified): (Vec<_>, Vec<_>) = pool.into_iter().partition(|r| r.5);
            return (
                certified,
                provisional
                    .into_iter()
                    .map(|r| unjudged(r, why.clone()))
                    .collect(),
            );
        }
    };
    let (mut kept, mut left) = (Vec::new(), Vec::new());
    for r in pool {
        if !r.5 {
            kept.push(r);
            continue;
        }
        match changed(&r) {
            Ok(paths) => match gate::def::touched(&owned, &paths) {
                hit if hit.is_empty() => kept.push(r),
                hit => left.push(LeftOut {
                    id: r.0,
                    tip: r.1,
                    cause: Cause::GateUnjudged { paths: hit },
                }),
            },
            Err(e) => left.push(unjudged(
                r,
                format!("its changed paths could not be read: {e}"),
            )),
        }
    }
    (kept, left)
}

/// Leaves out each member whose tip changes a test and whose review does not stand clean. A
/// member the review sent back, or that it gave no verdict on, is returned to its builder; one
/// whose review has not begun has it started. `look` is the admission of one row.
fn review_apply(
    pool: Vec<PoolRow>,
    look: &mut dyn FnMut(&PoolRow) -> gate::test_review::admit::Admission,
    act: &mut dyn FnMut(&PoolRow, &gate::test_review::admit::Admission),
) -> (Vec<PoolRow>, Vec<LeftOut>) {
    use gate::test_review::admit::Admission;
    let (mut kept, mut left) = (Vec::new(), Vec::new());
    for r in pool {
        let a = look(&r);
        let why = match &a {
            Admission::Admit => {
                kept.push(r);
                continue;
            }
            Admission::Wait(w) => w.clone(),
            Admission::Begin => "its test review has not begun".to_string(),
            Admission::Return(text) => format!("returned to its builder: {}", text.trim()),
        };
        act(&r, &a);
        left.push(LeftOut {
            id: r.0,
            tip: r.1,
            cause: Cause::TestReview { why },
        });
    }
    (kept, left)
}

fn review_check(env: &Env, repo: &Repo, pool: Vec<PoolRow>) -> (Vec<PoolRow>, Vec<LeftOut>) {
    use gate::test_review::{admit, ARMED_KEY};
    let armed = spira_config::process::cfg_bool(ARMED_KEY).unwrap_or(false);
    let reg =
        spira_config::repos::Registry::from_env_checkout(std::env::vars().collect(), &env.home);
    if !armed || reg.home_repo() != repo.name {
        return (pool, Vec::new());
    }
    let Ok((root, landing)) = gate::test_review::located(&env.home) else {
        return held_unread(pool);
    };
    let git = gate::test_review::git::Git::new(&root);
    review_apply(
        pool,
        &mut |r| {
            admit::admission(&admit::Ask {
                run: &env.run,
                git: &git,
                landing: &landing,
                bead: &r.0,
                tip: &r.1,
                armed,
                refuting: spira_config::test_review_ledger::refutation(&env.run, &r.0)
                    .is_some_and(|f| f.tip == r.1),
                now: gate::test_review::now_secs(),
                fx: &gate::test_review::session::Real,
            })
        },
        &mut |r, a| match a {
            admit::Admission::Begin => begin_review(env, &repo.name, &r.0, &r.1),
            admit::Admission::Return(text) => {
                if let Err(e) = lc_withdraw_carrier(env, &r.0, &r.1, text) {
                    eprintln!("batcher: {}: not returned for its test review: {e}", r.0);
                }
            }
            _ => {}
        },
    )
}

fn held_unread(pool: Vec<PoolRow>) -> (Vec<PoolRow>, Vec<LeftOut>) {
    review_apply(
        pool,
        &mut |_| {
            gate::test_review::admit::Admission::Wait(
                "the landing ref its review is read against could not be found".into(),
            )
        },
        &mut |_, _| {},
    )
}

fn begin_review(env: &Env, repo: &str, id: &str, tip: &str) {
    let spawned = Command::new(&env.gate_bin)
        .args(["test-review-run", repo, id, tip])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    match spawned {
        Ok(mut child) => drop(std::thread::spawn(move || child.wait())),
        Err(e) => eprintln!("batcher: {id}: its test review did not start: {e}"),
    }
}

/// `gate.steps` at the landing ref: None when the ref has none, Err when git cannot say.
fn gate_def_at(repo: &Repo, rev: &str) -> Result<Option<String>, String> {
    let listed = run(
        Command::new("git").arg("-C").arg(&repo.path).args([
            "ls-tree",
            "--name-only",
            rev,
            gate::def::PATH,
        ]),
        "git ls-tree gate definition",
    )?;
    if listed.trim().is_empty() {
        return Ok(None);
    }
    file_at(repo, rev, gate::def::PATH)
        .map(Some)
        .ok_or_else(|| format!("{} on {rev} could not be read", gate::def::PATH))
}

fn gate_own_check(repo: &Repo, pool: Vec<PoolRow>) -> Result<(Vec<PoolRow>, Vec<LeftOut>), String> {
    if !pool.iter().any(|r| r.5) {
        return Ok((pool, Vec::new()));
    }
    let base_sha = resolve_base_sha(repo)?;
    let owned = gate::def::owned(
        spira_config::gate_owned::read(&repo.name),
        gate_def_at(repo, &base_sha),
    );
    Ok(gate_own_apply(pool, owned, &mut |r| {
        changed_paths_checked(repo, &base_sha, &r.1)
    }))
}

/// Beads that carry their commits into whatever stacks on them yet may not be batched
/// themselves: held, or ejected or batch-red at their current tip, or stacked on one that is.
fn barred_ids(
    env: &Env,
    repo: &Repo,
    stacked_on: &[String],
) -> Result<std::collections::BTreeSet<String>, String> {
    let mut rows = lc_rows(env)?;
    let mut seen = std::collections::BTreeSet::new();
    let mut level: Vec<String> = stacked_on.to_vec();
    while !level.is_empty() {
        let pooled: std::collections::BTreeSet<&str> = rows
            .iter()
            .filter_map(|r| r.get("bead_id")?.as_str())
            .collect();
        let outside: Vec<String> = level
            .iter()
            .filter(|id| !pooled.contains(id.as_str()))
            .cloned()
            .collect();
        rows.extend(lc_rows_of(env, &outside)?);
        seen.extend(level.iter().cloned());
        level = rows
            .iter()
            .filter(|r| {
                r.get("bead_id")
                    .and_then(|i| i.as_str())
                    .is_some_and(|i| level.iter().any(|l| l == i))
            })
            .flat_map(|r| stack_of(r).into_keys())
            .filter(|p| !seen.contains(p))
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
    }
    let mut barred = barred_of(&rows);
    let unfinished: Vec<(&str, &serde_json::Value)> = rows
        .iter()
        .filter(|r| !row_finished(r))
        .filter_map(|r| Some((r.get("bead_id")?.as_str()?, r)))
        .collect();
    barred.extend(unfinished.iter().filter_map(|(id, r)| {
        let tip = r.get("tip")?.as_str().filter(|t| !t.is_empty())?;
        batch_red_at(&env.queue_dir, &repo.name, id, tip).then(|| id.to_string())
    }));
    while let Some((id, _)) = unfinished
        .iter()
        .find(|(id, r)| !barred.contains(*id) && stack_of(r).keys().any(|p| barred.contains(p)))
    {
        barred.insert(id.to_string());
    }
    Ok(barred)
}

fn row_finished(r: &serde_json::Value) -> bool {
    let state = r
        .get("state")
        .and_then(|x| x.as_str())
        .and_then(lifecycle::bead::BeadState::from_str);
    spira_config::edges::blocker_finished(state, None)
}

fn barred_of(rows: &[serde_json::Value]) -> std::collections::BTreeSet<String> {
    rows.iter()
        .filter(|r| {
            !holds_empty(r)
                || (r.get("ejected_red_tip").and_then(|t| t.as_str()).is_some()
                    && r.get("ejected_red_tip") == r.get("tip"))
                || round_red_at_tip(r).is_some()
        })
        .filter_map(|r| r.get("bead_id")?.as_str().map(str::to_string))
        .collect()
}

/// The pool's own left-out rows whose commits a stacked member would carry into the cut unjudged.
/// Held and ejected rows are [`barred_ids`]'.
fn barred_by_left(left: &[LeftOut]) -> std::collections::BTreeSet<String> {
    left.iter()
        .filter(|l| matches!(l.cause, Cause::Uncertified | Cause::TipMoved { .. }))
        .map(|l| l.id.clone())
        .collect()
}

/// The description and notes of `id`, where a target and its verdict live — read through
/// lc-serve, never by spawning bd.
pub fn bd_show_text(env: &Env, id: &str) -> Result<String, String> {
    let rows = bd_show(env, &[id.to_string()])?;
    let row = rows
        .as_array()
        .and_then(|a| a.first())
        .ok_or_else(|| format!("plan items: no row for {id}"))?;
    let field = |k: &str| row.get(k).and_then(|v| v.as_str()).unwrap_or("");
    Ok(format!("{}\n{}", field("description"), field("notes")))
}

/// The item rows of `ids` (title, priority, description, notes, external_ref, dependencies as
/// `{depends_on_id, type}`), from `spira-lc plan items --full`.
fn bd_show(env: &Env, ids: &[String]) -> Result<serde_json::Value, String> {
    if ids.is_empty() {
        return Ok(serde_json::Value::Array(vec![]));
    }
    plan_items(&lcq_held(
        env,
        &["plan", "items", "--full", "--ids", &ids.join(",")],
    )?)
}

/// The `items` of a `plan items` answer.
fn plan_items(text: &str) -> Result<serde_json::Value, String> {
    let mut v: serde_json::Value =
        serde_json::from_str(text).map_err(|e| format!("plan items: unparsed output: {e}"))?;
    match v.get_mut("items").map(serde_json::Value::take) {
        Some(items @ serde_json::Value::Array(_)) => Ok(items),
        _ => Err(format!(
            "plan items: no items in {}",
            text.chars().take(200).collect::<String>()
        )),
    }
}

/// `repo`'s own `refs/heads/spira/*` tips, keyed by bead id — the same authority
/// `queue_certified_list` (lib.sh) uses to scope the machine's beads to one
/// repository, and (law-batcher-earns-the-round-by-parity) the batcher's own check that a
/// CERTIFIED record's tip is still the branch's live tip: a branch that moved since
/// certification is not this bead's member until it is re-certified at the new tip, whatever
/// batch.sh did or did not do first.
pub fn repo_branch_tips(repo: &Repo) -> Result<BTreeMap<String, String>, String> {
    if let Some(tips) = spira_config::git_refs::spira_tips(&repo.path) {
        return Ok(tips);
    }
    let out = run(
        Command::new("git").arg("-C").arg(&repo.path).args([
            "for-each-ref",
            "--format=%(refname:short) %(objectname)",
            "refs/heads/spira/*",
        ]),
        "git for-each-ref",
    )?;
    Ok(out
        .lines()
        .filter_map(|l| {
            let mut f = l.split_whitespace();
            let id = f.next()?.strip_prefix("spira/")?.to_string();
            let sha = f.next()?.to_string();
            Some((id, sha))
        })
        .collect())
}

/// A CERTIFIED record is batchable only while its recorded tip is still the branch's live
/// tip (law-batcher-earns-the-round-by-parity, sp-vafqi). This is the batcher's own second
/// line of defence: whatever wrote or trusted a stale-but-CERTIFIED record upstream, a tip
/// that moved since certification is excluded outright rather than batched at either tip.
fn tip_current(tip: &str, id: &str, branches: &BTreeMap<String, String>) -> bool {
    branches.get(id).map(String::as_str) == Some(tip)
}

/// The round pool for `repo`: every unheld SUBMITTED or CERTIFIED bead whose tip is still the
/// live tip of `refs/heads/spira/<id>` in this repo's own checkout, with title/priority/
/// with express read from the lifecycle row and the rest from one bulk `bd show`.
///
/// Membership is the lifecycle machine's SUBMITTED/CERTIFIED state with no hold, and no gate
/// verdict: the round's full suite is the trial. bd's status and the retired submitted label
/// decide nothing. The sp-1346p shape — a stale
/// record of an incident, an ask, a test bead or work already landed — is a row the machine
/// must not hold CERTIFIED (drop it there), not one this reader second-guesses from bd.
pub fn certified_pool(env: &Env, repo: &Repo) -> Result<Vec<Member>, String> {
    certified_pool_left_out(env, repo).map(|(pool, _)| pool)
}

/// [`certified_pool`] and every bead it left out, for the cut to announce once with the rest.
pub fn certified_pool_left_out(
    env: &Env,
    repo: &Repo,
) -> Result<(Vec<Member>, Vec<LeftOut>), String> {
    let (certified, mut left) = read_pool(env, repo)?;
    let branches = repo_branch_tips(repo)?;
    left.extend(moved_tips(&certified, &branches));
    let mut barred = barred_by_left(&left);
    let certified: Vec<_> = certified
        .into_iter()
        .filter(|(id, tip, ..)| tip_current(tip, id, &branches))
        .collect();
    let red = |id: &str, tip: &str| batch_red_at(&env.queue_dir, &repo.name, id, tip);
    let (batch_red, certified): (Vec<_>, Vec<_>) = certified
        .into_iter()
        .partition(|(id, tip, ..)| red(id, tip));
    for (id, tip, ..) in batch_red {
        barred.insert(id.clone());
        left.push(LeftOut {
            id,
            tip,
            cause: Cause::BatchRed,
        });
    }
    let (certified, gate_left) = gate_own_check(repo, certified)?;
    barred.extend(gate_left.iter().map(|l| l.id.clone()));
    left.extend(gate_left);
    let (certified, review_left) = review_check(env, repo, certified);
    barred.extend(review_left.iter().map(|l| l.id.clone()));
    left.extend(review_left);
    let ids: Vec<String> = certified.iter().map(|(id, ..)| id.clone()).collect();
    let v = bd_show(env, &ids)?;
    let items = match v {
        serde_json::Value::Array(a) => a,
        o => vec![o],
    };
    let mut by_id: BTreeMap<String, (Option<u8>, String)> = BTreeMap::new();
    let mut texts: BTreeMap<String, (bool, String)> = BTreeMap::new();
    let mut content_blockers: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for it in items {
        let Some(id) = it.get("id").and_then(|x| x.as_str()) else {
            continue;
        };
        content_blockers.insert(id.to_string(), blockers_of(&it));
        let priority = it
            .get("priority")
            .and_then(|p| p.as_u64())
            .map(|p| p.min(9) as u8);
        let title = it
            .get("title")
            .and_then(|t| t.as_str())
            .unwrap_or("")
            .to_string();
        let own_ref = it
            .get("external_ref")
            .and_then(|x| x.as_str())
            .unwrap_or("");
        let text = format!(
            "{title}\n{}",
            it.get("description").and_then(|d| d.as_str()).unwrap_or("")
        );
        texts.insert(
            id.to_string(),
            (
                own_ref.starts_with(&format!("basefail:{}:", repo.name)),
                text,
            ),
        );
        by_id.insert(id.to_string(), (priority, title));
    }
    let fixes = base_fix_ids(env, repo, &texts);
    let content_deps: Vec<String> = content_blockers
        .values()
        .flatten()
        .cloned()
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    let finished = finished_blockers(env, &content_deps);
    let mut out = Vec::new();
    for (id, tip, epoch, express, mut blocked_by, provisional) in certified {
        let Some((priority, title)) = by_id.get(&id) else {
            left.push(LeftOut {
                id,
                tip,
                cause: Cause::NoContentRow,
            });
            continue;
        };
        for dep in content_blockers.get(&id).into_iter().flatten() {
            if !blocked_by.contains(dep) && !finished.contains(dep) {
                blocked_by.push(dep.clone());
            }
        }
        let stack = read_stack(env, &id);
        let base_fix = fixes.contains(&id);
        let priority = if base_fix { Some(0) } else { *priority };
        out.push(Member {
            id,
            tip,
            title: title.clone(),
            priority,
            express,
            base_fix,
            certified_at: epoch,
            stack,
            blocked_by,
            provisional,
            entangled: Vec::new(),
        });
    }
    let stacked_on: Vec<String> = out
        .iter()
        .flat_map(|m| m.stack.keys().cloned())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    barred.extend(barred_ids(env, repo, &stacked_on)?);
    let (out, waiting) = left_out_not_in_force(env, repo, out, &content_blockers);
    barred.extend(waiting.iter().map(|l| l.id.clone()));
    left.extend(waiting);
    let (kept, stacked) = drop_stacked_on_barred(out, barred);
    for l in &stacked {
        if let Cause::StackedOn { prereq } = &l.cause {
            eprintln!("batcher: skipped {}: stacked on held {prereq}", l.id);
        }
    }
    left.extend(stacked);
    Ok((kept, left))
}

/// What a LANDED row offers to judge its blocker by.
#[derive(Debug, Clone)]
enum Landed {
    /// The member's own tip.
    Tip(String),
    /// What its `reason` and absent tip say, for a row with no tip.
    Untipped { tip: String, reason: String },
}

fn landed_of(row: &serde_json::Value) -> Landed {
    let text = |k: &str| {
        row.get(k)
            .and_then(|t| t.as_str())
            .unwrap_or("")
            .to_string()
    };
    let tip = text("tip");
    if lifecycle::bead::is_full_sha(&tip) {
        Landed::Tip(tip)
    } else {
        Landed::Untipped {
            tip,
            reason: text("reason"),
        }
    }
}

/// The commit on the landing ref that a landing proof names, if it names one.
fn proof_on_base(repo: &Repo, base_sha: &str, reason: &str) -> Result<Option<String>, String> {
    let Some(sha) = lifecycle::bead::proof_commit(reason) else {
        return Ok(None);
    };
    let known = crate::gitport::output(
        spira_config::bounded::bounded("git")
            .arg("-C")
            .arg(&repo.path)
            .args(["cat-file", "-e", &format!("{sha}^{{commit}}")]),
    )
    .map_err(|e| format!("git cat-file: {e}"))?
    .status
    .success();
    Ok((known && is_ancestor(repo, sha, base_sha)?).then(|| sha.to_string()))
}

/// Whether the release carries one blocker.
#[derive(Debug, Clone)]
enum Verdict {
    Carried,
    Lacks,
    LacksAt(String),
    Unjudged(String),
}

fn judge_untipped(
    repo: &Repo,
    base_sha: &str,
    commit: &str,
    dep: &str,
    tip: &str,
    reason: &str,
) -> Result<Verdict, String> {
    Ok(match proof_on_base(repo, base_sha, reason)? {
        Some(sha) if is_ancestor(repo, &sha, commit)? => Verdict::Carried,
        Some(sha) => Verdict::LacksAt(sha),
        None => Verdict::Unjudged(format!(
            "its LANDED row for {dep} carries no full-sha tip (`{tip}`) and its reason names no commit on the landing ref (`{}`)",
            reason.split_whitespace().collect::<Vec<_>>().join(" ")
        )),
    })
}

/// The raised blockers whose row is now judgeable or no longer LANDED. Reads only.
pub fn conditions_over(env: &Env, repo: &Repo) -> Vec<String> {
    let raised = spira_pub::unjudged::raised(&env.run, &repo.name);
    if raised.is_empty() {
        return Vec::new();
    }
    let (Ok(rows), Ok(base_sha)) = (lc_rows_of(env, &raised), resolve_base_sha(repo)) else {
        return Vec::new();
    };
    let mut over: Vec<String> = raised
        .into_iter()
        .filter(|dep| {
            let row = rows
                .iter()
                .find(|r| r.get("bead_id").and_then(|s| s.as_str()) == Some(dep.as_str()))
                .filter(|r| r.get("state").and_then(|s| s.as_str()) == Some("LANDED"));
            match row.map(landed_of) {
                Some(Landed::Untipped { reason, .. }) => {
                    matches!(proof_on_base(repo, &base_sha, &reason), Ok(Some(_)))
                }
                Some(Landed::Tip(_)) | None => true,
            }
        })
        .collect();
    over.sort();
    over
}

/// Clears the conditions that are over and raises one for each blocker `left` could not judge;
/// returns how many of those writes failed.
fn settle_conditions(env: &Env, repo: &Repo, left: &[LeftOut]) -> usize {
    let retain = |topic: &str, value: Option<&serde_json::Value>| {
        spira_pub::report::Reporter {
            bus: env.bus.clone(),
            name: "batcher-cut".into(),
        }
        .publisher_ended(spira_pub::Ended::Clears, spira_pub::topics::WATCH_ROWS)
        .and_then(|p| spira_pub::report::retain_on(&p, topic, value))
        .map_err(|e| e.to_string())
    };
    let mut failed = 0;
    let mut said = |dep: &str, done: Result<(), String>| {
        if let Err(e) = done {
            eprintln!(
                "batcher {}: the condition on {dep} did not move: {e}",
                repo.name
            );
            failed += 1;
        }
    };
    for dep in conditions_over(env, repo) {
        said(
            &dep,
            spira_pub::unjudged::clear(&retain, &env.run, &repo.name, &dep),
        );
    }
    for l in left {
        if let Cause::BlockerUnjudged { dep, also, .. } = &l.cause {
            for dep in std::iter::once(dep).chain(also) {
                let raised = spira_pub::unjudged::raise(&retain, &env.run, &repo.name, dep, now());
                said(dep, raised);
            }
        }
    }
    failed
}

/// Leaves out each member whose content blocker changes a path the landing ref's gate owns
/// while the running release does not yet carry that change: a blocker in this pool, or one
/// LANDED outside the release. Nothing is checked unless the landing ref's definition has `own`
/// lines and the release is this repo's; what cannot be read leaves the dependent out.
fn left_out_not_in_force(
    env: &Env,
    repo: &Repo,
    members: Vec<Member>,
    content_blockers: &BTreeMap<String, Vec<String>>,
) -> (Vec<Member>, Vec<LeftOut>) {
    let pooled: BTreeMap<String, String> = members
        .iter()
        .map(|m| (m.id.clone(), m.tip.clone()))
        .collect();
    let deps: Vec<String> = members
        .iter()
        .flat_map(|m| content_blockers.get(&m.id).into_iter().flatten())
        .filter(|d| !pooled.contains_key(d.as_str()))
        .cloned()
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    let rows = lc_rows_of(env, &deps);
    let landed: BTreeMap<String, Landed> = rows
        .iter()
        .flatten()
        .filter(|r| r.get("state").and_then(|s| s.as_str()) == Some("LANDED"))
        .filter(|r| {
            r.get("repo")
                .and_then(|s| s.as_str())
                .is_none_or(|n| n == repo.name)
        })
        .filter_map(|r| Some((r.get("bead_id")?.as_str()?.to_string(), landed_of(r))))
        .collect();
    let mut verdicts: BTreeMap<String, Result<Verdict, String>> = BTreeMap::new();
    let mut setup: Option<Result<NotInForceSetup, String>> = None;
    let mut check = |dep: &str| -> Result<Verdict, String> {
        let (judged, in_pool) = match (pooled.get(dep), landed.get(dep)) {
            (Some(t), _) => (Landed::Tip(t.clone()), true),
            (None, Some(l)) => (l.clone(), false),
            (None, None) => {
                return match &rows {
                    Err(e) => Err(format!("its blocker's state could not be read: {e}")),
                    Ok(_) => Ok(Verdict::Carried),
                }
            }
        };
        if let Some(v) = verdicts.get(dep) {
            return v.clone();
        }
        let setup = setup.get_or_insert_with(|| not_in_force_setup(env, repo));
        let v = match setup {
            Err(e) => Err(e.clone()),
            Ok((None, ..)) => Ok(Verdict::Carried),
            Ok((Some(def), base_sha, commit)) => match &judged {
                Landed::Tip(tip) => {
                    let paths = if in_pool {
                        changed_paths_checked(repo, base_sha, tip)
                    } else {
                        landed_paths(repo, base_sha, commit, tip).map(Option::unwrap_or_default)
                    };
                    paths.map(|p| {
                        if p.iter().any(|p| def.owns(p)) {
                            Verdict::Lacks
                        } else {
                            Verdict::Carried
                        }
                    })
                }
                Landed::Untipped { tip, reason } => {
                    judge_untipped(repo, base_sha, commit, dep, tip, reason)
                }
            },
        };
        verdicts.insert(dep.to_string(), v.clone());
        v
    };
    let mut kept = Vec::new();
    let mut left = Vec::new();
    for m in members {
        let mut held = None;
        let mut unjudged: Vec<(String, String)> = Vec::new();
        for d in content_blockers.get(&m.id).into_iter().flatten() {
            let dep = d.clone();
            let cause = match check(d) {
                Ok(Verdict::Carried) => continue,
                Ok(Verdict::Unjudged(error)) => {
                    unjudged.push((dep, error));
                    continue;
                }
                Ok(Verdict::Lacks) => Cause::NotInForce { dep },
                Ok(Verdict::LacksAt(commit)) => Cause::NotInForceAt { dep, commit },
                Err(error) => Cause::InForceUnread { dep, error },
            };
            held.get_or_insert(cause);
        }
        let mut unjudged = unjudged.into_iter();
        if let Some((dep, error)) = unjudged.next() {
            let also = unjudged.map(|(d, _)| d).collect();
            held = Some(Cause::BlockerUnjudged { dep, error, also });
        }
        match held {
            Some(cause) => left.push(LeftOut {
                id: m.id,
                tip: m.tip,
                cause,
            }),
            None => kept.push(m),
        }
    }
    (kept, left)
}

type NotInForceSetup = (Option<gate::def::Def>, String, String);

/// The landing ref's gate definition when it declares `own` lines and the release is this repo's
/// (`None` otherwise), with the landing sha and the release commit.
fn not_in_force_setup(env: &Env, repo: &Repo) -> Result<NotInForceSetup, String> {
    if repo.name == env.home_repo && !env.home_ships_release.clone()? {
        return Ok((None, String::new(), String::new()));
    }
    let commit = env.commit.clone()?;
    let release_repo = env.repo.clone()?;
    let base_sha = resolve_base_sha(repo)?;
    let Some(text) = gate_def_at(repo, &base_sha)? else {
        return Ok((None, base_sha, commit));
    };
    let def = gate::def::parse(&text)
        .map_err(|e| format!("{} on the landing ref does not read: {e}", gate::def::PATH))?;
    let ours = release_repo == repo.name && !def.own.is_empty();
    Ok((ours.then_some(def), base_sha, commit))
}

fn is_ancestor(repo: &Repo, a: &str, b: &str) -> Result<bool, String> {
    let out = crate::gitport::output(
        spira_config::bounded::bounded("git")
            .arg("-C")
            .arg(&repo.path)
            .args(["merge-base", "--is-ancestor", a, b]),
    )
    .map_err(|e| format!("git merge-base: {e}"))?;
    match out.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(format!(
            "git merge-base --is-ancestor {a} {b}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )),
    }
}

/// The paths a LANDED member's change touched that the release `commit` lacks: `None` when `sha`
/// is off the landing ref or already in `commit`; else its landing merge's diff against its first
/// parent, or `commit...sha` when no merge took it in.
fn landed_paths(
    repo: &Repo,
    base_sha: &str,
    commit: &str,
    sha: &str,
) -> Result<Option<Vec<String>>, String> {
    if !is_ancestor(repo, sha, base_sha)? || is_ancestor(repo, sha, commit)? {
        return Ok(None);
    }
    let merges = run(
        Command::new("git").arg("-C").arg(&repo.path).args([
            "rev-list",
            "--merges",
            "--parents",
            "--reverse",
            "--ancestry-path",
            &format!("{sha}..{base_sha}"),
        ]),
        "git rev-list landing merges",
    )?;
    let merge = merges.lines().find_map(|l| {
        let mut f = l.split_whitespace();
        let m = f.next()?;
        f.skip(1).any(|p| p == sha).then(|| m.to_string())
    });
    let paths = match merge {
        Some(m) => run(
            Command::new("git").arg("-C").arg(&repo.path).args([
                "diff",
                "--name-only",
                "--no-renames",
                &format!("{m}^1"),
                &m,
            ]),
            "git diff landing merge",
        )?
        .lines()
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect(),
        None => changed_paths_checked(repo, commit, sha)?,
    };
    Ok(Some(paths))
}

/// The ids a content row's `dependencies` block it on. The lifecycle mirror of an edge is
/// best-effort, so the content store is read too: a lagging mirror must not admit a member.
fn blockers_of(row: &serde_json::Value) -> Vec<String> {
    row.get("dependencies")
        .and_then(|d| d.as_array())
        .into_iter()
        .flatten()
        .filter(|d| {
            spira_config::edges::blocks(spira_config::edges::Edge::Dep(
                d.get("type").and_then(|t| t.as_str()).unwrap_or(""),
            ))
        })
        .filter_map(|d| {
            d.get("depends_on_id")
                .and_then(|i| i.as_str())
                .map(str::to_string)
        })
        .collect()
}

/// The certified ids that fix an open base-red bead of `repo`: a bead the basefail bead
/// depends on, one citing it by id, or one carrying the basefail external ref itself. A
/// failed lookup yields none — the lane is an acceleration, never a gate on the round.
fn base_fix_ids(
    env: &Env,
    repo: &Repo,
    texts: &BTreeMap<String, (bool, String)>,
) -> std::collections::BTreeSet<String> {
    // Only a member of the pool can be a fix, so an empty pool has nothing to ask bd about.
    if texts.is_empty() {
        return Default::default();
    }
    let mut fixes: std::collections::BTreeSet<String> = texts
        .iter()
        .filter(|(_, (own, _))| *own)
        .map(|(id, _)| id.clone())
        .collect();
    // The content store lists the base-red beads; whether one is still open is its lifecycle
    // row's — not terminal (sp-mve9i). A base-red bead with no row, or a machine that cannot
    // answer, accelerates nothing: the lane is never a gate.
    let Ok(text) = lcq_held(
        env,
        &[
            "plan",
            "items",
            "--external-prefix",
            &format!("basefail:{}:", repo.name),
        ],
    ) else {
        return fixes;
    };
    let Ok(serde_json::Value::Array(rows)) = plan_items(&text) else {
        return fixes;
    };
    let basefail_ids: Vec<String> = rows
        .iter()
        .filter_map(|r| r.get("id").and_then(|i| i.as_str()).map(str::to_string))
        .collect();
    let Ok(lc) = lc_rows_of(env, &basefail_ids)
        .and_then(|r| spira_store::lc_state::parse_rows(&serde_json::Value::Array(r).to_string()))
    else {
        return fixes;
    };
    let lc = spira_store::lc_state::index(lc);
    let open: Vec<String> = basefail_ids
        .into_iter()
        .filter(|id| lc.get(id).is_some_and(|row| !row.terminal()))
        .collect();
    for (id, (_, body)) in texts {
        if open.iter().any(|b| body.contains(b.as_str())) {
            fixes.insert(id.clone());
        }
    }
    if let Ok(shown) = bd_show(env, &open) {
        let shown = match shown {
            serde_json::Value::Array(a) => a,
            o => vec![o],
        };
        for b in shown {
            for d in b
                .get("dependencies")
                .and_then(|d| d.as_array())
                .into_iter()
                .flatten()
            {
                let blocks = d.get("type").and_then(|t| t.as_str()) != Some("parent-child");
                if let (true, Some(id)) = (blocks, d.get("depends_on_id").and_then(|i| i.as_str()))
                {
                    fixes.insert(id.to_string());
                }
            }
        }
    }
    fixes.retain(|id| texts.contains_key(id));
    fixes
}

// ---------------------------------------------------------------------------------------
// The open batch: the fields of its record the batcher reads, from `queue batch show`.
// ---------------------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
pub struct OpenBatch {
    pub pr: String,
    pub members: Vec<(String, String)>,
}

fn parse_kv(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect()
}

fn parse_members(s: &str) -> Vec<(String, String)> {
    s.split_whitespace()
        .map(|t| match t.split_once(':') {
            Some((id, tip)) => (id.to_string(), tip.to_string()),
            None => (t.to_string(), String::new()),
        })
        .collect()
}

/// The repo's open batch from the store's projection: kept current by the process's watch when it
/// runs one, else its batch records read afresh each time (this pass writes batches through the
/// queue between reads; no lifecycle row is reloaded for it); `None` when there is none. Err when the store could not say — a view it cannot vouch for
/// is never read as no batch. Before the cutover (`SPIRA_LC_LIFECYCLE_ON_STORE=0`, the default)
/// the store views refuse, and the record is the queue's: `queue batch show` reads it wherever
/// the queue keeps it.
pub fn read_open_batch(env: &Env, repo: &str) -> Result<Option<OpenBatch>, String> {
    if spira_config::process::cfg_parse::<u8>("SPIRA_LC_LIFECYCLE_ON_STORE")? == 0 {
        let run = queue_verb(env, &["batch", "show", "--repo", repo], "", &[])?;
        if run.code != Some(0) {
            return Err(verb_failed("queue batch show", &run));
        }
        return Ok(open_batch_from(&run.out));
    }
    let views = store_view::Projection::hot(spira_store::lc_call::LcClient::configured()?)?;
    views
        .batches_current()
        .map_err(|e| format!("could not say: {e}"))?;
    open_batch_of(views.batch_view(repo).map(|r| r.value))
}

/// The open batch a view's answer holds; a refused read could not say.
fn open_batch_of(
    read: Result<store_view::BatchView, spira_store::lc_call::LcError>,
) -> Result<Option<OpenBatch>, String> {
    read.map(|v| open_batch_from(&v.shown()))
        .map_err(|e| format!("could not say: {e}"))
}

/// `queue batch show`'s answer: `None` when it printed no record. A record whose PR is not yet
/// recorded (a batch still opening) is an open batch with no PR.
fn open_batch_from(text: &str) -> Option<OpenBatch> {
    let kv = parse_kv(text);
    if kv.is_empty() {
        return None;
    }
    let pr = kv.get("pr").cloned().unwrap_or_default();
    Some(OpenBatch {
        pr,
        members: parse_members(kv.get("members").map(String::as_str).unwrap_or("")),
    })
}

/// Opens the batch PR for `members` at `head` through `queue batch open`, which records the batch
/// before it pushes and creates the PR and arms auto-merge after: the PR's number. The caller holds
/// the repo's queue lock.
pub fn batch_open(
    env: &Env,
    repo: &Repo,
    members: &[(String, String)],
    head: &str,
    body: &str,
) -> Result<(String, Result<(), String>), crate::OpenError> {
    let named = members
        .iter()
        .map(|(id, tip)| format!("{id}@{tip}"))
        .collect::<Vec<_>>()
        .join(",");
    let args = [
        "batch",
        "open",
        "--repo",
        repo.name.as_str(),
        "--members",
        &named,
        "--head",
        head,
        "--owner",
        "batcher",
        "--skip-pregate",
        "--body-file",
        "-",
    ];
    let run = queue_verb(env, &args, body, &[])?;
    print!("{}", run.out);
    eprint!("{}", run.err);
    opened_pr(&run).map_err(|why| crate::OpenError {
        recurs: run.code == Some(OPEN_REFUSED_EXIT),
        ..why.into()
    })
}

/// `queue batch open`'s answer: the PR it opened, and Err when the open also failed after it (auto-merge
/// not armed, which the reconciler arms); an Err of its own when it opened none.
fn opened_pr(run: &VerbRun) -> Result<(String, Result<(), String>), String> {
    match (run.code, verb_value(&run.out, "pr")) {
        (Some(0), Some(pr)) => Ok((pr, Ok(()))),
        (_, Some(pr)) => Ok((pr, Err(verb_failed("queue batch open", run)))),
        _ => Err(verb_failed("queue batch open", run)),
    }
}

fn subject_bead(subject: &str) -> Option<&str> {
    fn shaped(t: &str) -> Option<&str> {
        let (stem, rest) = t.split_once('-')?;
        let tail = rest.split('.').next()?;
        let ok = stem.len() >= 2
            && stem.bytes().all(|b| b.is_ascii_lowercase())
            && tail.len() >= 3
            && tail
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            && rest
                .split('.')
                .skip(1)
                .all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
        ok.then_some(t)
    }
    let lead = subject
        .split_once(':')
        .map(|(a, _)| a.trim())
        .and_then(shaped);
    lead.or_else(|| {
        subject
            .split_once("land ")
            .and_then(|(_, r)| r.split_whitespace().next())
            .map(|t| t.trim_end_matches([':', ',', '.']))
            .and_then(shaped)
    })
}

/// Bead ids named by commit subjects that are not in `members`, sorted and deduplicated.
pub fn foreign_in(subjects: &[String], members: &[String]) -> Vec<String> {
    let mut out: Vec<String> = subjects
        .iter()
        .filter_map(|s| subject_bead(s))
        .filter(|id| !members.iter().any(|m| m == id))
        .map(str::to_string)
        .collect();
    out.sort();
    out.dedup();
    out
}

/// Whether `base` holds a commit of `id`. A bead lands whole, so one commit says it landed.
fn landed_on(repo: &Repo, base: &str, id: &str) -> Result<bool, String> {
    let out = run(
        Command::new("git").arg("-C").arg(&repo.path).args([
            "log",
            "--format=%s",
            "--fixed-strings",
            &format!("--grep={id}"),
            base,
        ]),
        "git log of a landed bead",
    )?;
    Ok(out.lines().any(|s| subject_bead(s) == Some(id)))
}

/// Beads other than `members` that have commits in `base..head` and none on `base`. A branch
/// stacked on a bead that has since landed may carry copies of its commits.
pub fn foreign_beads(
    repo: &Repo,
    base: &str,
    head: &str,
    members: &[String],
) -> Result<Vec<String>, String> {
    let out = run(
        Command::new("git").arg("-C").arg(&repo.path).args([
            "log",
            "--format=%s",
            &format!("{base}..{head}"),
        ]),
        "git log base..head",
    )?;
    let subjects: Vec<String> = out.lines().map(str::to_string).collect();
    let mut foreign = Vec::new();
    for id in foreign_in(&subjects, members) {
        if !landed_on(repo, base, &id)? {
            foreign.push(id);
        }
    }
    Ok(foreign)
}

// ---------------------------------------------------------------------------------------
// Section F: when the base ref last moved, tracked across invocations. A batch merge
// commit's own timestamp can predate a member certified moments before it, so "moved" is an
// observation this seam records the moment a fetch shows a new base sha — never read off
// the commit's own clock (core::stale_retry_due takes that timestamp as a given).
// ---------------------------------------------------------------------------------------

pub fn base_moved_at(env: &Env, repo: &str, current_base_sha: &str) -> u64 {
    let p = env.queue_dir.join(repo).join("base-moved");
    let t = now();
    let recorded = fs::read_to_string(&p).ok();
    let (rec_sha, rec_at) = recorded
        .as_deref()
        .and_then(|s| s.split_once(' '))
        .map(|(a, b)| (a.to_string(), b.trim().parse::<u64>().unwrap_or(t)))
        .unwrap_or_default();
    if rec_sha == current_base_sha && !rec_sha.is_empty() {
        return rec_at;
    }
    if let Some(dir) = p.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let _ = fs::write(&p, format!("{current_base_sha} {t}\n"));
    t
}

// ---------------------------------------------------------------------------------------
// Git: worktree assembly, merges, base-conflict classification, pushing.
// ---------------------------------------------------------------------------------------

pub fn resolve_base_sha(repo: &Repo) -> Result<String, String> {
    if let spira_config::git_refs::Ref::Sha(sha) =
        spira_config::git_refs::read_ref_in(&repo.path, &repo.base)
    {
        return Ok(sha);
    }
    let out = run(
        Command::new("git")
            .arg("-C")
            .arg(&repo.path)
            .args(["rev-parse", &repo.base]),
        "git rev-parse base",
    )?;
    Ok(out.trim().to_string())
}

/// Fetch the base's remote so `repo.base` names what the remote holds now. A no-op under
/// `queue.local`, whose base is a local ref. A failed fetch is an error: building on an
/// unrefreshed base is the thing this exists to stop.
pub fn fetch_base(repo: &Repo) -> Result<(), String> {
    if repo.land == Land::Local {
        return Ok(());
    }
    let remote = repo
        .base
        .split_once('/')
        .map(|(r, _)| r)
        .unwrap_or("origin");
    let o = crate::gitport::output(
        Command::new("git")
            .arg("-C")
            .arg(&repo.path)
            .args(["fetch", "-q", remote]),
    )
    .map_err(|e| format!("git fetch base: {e}"))?;
    if !o.status.success() {
        return Err(format!(
            "git fetch base exited {}: {}",
            o.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&o.stderr).trim()
        ));
    }
    Ok(())
}

/// Re-fetch and return the base the round is about to be opened on, refusing when `head`
/// does not descend from it — the corpus ran on an older base than the one the PR would
/// target, and what lands would be a tree no local run saw.
pub fn confirm_base(repo: &Repo, head: &str) -> Result<String, String> {
    fetch_base(repo)?;
    let base = resolve_base_sha(repo)?;
    if !run_status(Command::new("git").arg("-C").arg(&repo.path).args([
        "merge-base",
        "--is-ancestor",
        &base,
        head,
    ])) {
        return Err(format!(
            "round does not descend from {} ({base}) — the base moved while the round was tested",
            repo.base
        ));
    }
    Ok(base)
}

/// Resets `wt` to `at_sha`, adding the worktree when none stands there. A directory at the path
/// that is no worktree of the repository is cleared first, unless a round unit of the repository is live; the
/// `Ok` text says what was cleared.
pub fn worktree_reset(repo: &Repo, wt: &Path, at_sha: &str) -> Result<Option<String>, String> {
    worktree_reset_with(repo, wt, at_sha, &|| live_round_units(repo))
}

pub fn worktree_reset_with(
    repo: &Repo,
    wt: &Path,
    at_sha: &str,
    live_units: &dyn Fn() -> Result<Vec<String>, String>,
) -> Result<Option<String>, String> {
    let _ = run(
        Command::new("git")
            .arg("-C")
            .arg(&repo.path)
            .args(["worktree", "prune"]),
        "git worktree prune",
    );
    let mut git = |args: &[&OsStr]| {
        scratch_tree::answer(crate::gitport::output(
            Command::new("git").arg("-C").arg(&repo.path).args(args),
        ))
    };
    if scratch_tree::half_made(wt) {
        scratch_tree::clear_broken(&mut git, wt)?;
    }
    let cleared = clear_unregistered(repo, wt, live_units)?;
    if let Some(c) = &cleared {
        eprintln!("batcher {}: {c}", repo.name);
    }
    if wt.join(".git").exists() {
        run(
            Command::new("git")
                .arg("-C")
                .arg(wt)
                .args(["reset", "-q", "--hard", at_sha]),
            "git reset worktree",
        )?;
        let _ = run(
            Command::new("git")
                .arg("-C")
                .arg(wt)
                .args(["clean", "-qfd"]),
            "git clean worktree",
        );
    } else {
        if let Some(parent) = wt.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
        scratch_tree::add(&mut git, &["-q", "--detach"], wt, at_sha)
            .map_err(|why| format!("git worktree add: {why}"))?;
    }
    Ok(cleared)
}

fn live_round_units(repo: &Repo) -> Result<Vec<String>, String> {
    runtime::units::asked_again(|| {
        let units = runtime::units::session(std::sync::Arc::new(runtime::ports::WallClock))
            .map_err(|e| e.0)?;
        runtime::units::live_repo_round_units(&*units, &repo.name)
    })
}

fn clear_unregistered(
    repo: &Repo,
    wt: &Path,
    live_units: &dyn Fn() -> Result<Vec<String>, String>,
) -> Result<Option<String>, String> {
    if fs::symlink_metadata(wt).is_err() {
        return Ok(None);
    }
    let listed = run(
        Command::new("git")
            .arg("-C")
            .arg(&repo.path)
            .args(["worktree", "list", "--porcelain"]),
        "git worktree list",
    )?;
    let here = fs::canonicalize(wt).unwrap_or_else(|_| wt.to_path_buf());
    let registered = listed
        .lines()
        .filter_map(|l| l.strip_prefix("worktree "))
        .any(|p| fs::canonicalize(p).unwrap_or_else(|_| p.into()) == here);
    if registered {
        return Ok(None);
    }
    let live = live_units().map_err(|e| {
        format!(
            "{} is not a worktree of {} and the round units cannot be listed: {e}; not clearing it",
            wt.display(),
            repo.name
        )
    })?;
    if !live.is_empty() {
        return Err(format!(
            "{} is not a worktree of {} and round unit(s) {} are live; not clearing it",
            wt.display(),
            repo.name,
            live.join(", ")
        ));
    }
    let removed = match fs::symlink_metadata(wt) {
        Ok(m) if m.is_dir() => fs::remove_dir_all(wt),
        _ => fs::remove_file(wt),
    };
    removed.map_err(|e| format!("clearing {}: {e}", wt.display()))?;
    Ok(Some(format!(
        "cleared {}: not a worktree of {}, no round unit live",
        wt.display(),
        repo.name
    )))
}

/// Removes the worktree at `wt` with whatever stands in it; nothing there is not an error.
pub fn worktree_remove(repo: &Repo, wt: &Path) -> Result<(), String> {
    worktree_remove_with(repo, wt, &|| live_round_units(repo))
}

pub fn worktree_remove_with(
    repo: &Repo,
    wt: &Path,
    live_units: &dyn Fn() -> Result<Vec<String>, String>,
) -> Result<(), String> {
    if wt.join(".git").exists() {
        run(
            Command::new("git")
                .arg("-C")
                .arg(&repo.path)
                .args(["worktree", "remove", "--force"])
                .arg(wt),
            "git worktree remove",
        )?;
    }
    let _ = run(
        Command::new("git")
            .arg("-C")
            .arg(&repo.path)
            .args(["worktree", "prune"]),
        "git worktree prune",
    );
    clear_unregistered(repo, wt, live_units).map(|_| ())
}

/// Is `tip` already an ancestor of the worktree's current HEAD? True for a member reset to
/// an old base, or with no commits of its own — `git merge` on such a tip succeeds as a
/// no-op ("Already up to date") even with `--no-ff`, which is indistinguishable from a real
/// merge by exit status alone, so this must be checked before `merge_member` ever shells out
/// to `git merge`.
fn tip_already_in_round(wt: &Path, tip: &str) -> bool {
    run_status(Command::new("git").arg("-C").arg(wt).args([
        "merge-base",
        "--is-ancestor",
        tip,
        "HEAD",
    ]))
}

/// Merge one member's tip into the worktree with the queue's own commit message. Aborts and
/// reports Conflict on any failure — a dirty merge state must never be left for the next
/// member's attempt. A tip already an ancestor of HEAD is reported Empty without attempting
/// a merge at all, since git would otherwise report success for a no-op.
pub fn merge_member(env: &Env, wt: &Path, id: &str, tip: &str) -> MergeResult {
    if tip_already_in_round(wt, tip) {
        return MergeResult::Empty;
    }
    let subject = land_subject(env, id);
    let attempt = |tip: &str| {
        let ok = run_status(
            Command::new("git")
                .arg("-C")
                .arg(wt)
                .args([
                    "-c",
                    &format!("user.name={}", env.git_name),
                    "-c",
                    &format!("user.email={}", env.git_email),
                ])
                .args(["merge", "--no-edit", "--no-ff", "-m", &subject])
                .arg(tip),
        );
        if !ok {
            let _ = run(
                Command::new("git")
                    .arg("-C")
                    .arg(wt)
                    .args(["merge", "--abort"]),
                "git merge --abort",
            );
        }
        ok
    };
    if attempt(tip) {
        return MergeResult::Ok;
    }
    match crate::resolution::remembered_in(env, wt, id, tip) {
        Some(resolved) if attempt(&resolved) => MergeResult::Ok,
        _ => MergeResult::Conflict,
    }
}

/// The earliest of `winners` (id, tip) that touched one of `files` since `base_sha`: the
/// sibling a base-clean member lost its merge to, with the files they clashed on.
pub fn sibling_conflict(
    repo: &Repo,
    base_sha: &str,
    files: &[String],
    winners: &[(String, String)],
) -> Option<(String, Vec<String>)> {
    for (id, tip) in winners {
        let o = crate::gitport::output(
            spira_config::bounded::bounded("git")
                .arg("-C")
                .arg(&repo.path)
                .args(["diff", "--name-only", &format!("{base_sha}...{tip}")]),
        )
        .ok()?;
        let touched = String::from_utf8_lossy(&o.stdout).to_string();
        let shared: Vec<String> = files
            .iter()
            .filter(|f| touched.lines().any(|l| l == f.as_str()))
            .cloned()
            .collect();
        if !shared.is_empty() {
            return Some((id.clone(), shared));
        }
    }
    None
}

/// The paths `tip` conflicts on with `base_sha` alone (a real rebase need), or None when it
/// merges cleanly or conflicts only with the batch this round is accumulating.
/// `merge-tree --write-tree` touches no worktree. A conflict is exit 1 with a result tree id
/// on the first line; an unresolvable rev also exits 1 but prints none, and no other failure
/// is evidence of a conflict, so those answer None.
pub fn base_conflict(repo: &Repo, base_sha: &str, tip: &str) -> Option<Vec<String>> {
    conflict_files(&repo.path, base_sha, tip)
}

/// The paths `tip` conflicts on with `side`, per `merge-tree --write-tree`; None when clean.
pub fn conflict_files(dir: &Path, side: &str, tip: &str) -> Option<Vec<String>> {
    merge_tree_conflicts(dir, side, side, tip)
}

/// [`conflict_files`] with every merge attribute ignored: the textual conflict a merge driver
/// such as `union` settles without saying so.
pub fn conflict_files_ignoring_attributes(
    dir: &Path,
    side: &str,
    tip: &str,
) -> Option<Vec<String>> {
    let empty = crate::gitport::output(
        spira_config::bounded::bounded("git")
            .arg("-C")
            .arg(dir)
            .arg("mktree"),
    )
    .ok()
    .filter(|o| o.status.success())
    .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())?;
    merge_tree_conflicts(dir, &empty, side, tip)
}

fn merge_tree_conflicts(dir: &Path, attr_tree: &str, side: &str, tip: &str) -> Option<Vec<String>> {
    let o = crate::gitport::output(
        spira_config::bounded::bounded("git")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                &format!("attr.tree={attr_tree}"),
                "-c",
                "core.attributesFile=",
                "merge-tree",
                "--write-tree",
                "--name-only",
                "--no-messages",
                side,
                tip,
            ]),
    )
    .ok()?;
    let out = String::from_utf8_lossy(&o.stdout).to_string();
    let mut lines = out.lines();
    let first = lines.next().unwrap_or("");
    if o.status.code() != Some(1)
        || first.len() < 40
        || !first.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return None;
    }
    Some(
        lines
            .take_while(|l| !l.is_empty())
            .map(str::to_string)
            .collect(),
    )
}

/// A SUBMITTED member the round carried to a green corpus has earned CERTIFIED, so `land-local`
/// can walk it Deliver -> Delivered: the round's full suite is its trial, recorded as the gate
/// key. A refusal (tip moved, already certified) is said on stderr and never blocks the round.
pub fn lc_certify_round(env: &Env, members: &[(String, String)], round_key: &str) {
    for (id, tip) in members {
        let Ok(Ok(row)) =
            lcq(env, &["show", id]).map(|o| serde_json::from_str::<serde_json::Value>(&o))
        else {
            continue;
        };
        let bead = row.get("bead").cloned().unwrap_or_default();
        if bead.get("state").and_then(|s| s.as_str()) != Some("SUBMITTED") {
            continue;
        }
        let Some(version) = bead.get("version").and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
        }) else {
            continue;
        };
        let kind =
            serde_json::json!({"GatePass": {"tip": tip, "gate_key": format!("round:{round_key}")}})
                .to_string();
        if let Err(e) = lcq(
            env,
            &[
                "event",
                "bead",
                id,
                "--expect",
                "SUBMITTED",
                "--version",
                &version.to_string(),
                "--actor",
                "batcher",
                "--kind",
                &kind,
            ],
        ) {
            eprintln!("batcher: LIFECYCLE: {id} not certified by its round on spira-lc: {e}");
        }
    }
}

/// Each released member whose branch moved past the round's tip goes back to the queue at the
/// branch's head. One that left the queue meanwhile is left as it stands.
pub fn release_at_heads(
    lc: &mut dyn FnMut(&[&str]) -> Result<String, String>,
    members: &[(String, String)],
    heads: &BTreeMap<String, String>,
) {
    for (id, tip) in members {
        let Some(head) = heads.get(id).filter(|h| *h != tip) else {
            continue;
        };
        let fail =
            |why: String| eprintln!("batcher: LIFECYCLE: {id} not resubmitted at {head}: {why}");
        let row = match lc(&["show", id]).map(|o| serde_json::from_str::<serde_json::Value>(&o)) {
            Ok(Ok(v)) => v,
            Ok(Err(e)) => {
                fail(format!("show: unparsed reply: {e}"));
                continue;
            }
            Err(e) => {
                fail(e);
                continue;
            }
        };
        let bead = &row["bead"];
        let Some(state @ ("CERTIFIED" | "SUBMITTED")) = bead["state"].as_str() else {
            continue;
        };
        let Some(version) = bead["version"]
            .as_u64()
            .or_else(|| bead["version"].as_str().and_then(|s| s.trim().parse().ok()))
        else {
            fail("show: the row has no version".into());
            continue;
        };
        let kind = serde_json::json!({"Submit": {"tip": head}}).to_string();
        let sent = lc(&[
            "event",
            "bead",
            id,
            "--expect",
            state,
            "--version",
            &version.to_string(),
            "--actor",
            BATCHER_ACTOR,
            "--kind",
            &kind,
        ]);
        match sent {
            Ok(_) => println!("batcher: {id} goes back to the queue at {head}, not {tip}"),
            Err(e) => fail(e),
        }
    }
}

/// Ends a round whose red nobody judged: abandoned uncharged, its members back in the queue at
/// their branch heads. False when the queue refused the abandon.
pub fn round_release_unjudged(env: &Env, repo: &Repo, batch: &str, why: &str) -> bool {
    round_release_unjudged_over(env, repo, batch, why, &mut |args| lcq(env, args))
}

fn round_release_unjudged_over(
    env: &Env,
    repo: &Repo,
    batch: &str,
    why: &str,
    lc: &mut dyn FnMut(&[&str]) -> Result<String, String>,
) -> bool {
    let members: Vec<(String, String)> = match open_rounds(env, repo) {
        Ok(rounds) => rounds
            .into_iter()
            .filter(|r| r.id == batch)
            .flat_map(|r| r.members.into_iter().zip(r.tips))
            .collect(),
        Err(e) => {
            eprintln!("batcher {}: the members of {batch} cannot be read, so none is resubmitted at its head: {e}", repo.name);
            Vec::new()
        }
    };
    if !round_abandon_considered(
        env,
        repo,
        batch,
        why,
        ROUND_UNJUDGED,
        "the red was not judged, so no member is implicated",
    ) {
        return false;
    }
    if !members.is_empty() {
        match repo_branch_tips(repo) {
            Ok(heads) => release_at_heads(lc, &members, &heads),
            Err(e) => eprintln!(
                "batcher {}: the branch heads cannot be read, so no member of {batch} is resubmitted: {e}",
                repo.name
            ),
        }
    }
    true
}

/// A CERTIFIED member whose tip is already an ancestor of the landing ref is recorded LANDED
/// there, so no later cut sets it aside again. Anything else is left as it stands.
pub fn lc_land_on_base(env: &Env, repo: &Repo, id: &str, tip: &str, base_sha: &str) {
    let fail =
        |why: String| eprintln!("batcher: LIFECYCLE: {id} not recorded LANDED on spira-lc: {why}");
    if !head_on_base(repo, tip) {
        return;
    }
    let row = match lcq(env, &["show", id]).map(|o| serde_json::from_str::<serde_json::Value>(&o)) {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => return fail(format!("show: unparsed reply: {e}")),
        Err(e) => return fail(format!("show: {e}")),
    };
    let bead = row.get("bead").cloned().unwrap_or_default();
    if bead.get("state").and_then(|s| s.as_str()) != Some("CERTIFIED")
        || bead.get("tip").and_then(|t| t.as_str()) != Some(tip)
    {
        return;
    }
    let Some(version) = bead.get("version").and_then(|v| {
        v.as_u64()
            .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
    }) else {
        return fail("show: no version".into());
    };
    let kind =
        serde_json::json!({"ContentOnBase": {"proof": format!("ancestry:{base_sha}")}}).to_string();
    let version = version.to_string();
    let args = [
        "event",
        "bead",
        id,
        "--expect",
        "CERTIFIED",
        "--version",
        &version,
        "--actor",
        "batcher",
        "--kind",
        &kind,
    ];
    if let Err(e) = lcq(env, &args) {
        fail(e);
    }
}

/// The newest commit on `base` whose subject names `id` as a whole word; empty when none does, or
/// when that commit reverts it.
pub fn commit_naming(repo: &Repo, base: &str, id: &str) -> Result<String, String> {
    let log = run(
        Command::new("git").arg("-C").arg(&repo.path).args([
            "log",
            "--fixed-strings",
            &format!("--grep={id}"),
            "--format=%H%x09%s",
            base,
            "--",
        ]),
        "git log",
    )?;
    let names = |subject: &str| {
        subject.match_indices(id).any(|(i, _)| {
            !subject[i + id.len()..]
                .starts_with(|c: char| c.is_alphanumeric() || c == '.' || c == '-')
        })
    };
    Ok(log
        .lines()
        .filter_map(|l| l.split_once('\t'))
        .find(|(_, subject)| names(subject))
        .filter(|(_, subject)| !subject.starts_with("Revert "))
        .map(|(sha, _)| sha.to_string())
        .unwrap_or_default())
}

/// Records a member with nothing to merge as LANDED, on the word of `landed`, the commit on the
/// base that names it. A row at another tip, or no longer waiting for a round, is left alone.
pub fn lc_land_unchanged(env: &Env, id: &str, tip: &str, landed: &str) -> Result<(), String> {
    let row: serde_json::Value = serde_json::from_str(&lcq(env, &["show", id])?)
        .map_err(|e| format!("show: unparsed reply: {e}"))?;
    let bead = row.get("bead").cloned().unwrap_or_default();
    let state = bead.get("state").and_then(|s| s.as_str()).unwrap_or("");
    if !matches!(state, "SUBMITTED" | "CERTIFIED")
        || bead.get("tip").and_then(|t| t.as_str()) != Some(tip)
    {
        return Ok(());
    }
    let version = bead
        .get("version")
        .and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
        })
        .ok_or("show: no version")?
        .to_string();
    let kind =
        serde_json::json!({"ContentOnBase": {"proof": format!("ancestry:{landed}")}}).to_string();
    lcq(
        env,
        &[
            "event",
            "bead",
            id,
            "--expect",
            state,
            "--version",
            &version,
            "--actor",
            "batcher",
            "--kind",
            &kind,
        ],
    )
    .map(|_| ())
}

/// What a member with nothing to merge is told as it goes back to its builder.
pub fn unchanged_text(base: &str, id: &str, tip: &str) -> String {
    format!("{id} was submitted with no change: its tip {tip} is already on {base}, and no commit there names {id}, so there is nothing to land and nothing to show it was done. If the work is still to do, commit it and submit again. If another item's commit already did it, run `work superseded-by <that item>`. If neither is so, ask with `work blocked`.")
}

/// Takes a member the batcher withdraws out of the pool on the lifecycle machine (sp-mve9i).
/// The pool is the machine's CERTIFIED rows alone — bd's reopen no longer keeps a withdrawn
/// member out of the next round — so the withdrawal is the machine's too, by queue eject's
/// own route: `Deliver`, then `Returned(batch-ejected)`, to REWORK, where the builder's next
/// submit starts a fresh trial. A member not CERTIFIED there (resubmitted since, already
/// returned) is left alone; a refusal is said on stderr and never blocks the round.
pub fn lc_withdraw(env: &Env, id: &str) {
    said(
        id,
        withdraw_row(
            env,
            id,
            ReturnedReason::BatchEjected,
            GateRedReason::SuitesFailed,
            None,
        ),
    )
}

/// [`lc_withdraw`] of a member whose branch at `tip` got the batch refused, with `text` recorded
/// as the reason. Err when it may still be in the pool.
pub fn lc_withdraw_carrier(env: &Env, id: &str, tip: &str, text: &str) -> Result<(), String> {
    withdraw_row(
        env,
        id,
        ReturnedReason::BatchEjected,
        GateRedReason::PolicyViolation,
        Some((tip, text)),
    )
}

fn said(id: &str, withdrawn: Result<(), String>) {
    if let Err(why) = withdrawn {
        eprintln!("batcher: LIFECYCLE: {id} not returned to REWORK on spira-lc: {why}")
    }
}

/// [`lc_withdraw`] of a member that does not merge: the reason is recorded at the conflicting tip
/// before the row moves, so no claim can find it returned and unexplained. A row now at another
/// tip is left alone, and one whose reason cannot be recorded stays in the pool.
pub fn lc_withdraw_conflict(env: &Env, id: &str, conflict: &MergeConflict, why: &str) {
    let text = conflict.reason(why);
    said(
        id,
        withdraw_row(
            env,
            id,
            ReturnedReason::BatchConflict,
            GateRedReason::NoRebase,
            Some((&conflict.tip, &text)),
        ),
    )
}

fn withdraw_row(
    env: &Env,
    id: &str,
    returned: ReturnedReason,
    gate_red: GateRedReason,
    record: Option<(&str, &str)>,
) -> Result<(), String> {
    let row = match lcq(env, &["show", id]).map(|o| serde_json::from_str::<serde_json::Value>(&o)) {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => return Err(format!("show: unparsed reply: {e}")),
        Err(e) => return Err(format!("show: {e}")),
    };
    let bead = row.get("bead").cloned().unwrap_or_default();
    let mut state = bead
        .get("state")
        .and_then(|s| s.as_str())
        .unwrap_or("")
        .to_string();
    let Some(mut version) = bead.get("version").and_then(|v| {
        v.as_u64()
            .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
    }) else {
        return Err("show: no version".into());
    };
    let tip = bead.get("tip").and_then(|t| t.as_str()).unwrap_or("");
    if let Some((conflicted, text)) = record {
        if tip != conflicted {
            return Ok(());
        }
        if matches!(state.as_str(), "SUBMITTED" | "CERTIFIED") {
            if let Err(e) = lc_send_back(env, id, tip, text, "batcher") {
                return Err(format!("send-back: {e}"));
            }
            if let Err(e) = bead_note(env, id, text) {
                eprintln!("batcher: {id} not noted: {e}");
            }
        }
    }
    if state == "SUBMITTED" {
        let kind =
            serde_json::json!({"GateRed": {"tip": tip, "reason": gate_red.as_str()}}).to_string();
        if let Err(e) = lcq(
            env,
            &[
                "event",
                "bead",
                id,
                "--expect",
                "SUBMITTED",
                "--version",
                &version.to_string(),
                "--actor",
                "batcher",
                "--kind",
                &kind,
            ],
        ) {
            return Err(format!("GateRed: {e}"));
        }
        return Ok(());
    }
    if state == "CERTIFIED" {
        let v = version.to_string();
        if let Err(e) = lcq(
            env,
            &[
                "event",
                "bead",
                id,
                "--expect",
                "CERTIFIED",
                "--version",
                &v,
                "--actor",
                "batcher",
                "--kind",
                "\"Deliver\"",
            ],
        ) {
            return Err(format!("Deliver: {e}"));
        }
        state = "IN_DELIVERY".into();
        version += 1;
    }
    if state != "IN_DELIVERY" {
        return Ok(());
    }
    lc_returned(env, id, &version.to_string(), returned).map_err(|e| format!("Returned: {e}"))
}

/// `Returned{reason}` on an IN_DELIVERY row at `version`: it goes back to REWORK.
fn lc_returned(env: &Env, id: &str, version: &str, reason: ReturnedReason) -> Result<(), String> {
    let kind = serde_json::json!({"Returned": {"reason": reason.as_str()}}).to_string();
    lcq(
        env,
        &[
            "event",
            "bead",
            id,
            "--expect",
            "IN_DELIVERY",
            "--version",
            version,
            "--actor",
            "batcher",
            "--kind",
            &kind,
        ],
    )
    .map(|_| ())
}

/// `id`'s state on the machine.
pub fn lc_state(env: &Env, id: &str) -> Result<String, String> {
    let v: serde_json::Value = serde_json::from_str(&lcq(env, &["show", id])?)
        .map_err(|e| format!("show: unparsed reply: {e}"))?;
    v.get("bead")
        .and_then(|b| b.get("state"))
        .and_then(|s| s.as_str())
        .map(str::to_string)
        .ok_or_else(|| "show: no state".to_string())
}

/// Sends `id` back to REWORK with `GateRed(reason)` at `tip`, but only while it is still the
/// SUBMITTED or CERTIFIED bead at that tip the screen judged.
pub fn lc_gate_red(env: &Env, id: &str, tip: &str, reason: &str) -> Result<(), String> {
    lc_gate_red_at(env, id, tip, reason, "", "")
}

/// Records `text` as the reason `id` was sent back at `tip`, as `actor`.
pub fn lc_send_back(env: &Env, id: &str, tip: &str, text: &str, actor: &str) -> Result<(), String> {
    let cause = spira_config::send_back::encode(tip, text);
    lcq(
        env,
        &[
            "fact",
            "add",
            id,
            "--kind",
            spira_config::fact_kind::SEND_BACK.as_str(),
            "--actor",
            actor,
            "--cause",
            &cause,
        ],
    )
    .map(|_| ())
}

/// [`lc_gate_red`] carrying the step that was red and its message; an empty one is left off.
pub fn lc_gate_red_at(
    env: &Env,
    id: &str,
    tip: &str,
    reason: &str,
    step: &str,
    message: &str,
) -> Result<(), String> {
    let v: serde_json::Value = serde_json::from_str(&lcq(env, &["show", id])?)
        .map_err(|e| format!("show: unparsed reply: {e}"))?;
    let bead = v.get("bead").cloned().unwrap_or_default();
    let state = bead.get("state").and_then(|s| s.as_str()).unwrap_or("");
    let version = bead
        .get("version")
        .and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
        })
        .ok_or("show: no version")?;
    if !matches!(state, "SUBMITTED" | "CERTIFIED")
        || bead.get("tip").and_then(|t| t.as_str()) != Some(tip)
    {
        return Err(format!("{id} moved since screening (state {state})"));
    }
    let mut red = serde_json::json!({"tip": tip, "reason": reason});
    for (key, value) in [("step", step), ("message", message)] {
        if !value.is_empty() {
            red[key] = value.into();
        }
    }
    let kind = serde_json::json!({ "GateRed": red }).to_string();
    lcq(
        env,
        &[
            "event",
            "bead",
            id,
            "--expect",
            state,
            "--version",
            &version.to_string(),
            "--actor",
            "sift",
            "--kind",
            &kind,
        ],
    )
    .map(|_| ())
}

/// Records the screen's pass for `tip`; the machine refuses it unless `id` is still SUBMITTED or
/// CERTIFIED at that tip.
fn sifted_accepts(state: &str) -> bool {
    matches!(state, "SUBMITTED" | "CERTIFIED")
}

pub fn lc_sifted(env: &Env, id: &str, tip: &str) -> Result<(), String> {
    let v: serde_json::Value = serde_json::from_str(&lcq(env, &["show", id])?)
        .map_err(|e| format!("show: unparsed reply: {e}"))?;
    let bead = v.get("bead").cloned().unwrap_or_default();
    let state = bead.get("state").and_then(|s| s.as_str()).unwrap_or("");
    if !sifted_accepts(state) {
        println!("batcher: sift: {id} is {state}, not screened at {tip}; no pass recorded");
        return Ok(());
    }
    let version = bead
        .get("version")
        .and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
        })
        .ok_or("show: no version")?;
    let kind = serde_json::json!({"Sifted": {"tip": tip}}).to_string();
    lcq(
        env,
        &[
            "event",
            "bead",
            id,
            "--expect",
            state,
            "--version",
            &version.to_string(),
            "--actor",
            "sift",
            "--kind",
            &kind,
        ],
    )
    .map(|_| ())
}

/// Bead id -> the tip the screen last passed, for every SUBMITTED and CERTIFIED bead that has one.
pub fn sifted_tips(env: &Env) -> Result<BTreeMap<String, String>, String> {
    let mut out = BTreeMap::new();
    {
        for r in lc_rows(env)?.into_iter().filter(in_pool_states) {
            let (Some(id), Some(tip)) = (
                r.get("bead_id").and_then(|x| x.as_str()),
                r.get("sifted_tip").and_then(|x| x.as_str()),
            ) else {
                continue;
            };
            out.insert(id.to_string(), tip.to_string());
        }
    }
    Ok(out)
}

pub fn lc_supersede(env: &Env, id: &str, keeper: &str) -> Result<(), String> {
    let reason = format!("Sift: identical patch (patch-id) to {keeper}.");
    let bin = env
        .lc_bin
        .as_ref()
        .ok_or_else(|| "no spira-lc program".to_string())?;
    // FORK-EDGE: unserved verb close (the spira-lc CLI answers it; the socket does not)
    spira_store::lifecycle_row::close_with(
        &bin.to_string_lossy(),
        id,
        &reason,
        "sift",
        Some(keeper),
    )
}

/// The evidence a send-back stands on, written on the bead before the GateRed.
pub fn bead_note(env: &Env, id: &str, text: &str) -> Result<(), String> {
    // batch-job: bead.sh amend is a bead-store write that takes as long as the store does
    // FORK-EDGE: bead.sh amend is the operator tool (it also mails the dwarf at work on the bead); no library entry does both
    let mut cmd = Command::new("bash");
    cmd.arg(env.home.join("bead.sh"))
        .args(["amend", id, "--note", text])
        .env("SPIRA_HOME", &env.home);
    run(&mut cmd, "bead.sh amend").map(|_| ())
}

/// Suites present at `member_tip` but gone from `base_sha` — reported only for a member set
/// aside on conflict, since that is the list its builder needs to know before rebasing.
pub fn deleted_suites(repo: &Repo, member_tip: &str, base_sha: &str) -> Vec<String> {
    let out = run(
        Command::new("git").arg("-C").arg(&repo.path).args([
            "diff",
            "--diff-filter=D",
            "--name-only",
            member_tip,
            base_sha,
            "--",
            "spira/test-*.sh",
        ]),
        "git diff deleted suites",
    )
    .unwrap_or_default();
    out.lines()
        .filter(|l| !l.is_empty())
        .map(|l| l.rsplit('/').next().unwrap_or(l).to_string())
        .collect()
}

pub const CONFIG_DELTA: &str = "spira/config-delta.toml";
const CONFIG_DELTA_DIR: &str = "spira/config-delta.d";

/// `path` at `rev`; `None` when `rev` has no such file.
pub fn file_at(repo: &Repo, rev: &str, path: &str) -> Option<String> {
    run(
        Command::new("git")
            .arg("-C")
            .arg(&repo.path)
            .args(["show", &format!("{rev}:{path}")]),
        "git show file",
    )
    .ok()
}

fn diff_names(
    repo: &Repo,
    base_sha: &str,
    tip: &str,
    no_renames: bool,
) -> Result<Vec<String>, String> {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(&repo.path).args(["diff", "--name-only"]);
    if no_renames {
        cmd.arg("--no-renames");
    }
    let out = run(
        cmd.arg(format!("{base_sha}...{tip}")),
        "git diff changed paths",
    )?;
    Ok(out
        .lines()
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect())
}

/// Like `changed_paths`, but a rename lists its old path too and a git failure is an error.
pub fn changed_paths_checked(
    repo: &Repo,
    base_sha: &str,
    tip: &str,
) -> Result<Vec<String>, String> {
    diff_names(repo, base_sha, tip, true)
}

/// The paths `tip` changed since it forked from `base_sha` (`git diff base...tip`) — what
/// attribution orders suspects by and decides a rerun's build by.
pub fn changed_paths(repo: &Repo, base_sha: &str, tip: &str) -> Vec<String> {
    diff_names(repo, base_sha, tip, false).unwrap_or_default()
}

fn patch_id(repo: &Repo, base_sha: &str, tip: &str) -> Option<String> {
    let diff = crate::gitport::output(
        spira_config::bounded::bounded("git")
            .arg("-C")
            .arg(&repo.path)
            .args(["diff", &format!("{base_sha}...{tip}")]),
    )
    .ok()?;
    if !diff.status.success() {
        return None;
    }
    let (child, fed) = crate::gitport::start_fed(
        spira_config::bounded::bounded("git")
            .arg("-C")
            .arg(&repo.path)
            .args(["patch-id", "--stable"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped()),
        &diff.stdout,
    )
    .ok()?;
    fed.ok()?;
    let out = child.wait_with_output().ok()?;
    out.status.success().then(|| {
        String::from_utf8_lossy(&out.stdout)
            .split_whitespace()
            .next()
            .unwrap_or("")
            .to_string()
    })
}

/// The members whose `refs/heads/spira/<id>` now carries a different patch than the tip the
/// round merged and tested. A rebase alone keeps the patch-id; anything unreadable counts as
/// moved, so the check fails closed.
pub fn moved_members(repo: &Repo, base_sha: &str, members: &[Member]) -> Vec<String> {
    members
        .iter()
        .filter(|m| {
            let live = patch_id(repo, base_sha, &format!("refs/heads/spira/{}", m.id));
            live.is_none() || live != patch_id(repo, base_sha, &m.tip)
        })
        .map(|m| m.id.clone())
        .collect()
}

pub fn set_branch(repo: &Repo, branch: &str, sha: &str) -> Result<(), String> {
    run(
        spira_config::bounded::bounded("git")
            .arg("-C")
            .arg(&repo.path)
            .args(["branch", "-f", branch, sha]),
        "git branch -f",
    )
    .map(|_| ())
}

pub fn local_branches(repo: &Repo, prefix: &str) -> Vec<String> {
    let out = run(
        Command::new("git").arg("-C").arg(&repo.path).args([
            "for-each-ref",
            "--format=%(refname:short)",
            &format!("refs/heads/{prefix}"),
        ]),
        "git for-each-ref",
    )
    .unwrap_or_default();
    out.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(String::from)
        .collect()
}

/// Deletes every local branch under `prefix`; returns the names deleted and, for each that
/// could not be, git's stderr.
pub fn reap_branches(repo: &Repo, prefix: &str) -> (Vec<String>, Vec<(String, String)>) {
    let (mut deleted, mut failed) = (Vec::new(), Vec::new());
    for b in local_branches(repo, prefix) {
        let out = crate::gitport::output(
            spira_config::bounded::bounded("git")
                .arg("-C")
                .arg(&repo.path)
                .args(["branch", "-D", &b])
                .env("SPIRA_REF_SANCTIONED", "1"),
        );
        match out {
            Ok(o) if o.status.success() => deleted.push(b),
            Ok(o) => failed.push((b, String::from_utf8_lossy(&o.stderr).trim().to_string())),
            Err(e) => failed.push((b, e.to_string())),
        }
    }
    (deleted, failed)
}

/// Removes the repository's attribution branches from earlier rounds, printing each delete
/// that failed with git's reason.
pub fn reap_attribution_branches(who: &str, repo: &Repo) {
    let prefix = format!("spira/batcher-attr/{}-*", repo.name);
    for (b, why) in reap_branches(repo, &prefix).1 {
        eprintln!("{who} {}: could not delete {b}: {why}", repo.name);
    }
}

/// `%Y%m%dT%H%M%SZ`, the stamp every other batch path names its branches with.
pub fn utc_stamp(t: u64) -> String {
    let (days, rem) = ((t / 86400) as i64, t % 86400);
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}{m:02}{d:02}T{:02}{:02}{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

pub fn head_of(wt: &Path) -> Result<String, String> {
    Ok(run(
        Command::new("git")
            .arg("-C")
            .arg(wt)
            .args(["rev-parse", "HEAD"]),
        "git rev-parse HEAD",
    )?
    .trim()
    .to_string())
}

/// How the base moved under a round worktree: `(old, new, landing)` when the base is no longer
/// an ancestor of the worktree's head. `old` is the last commit the two share and `landing` the
/// newest commit since it. `None` while the round still sits on the base.
pub fn base_move(repo: &Repo, wt: &Path) -> Option<(String, String, String)> {
    let git = |args: &[&str]| {
        run(
            spira_config::bounded::bounded("git")
                .arg("-C")
                .arg(&repo.path)
                .args(args),
            "git",
        )
        .ok()
        .map(|s| s.trim().to_string())
    };
    let new = resolve_base_sha(repo).ok()?;
    let head = head_of(wt).ok()?;
    let sits_on_it = crate::gitport::status(
        spira_config::bounded::bounded("git")
            .arg("-C")
            .arg(&repo.path)
            .args(["merge-base", "--is-ancestor", &new, &head]),
    )
    .map(|s| s.success())
    .unwrap_or(true);
    if sits_on_it {
        return None;
    }
    let old = git(&["merge-base", &new, &head])?;
    let landing =
        git(&["log", "-1", "--format=%h %s", &format!("{old}..{new}")]).unwrap_or_default();
    Some((old, new, landing))
}

/// The member ids `terminal_ready` (core) can treat as actually landed at `head`: every merge
/// commit in `base_sha..head` carries one parent — `merge_member`'s own `--no-ff` always makes
/// the merged tip the second parent, never rewritten by a conflict resolution — so a member
/// whose own certified tip is not among those parents never really merged, or was swapped for
/// a different patch after the corpus run that validated this round.
pub fn named_ids(repo: &Repo, base_sha: &str, head: &str, members: &[Member]) -> Vec<String> {
    let out = run(
        Command::new("git").arg("-C").arg(&repo.path).args([
            "log",
            "--merges",
            "--format=%P",
            &format!("{base_sha}..{head}"),
        ]),
        "git log merges",
    )
    .unwrap_or_default();
    let parents: std::collections::BTreeSet<&str> = out.split_whitespace().collect();
    members
        .iter()
        .filter(|m| parents.contains(m.tip.as_str()))
        .map(|m| m.id.clone())
        .collect()
}

/// Whether the round worktree `wt` holds the release binaries of `head`'s own tree — the
/// same rule `queue land-local --worktree` applies (queue::ops::land::round_bins): the
/// worktree's HEAD tree is `head`'s tree, and its target/release holds an executable.
/// round-vm installs the VM's release build there after checking the VM built this tree.
pub fn bins_present(repo: &Repo, wt: &Path, head: &str) -> bool {
    let Ok(want) = run(
        Command::new("git")
            .arg("-C")
            .arg(&repo.path)
            .args(["rev-parse", &format!("{head}^{{tree}}")]),
        "git rev-parse tree",
    ) else {
        return false;
    };
    let Ok(have) = run(
        Command::new("git")
            .arg("-C")
            .arg(wt)
            .args(["rev-parse", "HEAD^{tree}"]),
        "git rev-parse worktree tree",
    ) else {
        return false;
    };
    if want.trim() != have.trim() {
        return false;
    }
    let dir = wt.join("target").join("release");
    let Ok(rd) = fs::read_dir(&dir) else {
        return false;
    };
    rd.flatten().any(|e| {
        let path = e.path();
        path.is_file()
            && fs::metadata(&path)
                .map(|md| md.permissions().mode() & 0o111 != 0)
                .unwrap_or(false)
    })
}

// ---------------------------------------------------------------------------------------
// testenv's per-suite result protocol: where its results land.
// ---------------------------------------------------------------------------------------

/// The runner writes `<results>/<batch-key>/<suite>.<ext>` (testenv DESIGN.md §9 F1); older
/// callers expected `<results>/<suite>.<ext>`. Look at the top level first, then in the
/// newest batch-key subdirectory that holds the file. `None` when neither exists — the caller
/// treats that as unreached, never green.
pub fn locate(results_dir: &Path, suite: &str, ext: &str) -> Option<PathBuf> {
    let name = format!("{suite}.{ext}");
    let top = results_dir.join(&name);
    if top.is_file() {
        return Some(top);
    }
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    for entry in fs::read_dir(results_dir).ok()?.flatten() {
        let cand = entry.path().join(&name);
        if !cand.is_file() {
            continue;
        }
        let mtime = fs::metadata(&cand)
            .and_then(|m| m.modified())
            .unwrap_or(std::time::UNIX_EPOCH);
        if best.as_ref().is_none_or(|(t, _)| mtime > *t) {
            best = Some((mtime, cand));
        }
    }
    best.map(|(_, p)| p)
}

/// A suite's final status from its `<suite>.result` (testenv DESIGN.md §3.1): `Some(true)`
/// for a status that does not block (ok, skip, disabled, skip-req, quarantined-red),
/// `Some(false)` for red, timeout, unreached, deferred or fault, and `None` while there is
/// no readable result yet — the file is written after `.out`, so its presence means final.
/// `fault` (sp-3azqi: podman's own exec lost the exit status) is listed with the blocking
/// statuses, not folded into the `_` catch-all meant for "not written yet" — a fault's
/// `.result` line is just as final and complete as a red's, and every caller here already
/// cross-checks its own job's exit code (testenv's contract makes a faulted job's rc 2,
/// never 0 or 1) before trusting `Some(false)` as an ordinary red.
pub fn result_status(results_dir: &Path, suite: &str) -> Option<bool> {
    let path = locate(results_dir, suite, "result")?;
    let text = fs::read_to_string(path).ok()?;
    match text.split_whitespace().next()? {
        "ok" | "skip" | "disabled" | "skip-req" | "quarantined-red" => Some(true),
        "red" | "timeout" | "unreached" | "deferred" | "fault" => Some(false),
        _ => None,
    }
}

pub const EJECT_COLLATERAL_CAUSE: &str = "queue-eject-collateral";

/// Eject one member from the round before it ever reaches CI: reopen its bead and withdraw its
/// certification on the lifecycle machine ([`lc_withdraw`]) with a note naming
/// every suite it turned red, with a distinct cause so census can tell a local ejection from a CI one. `queue-eject-local` is a distinct reopen cause from the retired verdict.sh's `queue-eject`,
/// so census.sh can tell the two apart.
///
/// The suites also go to bead_reopen's fourth argument, which writes the `<id>.ejected`
/// sidecar, as the retired verdict.sh's own ejection did (sp-p3srm).
pub fn eject_member(
    env: &Env,
    repo_name: &str,
    id: &str,
    suites: &[String],
    first_fails: &[(String, String)],
    owner: bool,
    resolution: Option<(&ResolutionPaths, Fault)>,
) {
    let note = eject_reason(id, suites, first_fails, owner, None, resolution);
    eject_member_noted(env, repo_name, id, suites, &note, owner);
}

/// [`eject_member`] with the note already written.
pub fn eject_member_noted(
    env: &Env,
    repo_name: &str,
    id: &str,
    suites: &[String],
    note: &str,
    owner: bool,
) {
    let suites_csv = suites.join(",");
    let cause = if owner {
        "queue-eject-local"
    } else {
        EJECT_COLLATERAL_CAUSE
    };
    let _ = lib_call(env, "bead_reopen", [id, cause, note, suites_csv.as_str()]);
    lc_withdraw(env, id);
    if let Ok(mut f) = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(env.run.join("landing.log"))
    {
        use std::io::Write;
        let _ = writeln!(
            f,
            "QUEUE LOCAL-EJECT {} repo={repo_name} id={id} suites={suites_csv}",
            now()
        );
    }
}

/// The workspace packages, their directories, dependencies and test targets, from `cargo metadata --no-deps` output.
pub fn package_graph(metadata_json: &str) -> Option<batcher::unitattr::PackageGraph> {
    batcher::unitattr::PackageGraph::from_metadata(metadata_json)
}

/// The saved output of each red suite as (suite, text): from `results`, else from the corpus
/// `pass` an attribution follows. A suite with no saved output contributes nothing.
pub fn red_suite_steps(
    results: &Path,
    pass: Option<&Path>,
    suites: &[String],
) -> Vec<(String, String)> {
    suites
        .iter()
        .filter_map(|s| {
            let path = locate(results, s, "out").or_else(|| locate(pass?, s, "out"))?;
            Some((s.clone(), fs::read_to_string(path).ok()?))
        })
        .collect()
}

/// The failing tests, findings and compiler errors of the suites a member turned red, recorded on
/// the bead for the builder's next brief. Best-effort: a refusal is said and never blocks the eject.
pub fn record_ejection(
    env: &Env,
    id: &str,
    tip: &str,
    files: &[String],
    (results_dir, pass): (&Path, Option<&Path>),
    suites: &[String],
    fails: &[(String, String)],
) {
    let steps = red_suite_steps(results_dir, pass, suites);
    let why: Vec<String> = fails
        .iter()
        .map(|(suite, line)| format!("{suite}: {line}"))
        .collect();
    let lc = |args: &[String]| lcq(env, &args.iter().map(String::as_str).collect::<Vec<_>>());
    if let Err(e) =
        spira_config::ejection::record(&lc, id, tip, files, &why, &steps, "batcher", None)
    {
        eprintln!("batcher: {id} failure not recorded on spira-lc: {e}");
    }
}

/// Every regular file of a results directory, and of each directory one level down, named
/// `<prefix>-<file>` or `<prefix>-<dir>-<file>`: send-back entries hold no subdirectory.
fn flat_files(dir: &Path, prefix: &str, out: &mut Vec<(String, Vec<u8>)>) {
    let mut entries: Vec<_> = fs::read_dir(dir).into_iter().flatten().flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let name = e.file_name().to_string_lossy().into_owned();
        let path = e.path();
        if path.is_dir() {
            for f in fs::read_dir(&path)
                .into_iter()
                .flatten()
                .flatten()
                .filter(|f| f.path().is_file())
            {
                if let Ok(bytes) = fs::read(f.path()) {
                    out.push((
                        format!("{prefix}-{name}-{}", f.file_name().to_string_lossy()),
                        bytes,
                    ));
                }
            }
        } else if path.is_file() {
            if let Ok(bytes) = fs::read(&path) {
                out.push((format!("{prefix}-{name}"), bytes));
            }
        }
    }
}

/// The files a round's send-back entry holds: the pass's results under `pass-…`, the
/// attribution's own under `attribution-…`.
pub fn send_back_files(evidence: &Path, pass: Option<&Path>) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    if let Some(p) = pass {
        flat_files(p, "pass", &mut out);
    }
    flat_files(evidence, "attribution", &mut out);
    out
}

/// The round's send-back entry id: `make` runs on the first call only and its answer is kept in
/// `cache`, so every eject of one process names one entry.
pub fn send_back_entry(
    cache: &mut Option<String>,
    make: impl FnOnce() -> Result<String, String>,
) -> Option<String> {
    if cache.is_none() {
        match make() {
            Ok(id) => *cache = Some(id),
            Err(e) => eprintln!("batcher: send-back logs not kept: {e}"),
        }
    }
    cache.clone()
}

/// Keeps the round's output once and references it from `bead`'s facts.
pub fn reference_round_logs(
    env: &Env,
    cache: &mut Option<String>,
    evidence: &Path,
    pass: Option<&Path>,
    bead: &str,
) {
    let lc = |args: &[String]| lcq(env, &args.iter().map(String::as_str).collect::<Vec<_>>());
    let id = send_back_entry(cache, || {
        let days = spira_config::process::cfg_parse::<u32>("SPIRA_SENDBACK_KEEP_DAYS")?;
        let files = send_back_files(evidence, pass);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        spira_config::sendback::keep(&env.run, "round", &files, days, now, &|| {
            spira_config::sendback::held_by_open_items(&lc)
        })
    });
    if let Some(id) = id {
        if let Err(e) = spira_config::ejection::reference(&lc, &[bead], "round", &id) {
            eprintln!("batcher: {bead} send-back logs not referenced: {e}");
        }
    }
}

/// The first line of a suite's output that reports a failure, trimmed and bounded.
pub fn first_fail_line(out: &str) -> Option<String> {
    let l = out.lines().map(str::trim).find(|l| {
        l.contains("-RED: SIGNAL ")
            || l.contains("-RED: TIMEOUT ")
            || l.contains("-RED: BUILD ")
            || l.starts_with("FAIL")
            || l.contains("FAIL:")
            || l.starts_with("not ok")
    })?;
    Some(l.chars().take(300).collect())
}

/// The line of `suite`'s output in the round's results that says what failed, for an ejection's reason.
pub fn suite_first_fail(results_dir: &Path, pass: Option<&Path>, suite: &str) -> Option<String> {
    let (_, text) = red_suite_steps(results_dir, pass, &[suite.to_string()]).pop()?;
    if spira_config::ejection::is_fence_red(suite) {
        return Some(spira_config::ejection::fence_failure(&text));
    }
    first_fail_line(&text)
}

/// Copies the round VM's results (every suite's `.out` and `.result`, nested run directories
/// included) into `<run>/rounds/<batch>.results`, where a red round's Concierge and
/// attribution step read them. Returns that directory.
pub fn keep_round_results(
    run: &Path,
    batch: &str,
    from: &Path,
    prune: Option<&RoundsPrune>,
) -> PathBuf {
    if let Some(p) = prune {
        p.retention.prune_rounds(
            "batcher",
            &run.join("rounds"),
            &p.scope,
            spira_config::vtime::now_epoch(),
        );
    }
    spira_config::red_pass::keep(
        &round_results_dir(run, batch),
        &spira_config::red_pass::dir(&run.join("rounds"), batch),
    );
    let _ = fs::remove_dir_all(round_results_dir(run, batch));
    overlay_round_results(run, batch, from)
}

/// Keeps the pass an attribution follows as the batch's results. A pass already kept there
/// stays as it is: `keep_round_results` empties the destination before it copies.
pub fn keep_attributed_pass(run: &Path, batch: &str, pass: &Path, prune: Option<&RoundsPrune>) {
    let kept = round_results_dir(run, batch);
    let same = pass == kept
        || matches!((pass.canonicalize(), kept.canonicalize()), (Ok(a), Ok(b)) if a == b);
    if !same {
        keep_round_results(run, batch, pass, prune);
    }
}

/// What a write of a round's kept results may prune from `<run>/rounds`.
pub struct RoundsPrune {
    pub scope: RoundsScope,
    pub retention: spira_config::results_retention::Retention,
}

/// The prune for a write of `batch`'s results, over every registered repository.
pub fn rounds_prune(env: &Env, batch: &str) -> RoundsPrune {
    rounds_prune_over(env, &registry(env), batch)
}

fn rounds_prune_over(
    env: &Env,
    registry: &spira_config::repos::Registry,
    batch: &str,
) -> RoundsPrune {
    let mut scope = RoundsScope::read(registry, &mut |repo| {
        Ok(open_rounds_named(env, repo)?
            .into_iter()
            .map(|r| r.id)
            .collect())
    });
    scope.writing.push(batch.to_string());
    RoundsPrune {
        scope,
        retention: env.results_retention,
    }
}

/// Copies `from` into the round's kept results without removing what is already there; a file
/// of the same name is overwritten, so a re-run suite's newer output replaces the pass's.
pub fn overlay_round_results(run: &Path, batch: &str, from: &Path) -> PathBuf {
    let to = round_results_dir(run, batch);
    fn copy(from: &Path, to: &Path) {
        if fs::create_dir_all(to).is_err() {
            return;
        }
        for e in fs::read_dir(from).into_iter().flatten().flatten() {
            let (src, dst) = (e.path(), to.join(e.file_name()));
            if src.is_dir() {
                copy(&src, &dst);
            } else {
                let _ = fs::copy(&src, &dst);
            }
        }
    }
    copy(from, &to);
    if !to.is_dir() {
        eprintln!(
            "batcher: could not keep the round's results from {} at {}",
            from.display(),
            to.display()
        );
    }
    to
}

/// The end of an attribution: with a pass behind it the pass's kept output stays and the
/// attribution's is laid over it; without one the attribution's output replaces the kept dir.
pub fn keep_attribution_results(
    run: &Path,
    batch: &str,
    from: &Path,
    after_pass: bool,
    prune: Option<&RoundsPrune>,
) -> PathBuf {
    if after_pass {
        overlay_round_results(run, batch, from)
    } else {
        keep_round_results(run, batch, from, prune)
    }
}

/// Puts the deny list an attribution ended with, flip rows included, in the round's kept results,
/// where the round's next certify reads it.
pub fn keep_attribution_deny_list(run: &Path, batch: &str, evidence: &Path) -> Result<(), String> {
    let file = crate::vm::DenySnapshot::FILE;
    let text = fs::read_to_string(evidence.join(file))
        .map_err(|e| format!("{}: {e}", evidence.join(file).display()))?;
    let kept = round_results_dir(run, batch);
    fs::create_dir_all(&kept).map_err(|e| format!("{}: {e}", kept.display()))?;
    let (tmp, to) = (kept.join(format!("{file}.tmp")), kept.join(file));
    fs::write(&tmp, text)
        .and_then(|()| fs::rename(&tmp, &to))
        .map_err(|e| format!("{}: {e}", to.display()))
}

/// Where a batchless pass keeps its red test output, beside its evidence.
pub const RED_PASS_DIR: &str = "red-pass";

/// Copies the red test phases' output of `pass` into `to`, which a later pass of the batch
/// does not overwrite; the dir when it holds any, else None.
pub fn keep_red_test_output(pass: &Path, to: &Path) -> Option<PathBuf> {
    spira_config::red_pass::copy_red(pass, to)
}

/// Keeps the red output of `pass` in the round's record under `<run>/rounds`, named by `batch`; without a
/// batch, beside `evidence`.
pub fn keep_red_pass(
    run: &Path,
    batch: Option<&str>,
    pass: &Path,
    evidence: &Path,
) -> Option<PathBuf> {
    match batch {
        Some(b) => {
            spira_config::red_pass::keep(pass, &spira_config::red_pass::dir(&run.join("rounds"), b))
        }
        None => keep_red_test_output(pass, &evidence.parent()?.join(RED_PASS_DIR)),
    }
}

/// The bead-body line naming where a red's test output is kept.
pub fn red_output_line(kept: Option<&Path>) -> String {
    match kept {
        Some(d) => format!(
            "Red test output (each failing test's nextest block in *-failures.out): {}",
            d.display()
        ),
        None => {
            "Red test output: none — the round's local results hold no red test phase".to_string()
        }
    }
}

pub fn round_results_dir(run: &Path, batch: &str) -> PathBuf {
    run.join("rounds").join(format!("{batch}.results"))
}

/// The failed tests and failure excerpt of each red test phase (`unit.json`, `integration.json`)
/// in the round's results, read from that phase's own output.
fn red_test_results(results: &Path) -> Vec<(&'static str, serde_json::Value)> {
    [
        ("unit.json", "unit-tests"),
        ("integration.json", "integration-tests"),
    ]
    .into_iter()
    .filter_map(|(file, stage)| {
        let v = fs::read_to_string(results.join(file))
            .ok()
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())?;
        (v["verdict"] == "red").then_some((stage, v))
    })
    .collect()
}

/// What a red round's kept results name: each red suite, and under the test phases their failed
/// test ids.
pub fn red_named(run: &Path, batch: &str, suites: &[String]) -> String {
    let mut parts = vec![format!("red suites: {}", suites.join(", "))];
    for (stage, v) in red_test_results(&round_results_dir(run, batch)) {
        let failed: Vec<&str> = v["failed"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|n| n.as_str())
            .collect();
        if !failed.is_empty() {
            parts.push(format!("{stage} failed: {}", failed.join(", ")));
        }
    }
    parts.join("; ")
}

/// The reruns a mender asked of the round that its runner has answered, in request order.
pub fn probe_reruns(
    run: &Path,
    batch: &str,
) -> Vec<(
    lifecycle::mending::ProbeRequest,
    lifecycle::mending::ProbeAnswer,
)> {
    let Ok(entries) = fs::read_dir(run.join("rounds").join(format!("{batch}.probes"))) else {
        return Vec::new();
    };
    let mut asked: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "req"))
        .collect();
    asked.sort();
    asked
        .into_iter()
        .filter_map(|req| {
            let asked =
                lifecycle::mending::ProbeRequest::from_json(&fs::read_to_string(&req).ok()?)?;
            let answer = lifecycle::mending::ProbeAnswer::from_json(
                &fs::read_to_string(req.with_extension("ans")).ok()?,
            )
            .ok()?;
            Some((asked, answer))
        })
        .collect()
}

/// The kept output of the round's `workspace-build` step.
pub fn workspace_build_output(run: &Path, batch: &str) -> Option<String> {
    fs::read_to_string(round_results_dir(run, batch).join("workspace-build.out")).ok()
}

/// What `tip` changed against its merge-base with `base`, as `git diff` prints it.
pub fn member_diff(repo: &Path, base: &str, tip: &str) -> Option<String> {
    let git = |args: &[&str]| {
        let o = crate::gitport::output(
            spira_config::bounded::bounded("git")
                .arg("-C")
                .arg(repo)
                .args(args),
        )
        .ok()
        .filter(|o| o.status.success())?;
        Some(String::from_utf8_lossy(&o.stdout).into_owned())
    };
    let mb = git(&["merge-base", base, tip])?;
    git(&["diff", mb.trim(), tip])
}

fn test_phase_evidence(results: &Path) -> Vec<String> {
    let mut lines = Vec::new();
    for (stage, v) in red_test_results(results) {
        for l in v["long_running"].as_array().into_iter().flatten() {
            let end = match l["end"].as_str() {
                Some("unfinished") => "did not finish".to_string(),
                e => format!("then {}", e.unwrap_or("?")),
            };
            lines.push(format!(
                "{} ran over {} s, {end}",
                l["test"].as_str().unwrap_or("?"),
                l["over_secs"]
            ));
        }
        let names: Vec<&str> = v["failed"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|n| n.as_str())
            .collect();
        if !names.is_empty() {
            lines.push(format!("{stage} failed: {}", names.join(", ")));
        }
        if let Some((_, text)) = red_suite_steps(results, None, &[stage.to_string()]).pop() {
            lines.push(format!(
                "{stage}:\n{}",
                spira_config::sendback::failure_excerpt(&text)
            ));
        }
    }
    lines
}

/// The first `<stage> failed: <names>` line of the newest kept round results under `run`, with
/// the panic line the failure excerpt holds, if any.
pub fn red_test_line(run: &Path) -> Option<String> {
    let newest = fs::read_dir(run.join("rounds"))
        .ok()?
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".results"))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .max()?
        .1;
    let lines = test_phase_evidence(&newest);
    let failed = lines.iter().find(|l| l.contains(" failed: "))?.clone();
    let panic = lines
        .iter()
        .flat_map(|l| l.lines())
        .map(str::trim)
        .find(|l| l.contains("panicked at"));
    Some(panic.map_or(failed.clone(), |p| format!("{failed}; {p}")))
}

/// The failing tests' names and each red suite's first FAIL line, kept under the send-back
/// store, which the next pass's wipe of the round's results does not reach. Returns the kept
/// path, or why nothing was kept.
pub fn keep_eject_evidence(
    run: &Path,
    batch: &str,
    headline: &str,
    reds: &[String],
    days: u32,
) -> Result<(PathBuf, String), String> {
    let results = round_results_dir(run, batch);
    let mut lines: Vec<String> = reds
        .iter()
        .map(|s| {
            let line = suite_first_fail(&results, None, s);
            format!(
                "{s}: {}",
                line.unwrap_or_else(|| "(no FAIL line in its output)".into())
            )
        })
        .collect();
    lines.extend(test_phase_evidence(&results));
    let body = lines.join("\n");
    let at = spira_config::sendback::keep_text(
        run,
        "red",
        "red-evidence",
        &format!("{headline}\n{body}\n"),
        days,
    )?;
    Ok((at, body))
}

/// Keeps a red round's evidence (see [`keep_eject_evidence`]) and appends its lines to `why`, naming
/// where it is kept (law-a-failure-carries-its-own-explanation).
pub fn keep_red_evidence(
    run: &Path,
    batch: &str,
    why: &str,
    reds: &[String],
    days: Result<u32, String>,
) -> String {
    if reds.is_empty() || batch.is_empty() {
        return why.to_string();
    }
    named_evidence(
        why,
        days.and_then(|d| keep_eject_evidence(run, batch, why, reds, d)),
    )
}

fn keep_ejected_red(env: &Env, batch: &str, reason: &str, suites: &[String]) -> String {
    keep_red_evidence(
        &env.run,
        batch,
        reason,
        suites,
        spira_config::process::cfg_parse::<u32>("SPIRA_SENDBACK_KEEP_DAYS"),
    )
}

fn named_evidence(why: &str, kept: Result<(PathBuf, String), String>) -> String {
    match kept {
        Ok((p, body)) => {
            // The reason is published to every subscriber; the traces stay in the file.
            let body: Vec<&str> = body
                .lines()
                .filter(|l| {
                    !l.trim_start()
                        .starts_with(spira_config::unit_tier::STALL_CAPTURE_TAG)
                })
                .collect();
            format!("{why}\n{}\nevidence kept: {}", body.join("\n"), p.display())
        }
        Err(e) => format!("{why}\nevidence not kept: {e}"),
    }
}

/// The incident key for a local red: a bounded identity plus a short hash of the full reason,
/// because external_ref is a fixed-width column and the reason carries command and error text.
pub fn local_red_ref(repo: &str, suites: &[String], reason: &str) -> String {
    let kind: String = reason
        .split_whitespace()
        .next()
        .unwrap_or("")
        .chars()
        .take(40)
        .collect();
    let hash = reason.bytes().fold(0xcbf29ce484222325u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x100000001b3)
    });
    let suites: String = suites.join(",").chars().take(60).collect();
    format!(
        "basefail-local:{repo}:{suites}:{kind}:{:08x}",
        hash & 0xffff_ffff
    )
}

/// File an incident for a local red the round could not resolve mechanically: a suite red
/// against the base itself, or (defensively) a red attribute.sh could not attribute to
/// anyone. Filed through incident.sh's own dedupe/spool contract, never `bd create` directly,
/// so a flapping base red files one bead and bumps a recurrence rather than one per round.
pub fn file_local_red_incident(
    env: &Env,
    repo: &Repo,
    suites: &[String],
    round_branch: &str,
    evidence: &str,
    reason: &str,
) -> Result<String, String> {
    let title = format!(
        "{}: local round red ({reason}) on {} — nothing can land",
        repo.name,
        suites.join(",")
    );
    let body = batcher::core::base_fail_body(&repo.name, round_branch, suites, evidence);
    let tmp_dir = env.run.join("tmp");
    fs::create_dir_all(&tmp_dir).map_err(|e| format!("{}: {e}", tmp_dir.display()))?;
    let tmp = tmp_dir.join(format!("local-red-{}-{}.txt", repo.name, now()));
    fs::write(&tmp, &body).map_err(|e| format!("{}: {e}", tmp.display()))?;
    let out = run(
        // FORK-EDGE: needs an incident library filing entry that takes the per-call SPIRA_INCIDENT_* fields; intake::file_payload reads them from the process environment only
        Command::new("incident.sh")
            .arg("file")
            .arg(&title)
            .arg(&tmp)
            .env("SPIRA_INCIDENT_TYPE", "bug")
            .env("SPIRA_INCIDENT_PRIORITY", "1")
            .env("SPIRA_INCIDENT_ACTOR", "batcher")
            .env("SPIRA_INCIDENT_REPO", &repo.name)
            .env(
                "SPIRA_INCIDENT_REF",
                local_red_ref(&repo.name, suites, reason),
            )
            .env("SPIRA_INCIDENT_CAUSE", local_red_cause(reason)),
        "incident.sh file",
    );
    let _ = fs::remove_file(&tmp);
    let out = out?;
    filed_id(&out)
}

/// A round landed green at `head`: the repo's open local-red incidents are over, and
/// incident.sh closes them naming it. A failure is said, never blocks the landing.
pub fn close_superseded_reds(repo: &Repo, round: &str, head: &str) {
    // FORK-EDGE: needs an incident library entry that closes a repo's local reds; only the incident binary reads the incident store for this
    let mut cmd = Command::new("incident.sh");
    cmd.args(["supersede-red", &repo.name, head, round]);
    match run(&mut cmd, "incident.sh supersede-red") {
        Ok(said) => println!("batcher {}: {}", repo.name, said.trim()),
        Err(e) => eprintln!(
            "batcher {}: could not close the superseded local reds: {e}",
            repo.name
        ),
    }
}

/// The distinct beads the test registry's rows name.
pub fn registry_row_beads(env: &Env) -> Result<Vec<String>, String> {
    let bin = env
        .test_registry_bin
        .as_ref()
        .ok_or("no test-registry configured")?;
    spira_config::git_refs::held_registry(&format!("row-beads:{}", bin.display()), || {
        registry_row_beads_read(env, bin)
    })
}

fn registry_row_beads_read(env: &Env, bin: &Path) -> Result<Vec<String>, String> {
    // FORK-EDGE: machine leg test-registry (list --json: the registry's rows are read only through its binary)
    let out = crate::gitport::output(
        spira_config::bounded::bounded(bin)
            .args(["list", "--json"])
            .env("SPIRA_HOME", &env.home)
            .stdin(Stdio::null()),
    )
    .map_err(|e| format!("{} list: {e}", bin.display()))?;
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout).trim(),
        String::from_utf8_lossy(&out.stderr).trim()
    );
    if !out.status.success() {
        return Err(format!(
            "{} list --json exited {}: {said}",
            bin.display(),
            out.status.code().unwrap_or(-1)
        ));
    }
    let body: serde_json::Value = serde_json::from_slice(&out.stdout)
        .map_err(|e| format!("{} list --json: unparsed reply: {e}", bin.display()))?;
    let rows = body
        .get("rows")
        .and_then(|r| r.as_array())
        .ok_or_else(|| format!("{} list --json: no rows in {said}", bin.display()))?;
    let mut beads: Vec<String> = rows
        .iter()
        .filter_map(|r| r.get("bead").and_then(|b| b.as_str()))
        .filter(|b| !b.is_empty() && *b != "-")
        .map(String::from)
        .collect();
    beads.sort();
    beads.dedup();
    Ok(beads)
}

/// `test-registry clear-landed` for `beads`: the registry rows naming them are over. Returns the cleared test ids.
pub fn clear_landed_rows(env: &Env, beads: &[String]) -> Result<Vec<String>, String> {
    let bin = env
        .test_registry_bin
        .as_ref()
        .ok_or("no test-registry configured")?;
    // FORK-EDGE: machine leg test-registry (clear-landed: the row delete and its history row are one transaction only the registry's binary makes)
    let mut cmd = spira_config::bounded::bounded(bin);
    cmd.arg("clear-landed");
    for b in beads {
        cmd.args(["--bead", b]);
    }
    let out = crate::gitport::output(
        cmd.args(["--actor", "batcher"])
            .env("SPIRA_HOME", &env.home)
            .stdin(Stdio::null()),
    )
    .map_err(|e| format!("{} clear-landed: {e}", bin.display()))?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(String::from)
            .collect());
    }
    Err(format!(
        "{} clear-landed exited {}: {}{}",
        bin.display(),
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).trim(),
        String::from_utf8_lossy(&out.stderr).trim()
    ))
}

fn local_red_cause(reason: &str) -> &'static str {
    if reason == spira_config::host_disk::CAUSE {
        spira_config::host_disk::CAUSE
    } else {
        "local-round-red"
    }
}

/// File an incident for a landing whose release was not activated. The members landed, so
/// nothing is filed against them.
pub fn file_deploy_fault_incident(env: &Env, repo: &Repo, head: &str) -> Result<String, String> {
    let title = format!(
        "{}: landed {head} but its release was not activated",
        repo.name
    );
    let body = format!(
        "queue land-local exited {LAND_DEPLOY_FAULT_EXIT} for {head}: the landing is recorded and every member is LANDED, but the release build, verify or activate failed and `current` was not moved. See the queue land-local stderr in the batcher log. Fix the release path; do not reopen the members."
    );
    let tmp_dir = env.run.join("tmp");
    fs::create_dir_all(&tmp_dir).map_err(|e| format!("{}: {e}", tmp_dir.display()))?;
    let tmp = tmp_dir.join(format!("deploy-fault-{}-{}.txt", repo.name, now()));
    fs::write(&tmp, &body).map_err(|e| format!("{}: {e}", tmp.display()))?;
    let out = run(
        // FORK-EDGE: needs an incident library filing entry that takes the per-call SPIRA_INCIDENT_* fields; intake::file_payload reads them from the process environment only
        Command::new("incident.sh")
            .arg("file")
            .arg(&title)
            .arg(&tmp)
            .env("SPIRA_INCIDENT_TYPE", "bug")
            .env("SPIRA_INCIDENT_PRIORITY", "1")
            .env("SPIRA_INCIDENT_ACTOR", "batcher")
            .env("SPIRA_INCIDENT_REPO", &repo.name)
            .env(
                "SPIRA_INCIDENT_REF",
                format!("land-deploy-fault:{}:{head}", repo.name),
            )
            .env("SPIRA_INCIDENT_CAUSE", "land-deploy-fault"),
        "incident.sh file",
    );
    let _ = fs::remove_file(&tmp);
    let out = out?;
    filed_id(&out)
}

/// The bead `incident file` answered with in `id`; an answer naming none filed nothing.
fn filed_id(out: &str) -> Result<String, String> {
    let answer: serde_json::Value = serde_json::from_str(out.trim())
        .map_err(|e| format!("incident.sh file: answer is not JSON ({e})"))?;
    answer
        .get("id")
        .and_then(serde_json::Value::as_str)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
        .ok_or_else(|| format!("incident.sh file: no item was filed: {}", out.trim()))
}

/// Folds the round tree's `config-delta.d` fragments into `config-delta.toml` as one commit,
/// so the folded base lands with the round and the directory does not grow. Any failure puts
/// the delta files back as the round merged them: a half-folded tree must not be tested.
/// Returns the sha of the commit it made, or none when there was nothing to fold.
pub fn fold_config_delta(
    env: &Env,
    wt: &Path,
    members: &[Member],
) -> Result<Option<String>, String> {
    let git = |args: &[&str]| {
        run(
            spira_config::bounded::bounded("git")
                .arg("-C")
                .arg(wt)
                .args([
                    "-c",
                    &format!("user.name={}", env.git_name),
                    "-c",
                    &format!("user.email={}", env.git_email),
                ])
                .args(args),
            "git",
        )
    };
    let fold = || -> Result<Option<String>, String> {
        let folded = spira_config::delta::fold_fragments(&wt.join("spira"))?;
        if folded.is_empty() {
            return Ok(None);
        }
        git(&["add", "-A", "--", CONFIG_DELTA, CONFIG_DELTA_DIR])?;
        let ids: Vec<&str> = members.iter().map(|m| m.id.as_str()).collect();
        git(&[
            "commit",
            "-q",
            "-m",
            &format!(
                "round: fold {} config delta fragment(s) into {CONFIG_DELTA}\n\nMembers: {}\n",
                folded.len(),
                ids.join(" ")
            ),
        ])?;
        Ok(Some(git(&["rev-parse", "HEAD"])?.trim().to_string()))
    };
    fold().inspect_err(|_| {
        let _ = git(&["reset", "-q", "--hard", "HEAD"]);
    })
}

/// Repairs the integration breaks that are mechanical, on the round tree, as one commit
/// naming every member: a stale test-plan matrix is regenerated and a newly added spira
/// script is made executable. Returns what it fixed (empty means the tree was left untouched)
/// and the sha of the commit it made.
pub fn integration_fix(
    env: &Env,
    wt: &Path,
    base_sha: &str,
    members: &[Member],
) -> Result<(Vec<&'static str>, Option<String>), String> {
    let git = |args: &[&str]| {
        run(
            spira_config::bounded::bounded("git")
                .arg("-C")
                .arg(wt)
                .args(args),
            "git",
        )
    };
    let mut fixes = Vec::new();

    let added = git(&["diff", "--name-only", "--diff-filter=A", base_sha, "HEAD"])?;
    for path in added
        .lines()
        .filter(|p| p.starts_with("spira/") && p.ends_with(".sh"))
    {
        let staged = git(&["ls-files", "-s", "--", path])?;
        if staged.starts_with("100644") {
            git(&["update-index", "--chmod=+x", "--", path])?;
            if !fixes.contains(&"chmod +x new scripts") {
                fixes.push("chmod +x new scripts");
            }
        }
    }

    if wt.join(round_reads::PLAN_MATRIX).is_file() {
        // batch-job: runs a gate, build or forge script that takes as long as its work
        // FORK-EDGE: the round tree's own plan-matrix.sh (that tree's version, not the release's)
        run(
            Command::new("bash")
                .arg(wt.join(round_reads::PLAN_MATRIX))
                .current_dir(wt),
            "plan-matrix.sh",
        )?;
        if !git(&["status", "--porcelain", "--", "docs/test-plan"])?
            .trim()
            .is_empty()
        {
            git(&["add", "--", "docs/test-plan"])?;
            fixes.push("regenerate the test-plan matrix");
        }
    }

    if fixes.is_empty() {
        return Ok((fixes, None));
    }
    let ids: Vec<String> = members.iter().map(|m| m.id.clone()).collect();
    let msg = batcher::core::integration_fix_message(&fixes, &ids);
    let mut c = spira_config::bounded::bounded("git");
    c.arg("-C").arg(wt).args([
        "-c",
        &format!("user.name={}", env.git_name),
        "-c",
        &format!("user.email={}", env.git_email),
    ]);
    c.args(["commit", "-q", "-F", "-"])
        .stdin(std::process::Stdio::piped());
    let (mut child, fed) = crate::gitport::start_fed(&mut c, msg.as_bytes())
        .map_err(|e| format!("git commit: {e}"))?;
    fed.map_err(|e| e.to_string())?;
    if !child.wait().map_err(|e| e.to_string())?.success() {
        return Err("git commit of the integration fix failed".into());
    }
    let sha = git(&["rev-parse", "HEAD"])?.trim().to_string();
    Ok((fixes, Some(sha)))
}

/// The verdict of a round that ejected every member it had: nothing is red any longer, so the
/// rounds loop owes a re-cut, not a pause.
pub const RECUT_VERDICT: &str = "recut";

/// The last local corpus verdict for this repo's round — read by queue's own open-batch so
/// a hand-invoked cut never sends a round CI would only reject (law-a-round-takes-certified-
/// tips). Best-effort like every other queue-dir write here: a failure to record it leaves
/// open-batch with nothing to refuse on, never blocks the round itself.
pub fn write_local_verdict(env: &Env, repo: &str, verdict: &str, detail: &str) {
    let dir = env.queue_dir.join(repo);
    if fs::create_dir_all(&dir).is_err() {
        return;
    }
    let p = dir.join("local-verdict");
    let tmp = p.with_extension("tmp");
    let body = format!("verdict={verdict}\nat={}\ndetail={detail}\n", now());
    if fs::write(&tmp, body).is_ok() {
        let _ = fs::rename(&tmp, &p);
    }
}

// ---------------------------------------------------------------------------------------
// The forge seam: open a PR, exactly as batch.sh's own pr-create call.
// ---------------------------------------------------------------------------------------

/// The PR body's screenshot section: every PNG a member bead's shots directory holds at the member's
/// tip, linked through Loom when its address is known. Empty when no member has any.
pub fn shots_section(run: &Path, loom_addr: Option<&str>, members: &[(String, String)]) -> String {
    let mut lines = Vec::new();
    for (bead, tip) in members {
        let Ok(rd) = fs::read_dir(run.join("shots").join(bead).join(tip)) else {
            continue;
        };
        let mut names: Vec<String> = rd
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| n.ends_with(".png"))
            .collect();
        names.sort();
        for n in names {
            let path = format!("{}/{bead}/{tip}/{n}", system_paths::guest::SHOTS);
            lines.push(match loom_addr {
                Some(a) => format!("- {bead} {n}: http://{a}{path}"),
                None => format!("- {bead} {n}: {path}"),
            });
        }
    }
    if lines.is_empty() {
        return String::new();
    }
    format!("\nScreenshots:\n{}\n", lines.join("\n"))
}

/// The batch PR body's screenshot section: `testenv shots --batch` captures the pages the batch's
/// frontend changes name, before and after, and the section links them. A failed capture is logged
/// and becomes a `capture failed: <reason>` line; nothing here can fail the batch.
pub fn batch_shots_section(
    testenv_bin: &Path,
    run_dir: &Path,
    loom_addr: Option<&str>,
    repo: &str,
    base: &str,
    head: &str,
) -> String {
    // FORK-EDGE: machine leg testenv (shots)
    let mut cmd = Command::new("timeout");
    cmd.arg("1500")
        .arg(testenv_bin)
        .args(["shots", "--batch", repo, base, head]);
    if let Err(e) = run(&mut cmd, "testenv shots --batch") {
        eprintln!("batcher {repo}: screenshot capture failed: {e}");
        let reason = e
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("no output")
            .trim()
            .to_string();
        return format!("\ncapture failed: {reason}\n");
    }
    let pairs = [
        ("batch-before".to_string(), base.to_string()),
        ("batch-after".to_string(), head.to_string()),
    ];
    shots_section(run_dir, loom_addr, &pairs)
}

/// One forge verb: the default forge (`forge`) through its library in this process, `gh` its only
/// child; a configured SPIRA_FORGE path is a fixture's stand-in, run with bash as batch.sh did.
fn forge_run(repo: &Repo, verb: &str, args: &[&str]) -> Result<forge::client::Reply, String> {
    match forge::client::route_of(&repo.forge) {
        forge::client::Route::InProcess => Ok(forge::client::call(verb, &repo.path, args, None)),
        forge::client::Route::Program(script) => {
            // FORK-EDGE: fixture stand-in — a declared SPIRA_FORGE script (suites only; production holds `forge`)
            let o = crate::gitport::output(
                spira_config::bounded::bounded("bash")
                    .arg(&script)
                    .arg(verb)
                    .arg(&repo.path)
                    .args(args)
                    .stdin(std::process::Stdio::null()),
            )
            .map_err(|e| format!("forge {verb}: {e}"))?;
            Ok(forge::client::Reply {
                code: o.status.code().unwrap_or(-1),
                out: String::from_utf8_lossy(&o.stdout).into_owned(),
                err: String::from_utf8_lossy(&o.stderr).into_owned(),
            })
        }
    }
}

pub fn forge_pr_comment(repo: &Repo, pr: &str, body: &str) -> Result<(), String> {
    let r = forge_run(repo, "pr-comment", &[pr, body])?;
    if r.ok() {
        Ok(())
    } else {
        Err(format!(
            "forge pr-comment {pr} exited {}: {}",
            r.code,
            format!("{}{}", r.out, r.err).trim()
        ))
    }
}

/// The reconciler: arms every open batch PR found without auto-merge.
pub fn forge_arm_queue(repo: &Repo) -> Result<(), String> {
    armed(&repo.name, forge_run(repo, "pr-arm-queue", &["merge"])?)
}

fn armed(repo: &str, r: forge::client::Reply) -> Result<(), String> {
    for l in r.out.lines() {
        println!("batcher {repo}: forge {l}");
    }
    if r.ok() {
        Ok(())
    } else {
        Err(format!("forge pr-arm-queue exited {}", r.code))
    }
}

// ---------------------------------------------------------------------------------------
// queue.local's own terminal step (sp-828tp): fast-forward the local landing ref, package and
// activate the round's own built corpus, mark every member LANDED and close its bead —
// all of it the `queue round` verbs' own contract, never re-derived here.
// ---------------------------------------------------------------------------------------

/// One `queue round <verb>` run. The batcher holds the repo's queue lock for the whole cut, so
/// every verb is told the caller holds it.
pub struct VerbRun {
    pub code: Option<i32>,
    pub out: String,
    pub err: String,
}

/// One `queue <args…>` run, `stdin` on its stdin and `vars` in its environment, told the caller
/// holds the repo's queue lock.
fn queue_verb(
    env: &Env,
    args: &[&str],
    stdin: &str,
    vars: &[(&str, &str)],
) -> Result<VerbRun, String> {
    queue_verb_pid(env, args, stdin, vars, None)
}

/// [`queue_verb`], leaving the child's pid in `pid` once it is started.
fn queue_verb_pid(
    env: &Env,
    args: &[&str],
    stdin: &str,
    vars: &[(&str, &str)],
    pid: Option<&AtomicU32>,
) -> Result<VerbRun, String> {
    // batch-job: this runs whatever its caller names, as long as that takes
    // FORK-EDGE: machine leg queue (batch open/round verbs — the batcher's writes through the queue)
    let mut cmd = Command::new(&env.queue_bin);
    cmd.args(args).envs(vars.iter().copied());
    cmd.env("SPIRA_QUEUE_LOCK_HELD", "1");
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let what = format!(
        "queue {}",
        args.iter().take(2).copied().collect::<Vec<_>>().join(" ")
    );
    let (child, fed) = crate::gitport::start_fed(&mut cmd, stdin.as_bytes())
        .map_err(|e| format!("{what}: {e}"))?;
    if let Some(pid) = pid {
        pid.store(child.id(), Ordering::SeqCst);
    }
    match fed {
        Err(e) if e.kind() != std::io::ErrorKind::BrokenPipe => {
            return Err(format!("{what}: stdin: {e}"));
        }
        _ => {}
    }
    let o = child
        .wait_with_output()
        .map_err(|e| format!("{what}: {e}"))?;
    Ok(VerbRun {
        code: o.status.code(),
        out: String::from_utf8_lossy(&o.stdout).to_string(),
        err: String::from_utf8_lossy(&o.stderr).to_string(),
    })
}

fn round_verb(env: &Env, args: &[&str], stdin: &str) -> Result<VerbRun, String> {
    round_verb_with(env, args, stdin, &[], None)
}

/// The round verbs that name who acts on the round (`queue round <verb> --by <actor>`).
const ACTED_VERBS: [&str; 6] = ["open", "certify", "eject", "land", "abandon", "promote"];

/// The whole argv after `queue` for a round verb: the batcher acts, so it says so.
pub fn round_argv(args: &[&str]) -> Vec<String> {
    let mut all: Vec<String> = std::iter::once("round")
        .chain(args.iter().copied())
        .map(String::from)
        .collect();
    if args.first().is_some_and(|v| ACTED_VERBS.contains(v)) && !args.contains(&"--by") {
        all.extend(["--by".to_string(), BATCHER_ACTOR.to_string()]);
    }
    all
}

fn round_verb_with(
    env: &Env,
    args: &[&str],
    stdin: &str,
    vars: &[(&str, &str)],
    pid: Option<&AtomicU32>,
) -> Result<VerbRun, String> {
    let all = round_argv(args);
    let all: Vec<&str> = all.iter().map(String::as_str).collect();
    let run = queue_verb_pid(env, &all, stdin, vars, pid)?;
    if !run.out.is_empty() {
        print!("{}", run.out);
    }
    if !run.err.is_empty() {
        eprint!("{}", run.err);
    }
    Ok(run)
}

fn verb_value(out: &str, key: &str) -> Option<String> {
    out.lines().find_map(|l| {
        l.strip_prefix(key)
            .and_then(|v| v.strip_prefix('='))
            .map(|v| v.trim().to_string())
    })
}

fn verb_failed(what: &str, run: &VerbRun) -> String {
    format!(
        "{what} exited {}: {}",
        run.code.map_or("by signal".to_string(), |c| c.to_string()),
        refusal_line(&run.err)
    )
}

/// The error of an eject that did not go through: a held one as it came, anything else naming its
/// member and round.
pub fn eject_failure(id: &str, batch: &str, e: String) -> String {
    if HeldEject::parse(&e).is_some() {
        return e;
    }
    format!("eject of {id} from {batch} refused: {e}")
}

/// The error of a step ahead of an eject, which was therefore never asked for.
pub fn eject_unissued(id: &str, batch: &str, step: &str, e: &str) -> String {
    format!("eject of {id} from {batch} not issued: {step}: {e}")
}

/// An eject's refusal with all of its stderr: the round pause is where it is read.
fn eject_refusal(run: &VerbRun) -> String {
    format!(
        "queue round eject exited {}: {}",
        run.code.map_or("by signal".to_string(), |c| c.to_string()),
        match run.err.trim() {
            "" => "(no stderr)",
            err => err,
        }
    )
}

/// `queue round open` for `members` in `wt`: the batch id, once the verb admitted and merged
/// exactly the members asked for. Any other outcome is an Err and, when a round was opened, it
/// is abandoned first — the batcher never works a round it did not name.
pub fn round_open(env: &Env, repo: &Repo, wt: &Path, members: &[Member]) -> Result<String, String> {
    match round_open_or_refused(env, repo, wt, members)? {
        OpenOutcome::Opened(batch) => Ok(batch),
        OpenOutcome::Refused(r, line) => Err(format!(
            "{line} (refused: {})",
            r.iter()
                .map(|r| format!("{} {}", r.id, r.kind))
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

/// One member a refused `queue round open` named as not admitted, from its typed stdout record
/// (`refused=<id> kind=<kind> [image=<tag> rev=<sha> of=<ids>] [executor=<adapter>] [again=next-cut] why=<line>`, `queue::ops::round::refused_record`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refused {
    pub id: String,
    pub kind: String,
    /// The testenv tag an `image-absent` refusal needs.
    pub image: Option<String>,
    /// The commit that image is built from.
    pub rev: Option<String>,
    /// The unlanded members whose changes make that image up.
    pub of: Vec<String>,
    /// The round executor that lacks that image, when the repository names one.
    pub executor: Option<String>,
    /// Out of this cut only, not remembered against the tip and base.
    pub again: bool,
    pub why: String,
}

/// Every typed refusal record in a `queue round open` stdout.
pub fn parse_refused(out: &str) -> Vec<Refused> {
    out.lines()
        .filter_map(|l| {
            let rest = l.strip_prefix("refused=")?;
            let (id, rest) = rest.split_once(" kind=")?;
            let (kind, why) = rest.split_once(" why=").unwrap_or((rest, ""));
            let (kind, again) = kind
                .split_once(" again=")
                .map_or((kind, false), |(k, _)| (k, true));
            let (kind, executor) = kind
                .split_once(" executor=")
                .map_or((kind, None), |(k, ex)| (k, Some(ex.trim().to_string())));
            let (kind, of) = kind
                .split_once(" of=")
                .map_or((kind, Vec::new()), |(k, ids)| {
                    (k, ids.trim().split(',').map(str::to_string).collect())
                });
            let (kind, rev) = kind
                .split_once(" rev=")
                .map_or((kind, None), |(k, sha)| (k, Some(sha.trim().to_string())));
            let (kind, image) = kind
                .split_once(" image=")
                .map_or((kind, None), |(k, tag)| (k, Some(tag.trim().to_string())));
            Some(Refused {
                image,
                rev,
                of,
                executor,
                again,
                id: id.trim().to_string(),
                kind: kind.trim().to_string(),
                why: why.trim().to_string(),
            })
        })
        .collect()
}

/// What `queue round open` came to: the batch it opened with exactly the named members, or the
/// members it refused (each named, with its kind) and the refusal's line, nothing opened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpenOutcome {
    Opened(String),
    Refused(Vec<Refused>, String),
}

/// [`round_open`], with a refusal that names its members returned as [`OpenOutcome::Refused`]
/// so the caller re-cuts without them instead of failing the cut.
pub fn round_open_or_refused(
    env: &Env,
    repo: &Repo,
    wt: &Path,
    members: &[Member],
) -> Result<OpenOutcome, String> {
    let text = members.iter().fold(String::new(), |mut acc, m| {
        acc.push_str(&format!("{}:{}\n", m.id, m.tip));
        acc
    });
    let wt_arg = wt.display().to_string();
    let run = round_verb(
        env,
        &[
            "open",
            &repo.name,
            "--members-file",
            "-",
            "--worktree",
            &wt_arg,
        ],
        &text,
    )?;
    if run.code != Some(0) {
        let refused = parse_refused(&run.out);
        if refused.is_empty() {
            return Err(verb_failed("queue round open", &run));
        }
        return Ok(OpenOutcome::Refused(
            refused,
            verb_failed("queue round open", &run),
        ));
    }
    let batch = verb_value(&run.out, "batch").ok_or("queue round open named no batch")?;
    let opened: Vec<String> = verb_value(&run.out, "members")
        .unwrap_or_default()
        .split_whitespace()
        .map(|m| m.split(':').next().unwrap_or("").to_string())
        .collect();
    let wanted: Vec<String> = members.iter().map(|m| m.id.clone()).collect();
    if opened != wanted {
        round_abandon(
            env,
            repo,
            &batch,
            "the round opened with members other than the ones the batcher named",
            "members-differ",
        );
        return Err(format!(
            "queue round open admitted [{}], the batcher named [{}] — round {batch} abandoned",
            opened.join(" "),
            wanted.join(" ")
        ));
    }
    Ok(OpenOutcome::Opened(batch))
}

/// `queue round eject`: `owner` is a member whose own tip reddened `suites`; a collateral
/// member leaves uncharged. The batcher rebuilds the round tree itself, so the verb does not.
#[allow(clippy::too_many_arguments)]
pub fn round_eject(
    env: &Env,
    repo: &Repo,
    batch: &str,
    id: &str,
    suites: &[String],
    first_fails: &[(String, String)],
    owner: bool,
    resolution: Option<(&ResolutionPaths, Fault)>,
) -> Result<(), String> {
    let reason = eject_reason(id, suites, first_fails, owner, None, resolution);
    let reason = if owner {
        keep_ejected_red(env, batch, &reason, suites)
    } else {
        reason
    };
    let csv = if owner {
        suites.join(",")
    } else {
        String::new()
    };
    round_eject_with(env, repo, batch, id, &reason, &csv)
}

/// `round_eject` for the member a mender's return named: `lead` opens the reason and the member owns the red.
pub fn round_eject_returned(
    env: &Env,
    repo: &Repo,
    batch: &str,
    id: &str,
    suites: &[String],
    first_fails: &[(String, String)],
    lead: &str,
) -> Result<(), String> {
    let reason = eject_reason(id, suites, first_fails, true, Some(lead), None);
    let reason = keep_ejected_red(env, batch, &reason, suites);
    round_eject_with(env, repo, batch, id, &reason, &suites.join(","))
}

/// Opens the mender of `suite` on the round's running pass (`queue round failed`), as the pass's
/// own steps do for a red lint or fence.
pub fn round_failed(env: &Env, repo: &Repo, batch: &str, suite: &str) -> Result<(), String> {
    let run = round_verb(env, &["failed", batch, &repo.name, "--suite", suite], "")?;
    if run.code == Some(0) {
        Ok(())
    } else {
        Err(verb_failed(&format!("queue round failed {suite}"), &run))
    }
}

/// Reopens the settled row of `suite` and files its mender item afresh (`queue round reask`).
pub fn round_reask(env: &Env, repo: &Repo, batch: &str, suite: &str) -> Result<(), String> {
    let run = round_verb(env, &["reask", batch, &repo.name, "--suite", suite], "")?;
    if run.code == Some(0) {
        Ok(())
    } else {
        Err(verb_failed(&format!("queue round reask {suite}"), &run))
    }
}

pub fn returned_lead(suites: &[String], pass: u32, batch: &str, why: &str) -> String {
    format!(
        "Returned by the mender of {} in pass {pass} of {batch}: {why}",
        suites.join(", ")
    )
}

/// A mender's return leads with its diagnosis; any other ejection says which red it turned, and
/// for a member that entered the round at a resolution, whose lines the red is in.
pub fn eject_reason(
    id: &str,
    suites: &[String],
    first_fails: &[(String, String)],
    owner: bool,
    returned: Option<&str>,
    resolution: Option<(&ResolutionPaths, Fault)>,
) -> String {
    let fails: String = first_fails
        .iter()
        .map(|(s, l)| format!(" First FAIL, {s}: {l}"))
        .collect();
    match returned {
        Some(lead) => format!("{lead}{fails}"),
        None => format!(
            "Ejected by the merge queue's local attribution (pre-PR): spira/{id} {} red on: {}.{}{fails}",
            if owner { "turned" } else { "is stacked on a member that turned" },
            suites.join(", "),
            resolution.map(|(r, fault)| resolution_clause(r, fault)).unwrap_or_default(),
        ),
    }
}

fn resolution_clause(r: &ResolutionPaths, fault: Fault) -> String {
    format!(
        " It entered this round at resolution {} (conflict with {}); at fault: {}.",
        r.sha,
        r.onto_label,
        match fault {
            Fault::Resolution => "the resolution",
            Fault::Member => "the member's own commits",
        }
    )
}

/// Whether `tip` adds `path`, which `base_sha` lacks.
pub fn adds_path(dir: &Path, base_sha: &str, tip: &str, path: &str) -> bool {
    run(
        Command::new("git").arg("-C").arg(dir).args([
            "diff",
            "--name-only",
            "--diff-filter=A",
            &format!("{base_sha}...{tip}"),
            "--",
            path,
        ]),
        "git diff added paths",
    )
    .map_err(|e| eprintln!("batcher: cannot tell whether {tip} adds {path}: {e}"))
    .is_ok_and(|out| out.lines().any(|l| l == path))
}

/// The lines `tip` adds over `base_sha`, as `git diff` prints them.
pub fn added_lines(repo: &Repo, base_sha: &str, tip: &str) -> String {
    run(
        Command::new("git").arg("-C").arg(&repo.path).args([
            "diff",
            "-U0",
            &format!("{base_sha}...{tip}"),
        ]),
        "git diff added lines",
    )
    .unwrap_or_default()
    .lines()
    .filter(|l| l.starts_with('+') && !l.starts_with("+++"))
    .map(|l| format!("{l}\n"))
    .collect()
}

/// Members of `ids` whose lifecycle row carries a red gate verdict that bars its tip and whose gate has not passed, as `(id, tip, the row's mark)`.
pub fn gate_red_rows(env: &Env, ids: &[String]) -> Vec<(String, String, String)> {
    if handed(env).is_some() {
        return lc_rows_of(env, ids)
            .unwrap_or_default()
            .iter()
            .filter_map(|row| gate_red_of(row.get("bead_id")?.as_str()?, row))
            .collect();
    }
    ids.iter()
        .filter_map(|id| {
            let row =
                serde_json::from_str::<serde_json::Value>(&lcq(env, &["show", id]).ok()?).ok()?;
            gate_red_of(id, row.get("bead")?)
        })
        .collect()
}

/// The ejectable red mark on one lifecycle row: IN_DELIVERY, its own gate not passed (no gate key), and a reason that bars the tip, so a timeout, a no-rebase or a passed gate preempts nothing.
fn gate_red_of(id: &str, bead: &serde_json::Value) -> Option<(String, String, String)> {
    let field = |k: &str| bead.get(k).and_then(|v| v.as_str()).unwrap_or("");
    let mark = field("reason").strip_prefix(lifecycle::bead::GATE_RED_MARK)?;
    let gate_passed = bead.get("gate_key").is_some_and(|k| !k.is_null());
    (field("state") == "IN_DELIVERY" && !gate_passed && lifecycle::bead::mark_bars_tip(mark))
        .then(|| (id.to_string(), field("tip").to_string(), mark.to_string()))
}

/// Members of an open round whose lifecycle row carries a red gate verdict at the very tip the
/// round holds, as `(id, the row's mark)`: the gate already judged this tree red, so the round's
/// corpus need not rediscover it.
pub fn gate_red_marks(env: &Env, members: &[(String, String)]) -> Vec<(String, String)> {
    let ids: Vec<String> = members.iter().map(|(id, _)| id.clone()).collect();
    gate_red_rows(env, &ids)
        .into_iter()
        .filter(|(id, tip, _)| members.iter().any(|(m, t)| m == id && t == tip))
        .map(|(id, _, mark)| (id, mark))
        .collect()
}

/// `queue round eject` for a member the gate had already marked red while it sat in the round.
pub fn round_eject_gate_red(
    env: &Env,
    repo: &Repo,
    batch: &str,
    id: &str,
    mark: &str,
) -> Result<(), String> {
    let reason = format!(
        "Ejected from the round before its corpus ran: spira/{id}'s own gate went red at the tip the round holds ({mark}). The gate's whole output is kept under the gate-worker's output directory."
    );
    round_eject_with(env, repo, batch, id, &reason, "")
}

/// The lifecycle state in a `show` reply.
pub fn shown_state(reply: &str) -> Result<String, String> {
    let v: serde_json::Value =
        serde_json::from_str(reply).map_err(|e| format!("show: unparsed reply: {e}"))?;
    Ok(v.pointer("/bead/state")
        .and_then(|s| s.as_str())
        .unwrap_or("")
        .to_string())
}

/// Sends `id` back for a rebase and reads the state to see it is in rework before it leaves the round.
/// A round's member is IN_DELIVERY, where only `Returned` leads back to rework.
pub fn send_back_unmerged(env: &Env, id: &str, tip: &str) -> Result<(), String> {
    let row = spira_store::lc_state::parse_show(&lcq(env, &["show", id])?)?
        .ok_or_else(|| format!("show: {id} has no row"))?;
    let in_round = matches!(BeadState::from_str(&row.state), Some(BeadState::InDelivery));
    if in_round && row.tip.as_deref() == Some(tip) {
        let version = row.version.ok_or("show: no version")?;
        lc_returned(env, id, &version, ReturnedReason::BatchConflict)?;
    } else {
        lc_gate_red(env, id, tip, "no-rebase")?;
    }
    match shown_state(&lcq(env, &["show", id])?)?.as_str() {
        "REWORK" => Ok(()),
        other => Err(format!(
            "{id} is {other:?} after its send-back, not REWORK; it stays in the round"
        )),
    }
}

/// Takes out of the round, uncharged, a member whose conflict no mender resolved; its lifecycle row is already sent back.
pub fn round_eject_unmerged(
    env: &Env,
    repo: &Repo,
    batch: &str,
    id: &str,
    reason: &str,
) -> Result<(), String> {
    round_eject_with(env, repo, batch, id, reason, "")
}

/// The arguments after `queue round` for an eject; the reason comes on stdin. No csv names no
/// suite.
pub fn eject_args(batch: &str, repo: &str, id: &str, csv: &str) -> Vec<String> {
    let mut args: Vec<String> = [
        "eject",
        batch,
        id,
        repo,
        "--reason-file",
        "-",
        "--by",
        "batcher",
    ]
    .map(String::from)
    .to_vec();
    if !csv.is_empty() {
        args.extend(["--suites".to_string(), csv.to_string()]);
    }
    args
}

fn round_eject_with(
    env: &Env,
    repo: &Repo,
    batch: &str,
    id: &str,
    reason: &str,
    csv: &str,
) -> Result<(), String> {
    let args = eject_args(batch, &repo.name, id, csv);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let attempts = env.land_lock_attempts.max(1);
    let mut last = round_verb(env, &args, reason)?;
    for n in 1..attempts {
        if !lock_busy(last.code) {
            break;
        }
        println!(
            "batcher {}: queue round eject refused ({}) — retry {n}/{attempts}",
            repo.name,
            refusal_line(&last.err)
        );
        std::thread::sleep(env.land_lock_wait);
        last = round_verb(env, &args, reason)?;
    }
    eject_result(&last, id, reason, csv)
}

/// Must equal queue::ops::round::PASS_RUNNING: a pass of the round is running, nothing changed.
pub const QUEUE_PASS_RUNNING_EXIT: i32 = 79;

fn eject_result(run: &VerbRun, id: &str, reason: &str, csv: &str) -> Result<(), String> {
    match run.code {
        Some(0) => Ok(()),
        Some(QUEUE_PASS_RUNNING_EXIT) => {
            let held = HeldEject {
                id: id.into(),
                reason: reason.into(),
                csv: csv.into(),
                said: eject_refusal(run),
            };
            Err(format!(
                "{EJECT_HELD}{}",
                serde_json::to_string(&held).unwrap_or_default()
            ))
        }
        _ => Err(eject_refusal(run)),
    }
}

/// The eject a [`HeldEject`] stands for, issued again.
pub fn round_eject_held(
    env: &Env,
    repo: &Repo,
    batch: &str,
    held: &HeldEject,
) -> Result<(), String> {
    round_eject_with(env, repo, batch, &held.id, &held.reason, &held.csv)
}

/// `queue round certify`: with `Some((head, ran))` the batcher's own corpus ran `ran` suites green
/// on `head`, the round worktree's head, and the verb records that tree's GREEN; with `None` the
/// verb runs the repo's own CI entry on a round VM and judges the round itself.
pub fn round_certify(
    env: &Env,
    repo: &Repo,
    batch: &str,
    attest: Option<(&str, usize)>,
    rehead: Option<&str>,
) -> Certified {
    let ran = attest.map(|(_, n)| n.to_string());
    let mut args = vec!["certify", batch, repo.name.as_str()];
    if let (Some((head, _)), Some(ran)) = (attest, ran.as_deref()) {
        args.extend(["--attest", head, "--ran", ran]);
    }
    if let Some(h) = rehead {
        args.extend(["--rehead", h]);
    }
    let run = match round_verb(env, &args, "") {
        Ok(r) => r,
        Err(e) => return Certified::Failed(e.into()),
    };
    if run.code == Some(0) {
        return Certified::Green;
    }
    if let Some(output) = verb_value(&run.out, "red-output") {
        return Certified::Red { output };
    }
    let failed = verb_failed("queue round certify", &run);
    certify_refused(run.code, failed)
}

/// A live mender leaves the round open for the judge: abandoning it would discard its work.
fn certify_refused(code: Option<i32>, failed: String) -> Certified {
    match code {
        Some(CERTIFY_MENDER_RC) => Certified::Red { output: failed },
        _ => Certified::Failed(certify_failure(code, failed)),
    }
}

fn certify_failure(code: Option<i32>, failed: String) -> CutError {
    if matches!(code, Some(CERTIFY_ENV_RC | CERTIFY_LOST_RC)) {
        CutError::new(CutKind::Infra, failed)
    } else {
        failed.into()
    }
}

/// `queue round certify`'s exit code for an environment fault: no verdict on the round.
pub const CERTIFY_ENV_RC: i32 = 4;

/// `queue round certify`'s exit code when the round VM was lost mid-run: no verdict either.
pub const CERTIFY_LOST_RC: i32 = 75;

/// `queue round certify`'s exit code when a mender of the last pass is still working: no pass ran.
pub const CERTIFY_MENDER_RC: i32 = 81;

pub enum Certified {
    Green,
    /// The repository's own CI judged the round red; `output` is the file holding its output.
    Red {
        output: String,
    },
    Failed(CutError),
}

/// The members whose changed files the red output names; sole membership is not evidence.
pub fn implicated(output: &str, changed: &[(String, Vec<String>)]) -> Vec<String> {
    changed
        .iter()
        .filter(|(_, paths)| paths.iter().any(|p| output.contains(p.as_str())))
        .map(|(id, _)| id.clone())
        .collect()
}

/// The member ids the round record holds now, as `queue round status` reports them.
pub fn round_members(env: &Env, repo: &Repo, batch: &str) -> Result<Vec<String>, String> {
    let run = round_verb(env, &["status", &repo.name], "")?;
    if run.code != Some(0) {
        return Err(verb_failed("queue round status", &run));
    }
    members_of_batch(&run.out, batch)
        .ok_or_else(|| format!("queue round status names no open round {batch}"))
}

/// The member ids `queue round status` reports for `batch`, whichever of the open rounds it is:
/// the first is unprefixed, the rest are `round<n>_`.
fn members_of_batch(out: &str, batch: &str) -> Option<Vec<String>> {
    open_rounds_of(out)
        .into_iter()
        .find(|r| r.id == batch)
        .map(|r| r.members)
}

/// The id of the repo's open round, if `queue round status` reports one.
pub fn open_round_id(env: &Env, repo: &Repo) -> Result<Option<String>, String> {
    let run = round_verb(env, &["status", &repo.name], "")?;
    if run.code != Some(0) {
        return Err(verb_failed("queue round status", &run));
    }
    if verb_value(&run.out, "round").as_deref() != Some("open") {
        return Ok(None);
    }
    Ok(Some(
        open_rounds_of(&run.out)
            .into_iter()
            .next()
            .map(|r| r.id)
            .unwrap_or_default(),
    ))
}

/// One round `queue round status` lists as open.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OpenRound {
    pub id: String,
    /// The pull request number of a forge batch; none for a local round.
    pub forge_pr: Option<String>,
    pub members: Vec<String>,
    /// Each member's tip, in `members` order.
    pub tips: Vec<String>,
    pub head: String,
    /// The commit the queue built the round on, from the record's `base` key.
    pub base: String,
    pub worktree: String,
    pub phase: String,
    pub red: bool,
    /// The suites the queue recorded red for the round's pass, from the round record's `red` key.
    pub red_suites: Vec<String>,
    /// The beads `queue round eject` has taken out of the round, from the record's `ejected` key.
    pub ejected: Vec<String>,
    /// Who ejected each bead of `ejected`, in the same order, from the record's `ejected_by` key.
    pub ejected_by: Vec<String>,
    pub age_secs: u64,
    /// Since when (epoch seconds) and why the green round has waited on this host to land.
    pub host_wait: Option<(u64, String)>,
}

pub(crate) fn host_wait_of(why: &str, since: &str) -> Option<(u64, String)> {
    (!why.is_empty()).then(|| (since.parse().unwrap_or(0), why.to_string()))
}

/// The suite names of a round record's `red` value.
pub(crate) fn red_suites_of(red: &str) -> Vec<String> {
    red.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect()
}

/// The bead ids of a round record's `ejected` value: space-separated, as `queue round eject` writes it.
pub(crate) fn ejected_of(ejected: &str) -> Vec<String> {
    ejected.split_whitespace().map(String::from).collect()
}

/// `members` as `queue round status` writes them, `id:tip` apiece, split into ids and tips.
pub(crate) fn split_members(members: &str) -> (Vec<String>, Vec<String>) {
    members
        .split_whitespace()
        .map(|m| m.split_once(':').map_or((m, ""), |(i, t)| (i, t)))
        .map(|(i, t)| (i.to_string(), t.to_string()))
        .unzip()
}

/// Every open round of the repo, as `queue round status` lists them: the first is unprefixed,
/// the rest are `round<n>_`.
pub fn open_rounds(env: &Env, repo: &Repo) -> Result<Vec<OpenRound>, String> {
    open_rounds_named(env, &repo.name)
}

pub fn open_rounds_named(env: &Env, repo: &str) -> Result<Vec<OpenRound>, String> {
    if let Some(handed) = handed(env) {
        return handed.open_rounds(repo, spira_config::vtime::now_epoch());
    }
    if let Some(views) = store_view::shared() {
        let now = spira_config::vtime::now_epoch();
        return views
            .round_view(repo)
            .map_err(|e| format!("could not say: {e}"))
            .map(|v| {
                v.value
                    .rounds
                    .iter()
                    .map(|r| open_round_of(r, now))
                    .collect()
            });
    }
    let run = round_verb(env, &["status", repo], "")?;
    if run.code != Some(0) {
        return Err(verb_failed("queue round status", &run));
    }
    Ok(open_rounds_of(&run.out))
}

/// A round of the store's view as `queue round status` lists it.
pub fn open_round_of(r: &store_view::Round, now: u64) -> OpenRound {
    let get = |k: &str| r.record.get(k).unwrap_or_default();
    let (members, tips) = split_members(get("members"));
    OpenRound {
        id: r.record.id.clone(),
        forge_pr: r
            .record
            .get("forge.phase")
            .map(|_| get("pr").trim_start_matches('#').to_string()),
        members,
        tips,
        head: get("head").to_string(),
        base: get("base").to_string(),
        worktree: get("worktree").to_string(),
        phase: r.phase.clone(),
        red: !get("red").is_empty(),
        red_suites: red_suites_of(get("red")),
        ejected: ejected_of(get("ejected")),
        ejected_by: ejected_of(get("ejected_by")),
        age_secs: get("opened")
            .parse()
            .map_or(0, |t: u64| now.saturating_sub(t)),
        host_wait: host_wait_of(get(HOST_WAIT), get(HOST_WAIT_SINCE)),
    }
}

fn open_rounds_of(out: &str) -> Vec<OpenRound> {
    let prefixes = std::iter::once(String::new()).chain((2..).map(|n| format!("round{n}_")));
    prefixes
        .map_while(|p| {
            let id = verb_value(out, &format!("{p}batch_id"))?;
            let get = |k: &str| verb_value(out, &format!("{p}{k}")).unwrap_or_default();
            let (members, tips) = split_members(&get("members"));
            Some(OpenRound {
                id,
                forge_pr: None,
                members,
                tips,
                head: get("head"),
                base: get("base"),
                worktree: get("worktree"),
                phase: if p.is_empty() {
                    verb_value(out, "phase").unwrap_or_default()
                } else {
                    get("phase")
                },
                red: !get("red").is_empty(),
                red_suites: red_suites_of(&get("red")),
                ejected: ejected_of(&get("ejected")),
                ejected_by: ejected_of(&get("ejected_by")),
                age_secs: get("wall_secs").parse().unwrap_or(0),
                host_wait: host_wait_of(&get(HOST_WAIT), &get(HOST_WAIT_SINCE)),
            })
        })
        .collect()
}

/// `Ok` when `batch`'s worktree still stands at the round's head, which is all `queue round certify`
/// needs of it; otherwise why a certify would be refused. One batcher worktree serves every round
/// of a repo, so a later round moves it off an earlier one.
pub fn round_certifiable(env: &Env, repo: &Repo, batch: &str) -> Result<(), String> {
    let (head, worktree) = open_rounds(env, repo)?
        .into_iter()
        .find(|r| r.id == batch)
        .map(|r| (r.head, r.worktree))
        .ok_or_else(|| format!("queue round status names no open round {batch}"))?;
    let at = git_head(Path::new(&worktree))
        .ok_or_else(|| format!("the round worktree {worktree:?} has no readable head"))?;
    if at == head {
        Ok(())
    } else {
        Err(format!(
            "the round worktree {worktree} is at {at}, not at the round's head {head}"
        ))
    }
}

/// Whether the operator's check policy governs rounds of `repo`: its round checks, not the batcher's
/// corpus or the tree's declaration, certify them. A policy that cannot be read governs too, so no
/// other certification stands in for it.
pub fn policy_governs(repo: &Repo) -> bool {
    spira_config::check_policy::read(&repo.name)
        .map_or(true, |p| p.is_some_and(|p| p.governs_rounds()))
}

/// Why a green round's evidence is not a pass of the registered round checks in force, or `None`
/// when the round is not green, the repository has no round checks, or the pass stands. A policy
/// or a certificate that cannot be read is not a pass that stands.
pub fn round_evidence_stale(env: &Env, repo: &Repo, round: &OpenRound) -> Option<String> {
    if round.phase != "green" {
        return None;
    }
    let policy = match spira_config::check_policy::read(&repo.name) {
        Ok(Some(p)) if p.governs_rounds() => p,
        Ok(_) => return None,
        Err(e) => return Some(format!("the registered check policy cannot be read: {e}")),
    };
    let tree = crate::gitport::output(
        spira_config::bounded::bounded("git")
            .arg("-C")
            .arg(&repo.path)
            .args(["rev-parse", &format!("{}^{{tree}}", round.head)]),
    )
    .ok()
    .filter(|o| o.status.success())
    .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
    .filter(|t| !t.is_empty());
    let Some(tree) = tree else {
        return Some(format!("the tree of {} cannot be read", round.head));
    };
    let cert = gate::cert::path(&env.verdicts, &repo.name, &tree)
        .and_then(|p| fs::read_to_string(p).ok())
        .and_then(|t| gate::cert::certifies(&t, &repo.name, &tree))
        .filter(|c| c.source == gate::cert::Source::Round);
    match cert {
        Some(c) => gate::cert::round_evidence_gap(&policy, &c),
        None => Some(format!(
            "no pass of the registered round checks is recorded for tree {tree}"
        )),
    }
}

fn git_head(dir: &Path) -> Option<String> {
    let o = crate::gitport::output(
        spira_config::bounded::bounded("git")
            .arg("-C")
            .arg(dir)
            .args(["rev-parse", "HEAD"]),
    )
    .ok()?;
    o.status
        .success()
        .then(|| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|h| !h.is_empty())
}

/// Whether `batch` is open and still in phase `opened`: no certify has ever moved it on.
pub fn round_is_opened(env: &Env, repo: &Repo, batch: &str) -> bool {
    open_rounds(env, repo).is_ok_and(|rs| rs.iter().any(|r| r.id == batch && r.phase == "opened"))
}

/// `round-recert --batch <id> --repo <repo>`: starts the round's driver in its own unit and returns.
pub fn redrive_round(repo: &Repo, batch: &str) -> Result<(), String> {
    // FORK-EDGE: machine leg round-recert
    let out = run(
        spira_config::bounded::bounded_for(spira_config::release_env::tool("round-recert")?, "60")
            .args(["--batch", batch, "--repo", &repo.name]),
        "round-recert",
    )?;
    println!("{}", out.trim());
    Ok(())
}

/// One incident for a round that sits open with nothing to drive it, keyed by the round so a
/// pass that finds it again is a recurrence of the same incident.
pub fn file_orphan_round_incident(
    env: &Env,
    repo: &Repo,
    batch: &str,
    why: &str,
) -> Result<String, String> {
    let title = format!("{}: round {batch} sits open with no driver", repo.name);
    let body = format!(
        "Round {batch} of {} has been open with no certify running for over {} s: {why}.\nThe rounds loop never re-cuts an open round. Reset the worktree to the round's head and run `round-recert --batch {batch} --repo {}`, or eject or abandon the round. Rounds stacked on it are refused at land until it ends.",
        repo.name,
        env.orphan_redrive_after,
        repo.name
    );
    let tmp_dir = env.run.join("tmp");
    fs::create_dir_all(&tmp_dir).map_err(|e| format!("{}: {e}", tmp_dir.display()))?;
    let tmp = tmp_dir.join(format!("round-orphan-{}-{}.txt", repo.name, now()));
    fs::write(&tmp, &body).map_err(|e| format!("{}: {e}", tmp.display()))?;
    let out = run(
        // FORK-EDGE: needs an incident library filing entry that takes the per-call SPIRA_INCIDENT_* fields; intake::file_payload reads them from the process environment only
        Command::new("incident.sh")
            .arg("file")
            .arg(&title)
            .arg(&tmp)
            .env("SPIRA_INCIDENT_TYPE", "bug")
            .env("SPIRA_INCIDENT_PRIORITY", "1")
            .env("SPIRA_INCIDENT_ACTOR", "batcher")
            .env("SPIRA_INCIDENT_REPO", &repo.name)
            .env(
                "SPIRA_INCIDENT_REF",
                format!("round-orphan:{}:{batch}", repo.name),
            )
            .env("SPIRA_INCIDENT_CAUSE", "round-orphan"),
        "incident.sh file",
    );
    let _ = fs::remove_file(&tmp);
    let out = out?;
    filed_id(&out)
}

/// The repo's local verdict as `write_local_verdict` recorded it: (verdict, at).
pub fn read_local_verdict(env: &Env, repo: &str) -> Option<(String, u64)> {
    let kv = parse_kv(&fs::read_to_string(env.queue_dir.join(repo).join("local-verdict")).ok()?);
    Some((kv.get("verdict")?.clone(), kv.get("at")?.parse().ok()?))
}

/// `cause` is the one word the round's `.result` line carries as `abandoned:<cause>`.
/// A host pass records its start on the batch before its first long step, as round-vm does,
/// so the store sees a round that has begun, its suites phase included. Best effort: a refusal is logged and the pass runs.
pub fn round_pass_start(env: &Env, repo: &Repo, batch: &str) {
    if let Err(e) = try_round_pass_start(env, repo, batch) {
        eprintln!("batcher {}: {e}", repo.name);
    }
}

/// [`round_pass_start`], with the refusal returned: the batcher's own leg does not start its unit on a pass the queue did not record.
pub fn try_round_pass_start(env: &Env, repo: &Repo, batch: &str) -> Result<(), String> {
    let verbs: [(&str, Vec<&str>); 2] = [
        (
            "pass-start",
            vec!["pass-start", "--resume", batch, &repo.name],
        ),
        ("suites-started", vec!["suites-started", batch, &repo.name]),
    ];
    for (name, args) in &verbs {
        match round_verb(env, args, "") {
            Ok(r) if r.code == Some(0) => {}
            Ok(r) => return Err(verb_failed(&format!("queue round {name}"), &r)),
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// An attribution that ended without an outcome leaves its failure text on the batch as the
/// pass's incomplete verdict; a pass that already has its verdict ignores it.
pub fn round_attribution_failed(env: &Env, repo: &Repo, batch: &str, why: &str) {
    round_pass_incomplete(
        env,
        repo,
        batch,
        &format!("the attribution leg failed: {why}"),
    );
}

/// The corpus pass ended red without the queue hearing a verdict: recording it takes the round
/// out of `CI_RUNNING`, where no eject is admitted.
pub fn round_corpus_ended_red(env: &Env, repo: &Repo, batch: &str) {
    round_pass_incomplete(
        env,
        repo,
        batch,
        "the corpus pass ended red; its members are attributed",
    );
}

/// The corpus re-run the attribution opened ended: its pass is incomplete, and certify owns any green.
pub fn round_attribution_rerun_ended(env: &Env, repo: &Repo, batch: &str) {
    round_pass_incomplete(
        env,
        repo,
        batch,
        "the attribution's corpus re-run ended; its members are probed",
    );
}

fn round_pass_incomplete(env: &Env, repo: &Repo, batch: &str, reason: &str) {
    match round_verb(
        env,
        &[
            "pass-verdict",
            "--verdict",
            "incomplete",
            "--reason",
            reason,
            batch,
            &repo.name,
        ],
        "",
    ) {
        Ok(r) if r.code == Some(0) => {}
        Ok(r) => eprintln!(
            "batcher {}: {}",
            repo.name,
            verb_failed("queue round pass-verdict", &r)
        ),
        Err(e) => eprintln!("batcher {}: {e}", repo.name),
    }
}

/// What the batcher tells `queue round abandon` it considered. It claims ejections only for a
/// known count above none, and says none were made only for a known zero.
pub fn abandon_considered(cause: &str, ejected: Option<usize>) -> String {
    match ejected {
        None => format!("the batcher's {cause} abandon"),
        Some(0) => format!("the batcher's {cause} abandon; no member was ejected"),
        Some(n) => format!(
            "the batcher's {cause} abandon, after ejecting {n} member(s) it could implicate"
        ),
    }
}

/// [`round_abandon_ejecting`] for a caller that does not know how many members were ejected first.
pub fn round_abandon(env: &Env, repo: &Repo, batch: &str, why: &str, cause: &str) -> bool {
    round_abandon_ejecting(env, repo, batch, why, cause, None)
}

/// `ejected` is how many members the caller ejected from the round before abandoning it, when it knows.
pub fn round_abandon_ejecting(
    env: &Env,
    repo: &Repo,
    batch: &str,
    why: &str,
    cause: &str,
    ejected: Option<usize>,
) -> bool {
    round_abandon_considered(
        env,
        repo,
        batch,
        why,
        cause,
        &abandon_considered(cause, ejected),
    )
}

/// [`round_abandon_ejecting`] with the text `queue round abandon` is told the batcher considered.
pub fn round_abandon_considered(
    env: &Env,
    repo: &Repo,
    batch: &str,
    why: &str,
    cause: &str,
    considered: &str,
) -> bool {
    if spira_config::round_ended::is_ended(&env.run, batch) {
        println!(
            "batcher {}: round {batch} has already ended — no second abandon",
            repo.name
        );
        let files = crate::pace::Files::new(&env.run, &repo.name);
        if files.abandon_refused().is_some_and(|(b, _, _)| b == batch) {
            files.clear_abandon_refused();
        }
        return true;
    }
    let vars = [("QUEUE_ABANDON_CONSIDERED", considered)];
    let files = crate::pace::Files::new(&env.run, &repo.name);
    let refused = match round_verb_with(
        env,
        &[
            "abandon",
            batch,
            &repo.name,
            "--reason-file",
            "-",
            "--cause",
            cause,
        ],
        why,
        &vars,
        None,
    ) {
        Ok(r) if r.code == Some(0) => {
            if files.abandon_refused().is_some_and(|(b, _, _)| b == batch) {
                files.clear_abandon_refused();
            }
            return true;
        }
        Ok(r) => verb_failed("queue round abandon", &r),
        Err(e) => e,
    };
    println!(
        "batcher {}: could not abandon round {batch}: {refused}",
        repo.name
    );
    if let Err(e) = files.record_abandon_refused(batch, cause, why) {
        println!(
            "batcher {}: could not record the refused abandon: {e}",
            repo.name
        );
    }
    false
}

/// The round whose abandon is still refused, once the abandon is tried again: `Some` while it
/// stays open, so a cut holds rather than stack another round on it. A round that is gone
/// (abandoned by hand, or landed) clears the record. When the queue cannot say, it holds.
pub fn abandon_hold(env: &Env, repo: &Repo) -> Option<String> {
    let files = crate::pace::Files::new(&env.run, &repo.name);
    let (batch, cause, why) = files.abandon_refused()?;
    match open_rounds(env, repo) {
        Ok(rs) if !rs.iter().any(|r| r.id == batch) => {
            files.clear_abandon_refused();
            None
        }
        Ok(_) if cause == ROUND_UNJUDGED => {
            (!round_release_unjudged(env, repo, &batch, &why)).then_some(batch)
        }
        Ok(_) if round_abandon(env, repo, &batch, &why, &cause) => None,
        _ => Some(batch),
    }
}

/// A `queue round` verb running beside the caller, its output in files so a full pipe cannot
/// stall it. The staged round's two long verbs run this way: `stage` while the open round's
/// suites run, `stage-test` while it lands.
pub struct BgVerb {
    child: crate::gitport::Child,
    what: String,
    out: PathBuf,
    err: PathBuf,
}

fn round_verb_bg(env: &Env, args: &[&str], stdin: &str) -> Result<BgVerb, String> {
    let what = format!("queue round {}", args.first().copied().unwrap_or(""));
    let stem = env.run.join(format!(
        "round-bg-{}-{}",
        std::process::id(),
        args.first().copied().unwrap_or("verb")
    ));
    let (out, err) = (stem.with_extension("out"), stem.with_extension("err"));
    let file = |p: &Path| fs::File::create(p).map_err(|e| format!("{what}: {}: {e}", p.display()));
    // batch-job: this runs whatever its caller names, as long as that takes
    // FORK-EDGE: machine leg queue (batch open/round verbs — the batcher's writes through the queue)
    let mut cmd = Command::new(&env.queue_bin);
    cmd.arg("round").args(args);
    cmd.env("SPIRA_QUEUE_LOCK_HELD", "1");
    cmd.stdin(Stdio::piped())
        .stdout(file(&out)?)
        .stderr(file(&err)?);
    let (child, fed) = crate::gitport::start_fed(&mut cmd, stdin.as_bytes())
        .map_err(|e| format!("{what}: {e}"))?;
    fed.map_err(|e| format!("{what}: stdin: {e}"))?;
    child
        .answer_into(&out, &err)
        .map_err(|e| format!("{what}: {e}"))?;
    Ok(BgVerb {
        child,
        what,
        out,
        err,
    })
}

impl BgVerb {
    pub fn wait(mut self) -> Result<VerbRun, String> {
        let status = self
            .child
            .wait()
            .map_err(|e| format!("{}: {e}", self.what))?;
        let read = |p: &Path| {
            let t = fs::read_to_string(p).unwrap_or_default();
            let _ = fs::remove_file(p);
            t
        };
        let run = VerbRun {
            code: status.code(),
            out: read(&self.out),
            err: read(&self.err),
        };
        if !run.out.is_empty() {
            print!("{}", run.out);
        }
        if !run.err.is_empty() {
            eprint!("{}", run.err);
        }
        Ok(run)
    }
}

/// `queue round stage` for `members` behind the open round, in `wt`.
pub fn round_stage_spawn(
    env: &Env,
    repo: &Repo,
    wt: &Path,
    members: &[Member],
) -> Result<BgVerb, String> {
    let text = members.iter().fold(String::new(), |mut acc, m| {
        acc.push_str(&format!("{}:{}\n", m.id, m.tip));
        acc
    });
    let wt_arg = wt.display().to_string();
    round_verb_bg(
        env,
        &[
            "stage",
            &repo.name,
            "--members-file",
            "-",
            "--worktree",
            &wt_arg,
        ],
        &text,
    )
}

/// The staged round's batch id once the verb wrote the row; any other end is `None` and the
/// open round goes on as if nothing had been staged.
pub fn round_stage_done(repo: &Repo, bg: BgVerb) -> Option<String> {
    match bg.wait() {
        Ok(run) if run.code == Some(0) => verb_value(&run.out, "batch"),
        Ok(run) => {
            println!(
                "batcher {}: {} — no round staged",
                repo.name,
                verb_failed("queue round stage", &run)
            );
            None
        }
        Err(e) => {
            println!("batcher {}: {e} — no round staged", repo.name);
            None
        }
    }
}

pub fn round_stage_test_spawn(env: &Env, repo: &Repo) -> Result<BgVerb, String> {
    round_verb_bg(env, &["stage-test", &repo.name], "")
}

/// True when the staged round's own pass ended green.
pub fn round_stage_test_done(repo: &Repo, bg: BgVerb) -> bool {
    match bg.wait() {
        Ok(run) if run.code == Some(0) => true,
        Ok(run) => {
            println!(
                "batcher {}: {} — the staged round gets its own pass",
                repo.name,
                verb_failed("queue round stage-test", &run)
            );
            false
        }
        Err(e) => {
            println!("batcher {}: {e}", repo.name);
            false
        }
    }
}

/// What `queue round promote` cut: the round now OPEN, its head, its members, and whether the
/// staged pass was attested as that round's certification.
#[derive(Debug, PartialEq, Eq)]
pub struct Promotion {
    pub batch: String,
    pub head: String,
    pub members: Vec<(String, String)>,
    pub attested: bool,
}

#[derive(serde::Deserialize)]
struct PromotionAnswer {
    batch: String,
    head: String,
    members: Vec<PromotedMember>,
    attested: bool,
}

#[derive(serde::Deserialize)]
struct PromotedMember {
    id: String,
    tip: String,
}

/// The verb's answer is its last non-empty stdout line, one JSON object; the lines before it
/// are the certification pass's progress.
pub fn parse_promotion(out: &str) -> Option<Promotion> {
    let line = out.lines().rev().find(|l| !l.trim().is_empty())?;
    let a: PromotionAnswer = serde_json::from_str(line.trim()).ok()?;
    Some(Promotion {
        batch: a.batch,
        head: a.head,
        members: a.members.into_iter().map(|m| (m.id, m.tip)).collect(),
        attested: a.attested,
    })
}

/// `queue round promote`. A refusal is not an error: the verb has discarded the stage, or left
/// it for `round discard`, and the next cut proceeds from the pool as ever.
pub fn round_promote(env: &Env, repo: &Repo) -> Option<Promotion> {
    match round_verb(env, &["promote", &repo.name], "") {
        Ok(run) if run.code == Some(0) => parse_promotion(&run.out).or_else(|| {
            println!("batcher {}: queue round promote named no round", repo.name);
            None
        }),
        Ok(run) => {
            println!(
                "batcher {}: {}",
                repo.name,
                verb_failed("queue round promote", &run)
            );
            None
        }
        Err(e) => {
            println!("batcher {}: {e}", repo.name);
            None
        }
    }
}

/// Exit 1 is the verb's own refusal — reported, not an error; exit 3 is a deploy fault: the
/// members landed, only the release was not activated.
#[derive(Debug, PartialEq, Eq)]
pub enum LandOutcome {
    Landed,
    Refused,
    DeployFault,
}

/// Must equal queue::ops::DEPLOY_FAULT.
pub const LAND_DEPLOY_FAULT_EXIT: i32 = 3;

pub fn classify_land_exit(code: Option<i32>) -> LandOutcome {
    match code {
        Some(0) => LandOutcome::Landed,
        Some(LAND_DEPLOY_FAULT_EXIT) => LandOutcome::DeployFault,
        _ => LandOutcome::Refused,
    }
}

/// What one `round_land` call came to: the outcome, and the line that explains a refusal.
#[derive(Debug, PartialEq, Eq)]
pub struct LandRun {
    pub outcome: LandOutcome,
    pub refusal: String,
    /// The verb's exit, which classifies a refusal ([`land_base_moved`]).
    pub code: Option<i32>,
}

/// Must equal queue::ops::LAND_BASE_MOVED: the round's base moved, and the verb rebuilt (or
/// could not rebuild) it on the new one; it is certified again, not landed.
pub const LAND_BASE_MOVED_EXIT: i32 = 8;

/// Whether a `queue round land` refusal was base-moved, read from its exit
/// (law-lifecycle-state-is-not-text).
pub fn land_base_moved(code: Option<i32>) -> bool {
    code == Some(LAND_BASE_MOVED_EXIT)
}

/// Must equal queue::ops::LAND_RELEASE_REFUSED: the release built from the head failed
/// `release build` or `release verify`; nothing landed, and the same head would fail again.
pub const LAND_RELEASE_REFUSED_EXIT: i32 = 9;

/// Whether a `queue round land` refusal was a release that failed to build or verify, read from
/// its exit (law-lifecycle-state-is-not-text).
pub fn land_release_refused(code: Option<i32>) -> bool {
    code == Some(LAND_RELEASE_REFUSED_EXIT)
}

/// Must equal queue::ops::LAND_RELEASE_UNANSWERED: verify failed for a cause outside the head;
/// nothing landed, and the same head is landed again.
pub const LAND_RELEASE_UNANSWERED_EXIT: i32 = 10;

pub fn land_release_unanswered(code: Option<i32>) -> bool {
    code == Some(LAND_RELEASE_UNANSWERED_EXIT)
}

/// Must equal queue::ops::OPEN_REFUSED: the forge answered and refused the batch.
pub const OPEN_REFUSED_EXIT: i32 = 11;

/// `queue round eject` of a member whose files the release refusal names.
pub fn round_eject_release_refused(
    env: &Env,
    repo: &Repo,
    batch: &str,
    id: &str,
    line: &str,
) -> Result<(), String> {
    let reason = format!("Ejected by the merge queue's local round: the release built from the green round failed `release build` or `release verify`, and its output names files {id} changed. Evidence: {line}");
    round_eject_with(env, repo, batch, id, &reason, "release-verify")
}

/// Must equal queue::ops::LOCK_BUSY: another queue operation held the repo's lock past the wait.
pub const QUEUE_LOCK_BUSY_EXIT: i32 = 6;

/// Whether a queue verb's refusal was a busy lock, to be retried: read from its exit code
/// (law-lifecycle-state-is-not-text). Every other refusal is final.
pub fn lock_busy(code: Option<i32>) -> bool {
    code == Some(QUEUE_LOCK_BUSY_EXIT)
}

/// The line a refusal is reported by, for the operator: the last non-empty stderr line.
fn refusal_line(err: &str) -> String {
    err.lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("(no stderr)")
        .trim()
        .to_string()
}

/// How often the land effect reports to the store, and how long it may then be silent.
const LAND_BEAT: Duration = Duration::from_secs(10);
const LAND_DUE_S: u64 = 3 * 10;

fn epoch_s() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Writes the land effect's record on `batch`'s progress; a failed write never fails the land.
fn report_land(env: &Env, batch: &str, progress: &LandProgress) {
    let body = serde_json::to_value(progress).unwrap_or_default();
    if let Err(e) = batch_progress_merge(env, batch, |mut p| {
        if !p.is_object() {
            p = serde_json::json!({});
        }
        p[landing::KEY] = body;
        p
    }) {
        eprintln!("batcher: land progress not recorded: {e}");
    }
}

/// Runs `f` as a step of the land effect that precedes `queue round land`, reporting `step` on
/// `batch` on entry and every `LAND_BEAT` until it returns; a step that fails ends the record.
pub fn land_step<T>(
    env: &Env,
    batch: &str,
    step: &str,
    f: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    let at = || LandProgress {
        step: step.into(),
        at: epoch_s(),
        due_s: LAND_DUE_S,
        ..Default::default()
    };
    report_land(env, batch, &at());
    let done = AtomicBool::new(false);
    let out = thread::scope(|s| {
        s.spawn(|| {
            let mut reported = Instant::now();
            while !done.load(Ordering::SeqCst) {
                if reported.elapsed() >= LAND_BEAT {
                    report_land(env, batch, &at());
                    reported = Instant::now();
                }
                thread::sleep(Duration::from_millis(100));
            }
        });
        let out = f();
        done.store(true, Ordering::SeqCst);
        out
    });
    if out.is_err() {
        report_land(
            env,
            batch,
            &LandProgress {
                ended: true,
                ..at()
            },
        );
    }
    out
}

/// While `queue round land` runs: its step, and the queue-lock wait it is in with the holder from
/// the lock's own record, reported on change and every `LAND_BEAT`.
fn watch_land(env: &Env, repo: &Repo, batch: &str, child: &AtomicU32, done: &AtomicBool) {
    let lock = env.queue_dir.join(&repo.name).join("lock");
    let own = std::process::id();
    let mut last: Option<LandProgress> = None;
    let mut reported = Instant::now();
    while !done.load(Ordering::SeqCst) {
        let record = fs::read_to_string(&lock).unwrap_or_default();
        let now = epoch_s();
        let wait = landing::wait_on(
            &record,
            &[own, child.load(Ordering::SeqCst)],
            last.as_ref().and_then(|l| l.wait.as_ref()),
            now,
        );
        let changed = last.as_ref().map(|l| &l.wait) != Some(&wait);
        if changed || reported.elapsed() >= LAND_BEAT {
            let step = if wait.is_some() {
                "waiting for the queue lock"
            } else {
                "landing"
            };
            let progress = LandProgress {
                step: step.into(),
                at: now,
                due_s: LAND_DUE_S,
                wait,
                ended: false,
            };
            report_land(env, batch, &progress);
            last = Some(progress);
            reported = Instant::now();
        }
        thread::sleep(Duration::from_secs(1));
    }
}

/// `queue round land` waits for the repo's lock itself, once, up to `land_lock_deadline`. A busy
/// lock is a refusal that names the holder and the seconds waited; the round stays green for the
/// next ask. The step and the wait are recorded in the store while it runs.
pub fn round_land(env: &Env, repo: &Repo, batch: &str) -> Result<LandRun, String> {
    let wait = env.land_lock_deadline.as_secs().to_string();
    let started = LandProgress {
        step: "landing".into(),
        at: epoch_s(),
        due_s: LAND_DUE_S,
        ..Default::default()
    };
    report_land(env, batch, &started);
    let child = AtomicU32::new(0);
    let done = AtomicBool::new(false);
    let run = thread::scope(|s| {
        s.spawn(|| watch_land(env, repo, batch, &child, &done));
        let run = round_verb_with(
            env,
            &["land", batch, &repo.name],
            "",
            &[("SPIRA_QUEUE_LOCK_WAIT", &wait)],
            Some(&child),
        );
        done.store(true, Ordering::SeqCst);
        run
    })?;
    let outcome = classify_land_exit(run.code);
    if outcome != LandOutcome::Landed {
        report_land(
            env,
            batch,
            &LandProgress {
                step: "ended".into(),
                at: epoch_s(),
                ended: true,
                ..started
            },
        );
    }
    Ok(LandRun {
        outcome,
        refusal: refusal_line(&run.err),
        code: run.code,
    })
}

#[derive(Debug, PartialEq, Eq)]
pub enum Unpause {
    Off,
    Absent,
    Cleared,
    Held,
}

/// A deliberate hold (the file starts with `hold:`) belongs to the operator; any other pause is
/// the loop's own and a landing ends it.
pub fn unpause_after_land(env: &Env) -> Result<Unpause, String> {
    let Some(path) = env.land_unpause.as_ref() else {
        return Ok(Unpause::Off);
    };
    let Ok(text) = fs::read_to_string(path) else {
        return Ok(Unpause::Absent);
    };
    if text.starts_with("hold:") {
        return Ok(Unpause::Held);
    }
    fs::remove_file(path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(Unpause::Cleared)
}

/// True only when `head` is an ancestor of the repo's landing ref: the one fact that says the
/// round landed, whatever land-local reported.
pub fn head_on_base(repo: &Repo, head: &str) -> bool {
    run_status(Command::new("git").arg("-C").arg(&repo.path).args([
        "merge-base",
        "--is-ancestor",
        head,
        &repo.base,
    ]))
}

/// The (title, ref) an unlanded round is filed under. A refusal because the round is stacked on one
/// that has not landed has the unlanded head as its one cause, whichever round asks next, so those
/// share a key and incident.sh counts them as recurrences of one incident.
pub fn land_unverified_key(repo: &Repo, head: &str, detail: &str) -> (String, String) {
    if let Some(parent) = stacked_parent(detail) {
        return (
            format!(
                "{}: rounds stacked on unlanded round {parent} are refused at land",
                repo.name
            ),
            format!("land-unverified:{}:stacked:{parent}", repo.name),
        );
    }
    (
        format!(
            "{}: round head {head} did not reach {}",
            repo.name, repo.base
        ),
        format!("land-unverified:{}:{head}", repo.name),
    )
}

fn stacked_parent(detail: &str) -> Option<&str> {
    let rest = detail.split(" is stacked on round ").nth(1)?;
    let (parent, _) = rest.split_once(", which has not landed")?;
    (!parent.is_empty() && !parent.contains(char::is_whitespace)).then_some(parent)
}

/// Alarm for a round that did not land: the incident names the refusal line.
pub fn file_land_unverified_incident(
    env: &Env,
    repo: &Repo,
    head: &str,
    detail: &str,
) -> Result<String, String> {
    let (title, incident_ref) = land_unverified_key(repo, head, detail);
    let body = format!(
        "queue land-local did not land round head {head} on {}: {detail}\nNo member was landed by this round; the batcher reported the round as refused. Find why land-local refused (its stderr is in the batcher log) before the next round.",
        repo.base
    );
    file_bug(
        env,
        repo,
        &title,
        &body,
        &incident_ref,
        "land-unverified",
        "1",
    )
}

/// Files `body` as a bug through `incident.sh`, which deduplicates on `reference`.
fn file_bug(
    env: &Env,
    repo: &Repo,
    title: &str,
    body: &str,
    reference: &str,
    cause: &str,
    priority: &str,
) -> Result<String, String> {
    let tmp_dir = env.run.join("tmp");
    fs::create_dir_all(&tmp_dir).map_err(|e| format!("{}: {e}", tmp_dir.display()))?;
    let tmp = tmp_dir.join(format!("{cause}-{}-{}.txt", repo.name, now()));
    fs::write(&tmp, body).map_err(|e| format!("{}: {e}", tmp.display()))?;
    let out = run(
        // FORK-EDGE: needs an incident library filing entry that takes the per-call SPIRA_INCIDENT_* fields; intake::file_payload reads them from the process environment only
        Command::new("incident.sh")
            .arg("file")
            .arg(title)
            .arg(&tmp)
            .env("SPIRA_INCIDENT_TYPE", "bug")
            .env("SPIRA_INCIDENT_PRIORITY", priority)
            .env("SPIRA_INCIDENT_ACTOR", "batcher")
            .env("SPIRA_INCIDENT_REPO", &repo.name)
            .env("SPIRA_INCIDENT_REF", reference)
            .env("SPIRA_INCIDENT_CAUSE", cause),
        "incident.sh file",
    );
    let _ = fs::remove_file(&tmp);
    filed_id(&out?)
}

/// One seeded run that failed on the base too, as a job: the incident's reference is the scenario
/// and the promise, so a later seed breaking the same promise is a note on the open job. A note keeps only the body's
/// head, so the replay command goes before the details.
pub fn file_sim_mistake(
    env: &Env,
    repo: &Repo,
    seeds: &[crate::seeds::Mistake],
) -> Result<String, String> {
    let m = seeds.first().ok_or("no seed to file")?;
    let title = format!("simulation: {} breaks \"{}\"", m.scenario, m.promise);
    let found: String = seeds
        .iter()
        .map(|s| format!("seed {}: {}\n", s.seed, s.detail))
        .collect();
    let body = format!(
        "Seeded runs of the simulated world {scenario} broke a promise on the base, without the round's members: {promise}.\nPlay one again with `sim run spira/sim/scenarios/{scenario}.toml --seed {seed}`. A seed stops meaning the same run once the code changes, so whoever fixes this turns it into a `[[fail]]` script of the failure at its exact moment, and does not rely on the seed.\n{found}",
        scenario = m.scenario,
        promise = m.promise,
        seed = m.seed,
    );
    let reference = format!("sim-mistake:{}", m.key());
    file_bug(env, repo, &title, &body, &reference, "sim-mistake", "2")
}

// ---------------------------------------------------------------------------------------
// TSD: append this round's record. Best-effort — an
// unbuilt or missing tsd-write binary means the row stays unwritten, never that the round
// itself fails.
// ---------------------------------------------------------------------------------------

/// `test-registry deny-list --at <at>` by bare name on the launcher's PATH: the text a round
/// hands to every pass. A registry that does not answer is an Err naming what it said.
pub fn deny_list_snapshot(env: &Env, at: u64) -> Result<String, String> {
    deny_list_from(&spira_config::release_env::tool("test-registry")?, env, at)
}

pub fn deny_list_from(bin: &str, env: &Env, at: u64) -> Result<String, String> {
    // batch-job: a registry read, bounded by the registry's own busy timeout
    // FORK-EDGE: machine leg test-registry (deny-list snapshot at the cut)
    let out = crate::gitport::output(
        Command::new(bin)
            .args(["deny-list", "--at", &at.to_string()])
            .env("SPIRA_HOME", &env.home)
            .stdin(Stdio::null()),
    )
    .map_err(|e| format!("{bin} deny-list: {e}"))?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    Err(format!(
        "{bin} deny-list --at {at} exited {}: {}{}",
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).trim(),
        String::from_utf8_lossy(&out.stderr).trim()
    ))
}

pub fn tsd_append_round(env: &Env, fields: &[(&str, String)]) {
    tsd_append(env, "batch-round", fields)
}

/// One row of `family` through tsd-write; best-effort, like every TSD write here.
pub fn tsd_append(env: &Env, family: &str, fields: &[(&str, String)]) {
    let Some(bin) = &env.tsd_bin else { return };
    // FORK-EDGE: needs tsd-write's family append as a tsd library call
    let mut cmd = spira_config::bounded::bounded(bin);
    cmd.arg("--family").arg(family).arg("--root").arg(&env.run);
    for (k, v) in fields {
        cmd.arg("--field-str").arg(format!("{k}={v}"));
    }
    let _ = crate::gitport::status(&mut cmd);
}

/// File the follow-up bead for a flipped test that the round disabled and return its id.
pub fn file_flip_bead(
    env: &Env,
    repo: &Repo,
    test: &str,
    round_branch: &str,
    red_output: Option<&Path>,
) -> Result<String, String> {
    let title = format!(
        "{}: {test} flipped in a batcher round and was disabled — fix or delete it",
        repo.name
    );
    let body = flip_body(test, round_branch, red_output);
    gate::flip::file_flip(
        &|c| crate::gitport::output(c),
        &env.run.join("tmp"),
        &repo.name,
        &title,
        &body,
        None,
        test,
    )
}

/// The body of a flipped test's follow-up bead.
pub fn flip_body(test: &str, round_branch: &str, red_output: Option<&Path>) -> String {
    let failing = match red_output {
        None => String::new(),
        Some(d) => match spira_config::red_pass::failing_block(d, test) {
            Some(block) => format!("\n\nFailing lines of {test} in the red pass:\n{block}"),
            None => format!(
                "\n\nThe red pass kept no failing block for {test} in round {round_branch}."
            ),
        },
    };
    format!(
        "{test} was red on the round tree ({round_branch}) and green on a rerun of that unchanged tree, on the base, and on every member alone, so the batcher disabled it in the test registry for the registry's hold (spira.test_registry_hold_secs) and certified the round without it (law-a-test-that-flips-is-deleted). It runs again when the row expires.\n\n## Build\n\nFind the nondeterminism in {test}, then fix or delete the test; a deterministic test restores coverage parity.\n\n{}{failing}\n",
        red_output_line(red_output)
    )
}

/// File the fix item for a test that went green on a same-tree rerun, no member's change
/// reaching it; nothing is disabled.
pub fn file_unreached_flip_bead(
    env: &Env,
    repo: &Repo,
    test: &str,
    round_branch: &str,
    reading: &str,
    red_output: Option<&Path>,
) -> Result<String, String> {
    let title = format!(
        "{}: {test} was red in a batcher round and green on a rerun of the same tree — fix or delete it",
        repo.name
    );
    let failing = red_output
        .and_then(|d| spira_config::red_pass::failing_block(d, test))
        .map(|b| format!("\n\nFailing lines of {test} in the red pass:\n{b}"))
        .unwrap_or_default();
    let body = format!(
        "{test} was red on the round tree ({round_branch}); no round member's change reaches it (reading below), and the round reran it once on the same tree, where it passed. The round went on as if the red had been green, and nothing was disabled.\n\n## The reach reading\n\n{reading}\n\n## Build\n\nFind the nondeterminism in {test}, then fix or delete the test.{failing}\n"
    );
    gate::flip::file_flip(
        &|c| crate::gitport::output(c),
        &env.run.join("tmp"),
        &repo.name,
        &title,
        &body,
        None,
        test,
    )
}

pub use gate::flip::{parse_disabled_row, DisabledRow, FixRecords, MemoryRecords, StoreRecords};

/// `test-registry disable` of `test` for the registry's own hold, as the batcher.
pub fn registry_disable(
    bin: &str,
    env: &Env,
    test: &str,
    bead: &str,
    reason: &str,
) -> Result<DisabledRow, String> {
    gate::flip::registry_disable_via(
        &|c| crate::gitport::output(c),
        bin,
        &env.home,
        test,
        bead,
        reason,
        "batcher",
    )
}

fn flips_path(run: &Path, batch: &str) -> PathBuf {
    run.join("rounds").join(format!("{batch}.flips"))
}

/// The registry ids each flip judgement of `batch` disabled, one judgement per line.
pub fn flip_judgements(run: &Path, batch: &str) -> Vec<Vec<String>> {
    let text = fs::read_to_string(flips_path(run, batch)).unwrap_or_default();
    text.lines()
        .filter(|l| !l.is_empty())
        .map(|l| l.split(',').map(String::from).collect())
        .collect()
}

/// Adds one judgement's disabled ids to the round's, which its later passes read.
pub fn keep_flip_judgement(run: &Path, batch: &str, ids: &[String]) -> Result<(), String> {
    use std::io::Write;
    let path = flips_path(run, batch);
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    writeln!(file, "{}", ids.join(",")).map_err(|e| format!("{}: {e}", path.display()))
}

/// `registry_disable` as the closure `disable_flips_with` takes.
pub fn through_registry<'a>(
    bin: &'a str,
    env: &'a Env,
) -> impl FnMut(&str, &str, &str) -> Result<DisabledRow, String> + 'a {
    move |test, bead, reason| registry_disable(bin, env, test, bead, reason)
}

/// Gives each test that went green on a same-tree rerun its fix item: the open one, else one
/// `file_bead` files from the test and its reading. `said` hears each test with its item.
pub fn file_unreached_flips_with(
    records: &dyn FixRecords,
    repo: &str,
    file_bead: &mut dyn FnMut(&str, &str) -> Result<String, String>,
    flips: &[(String, String)],
    said: &mut dyn FnMut(&str, &str),
) -> Result<(), String> {
    for (test, reading) in flips {
        let bead = gate::flip::fix_item(records, repo, test, &mut || file_bead(test, reading))
            .map_err(|e| format!("cannot file the fix item for {test}: {e}"))?;
        said(test, &bead);
    }
    Ok(())
}

/// Disables each flipped test: finds its open fix item or files one, writes its registry row,
/// and adds the row to the deny list the round's next pass reads from `results`. Stops at the
/// first failure.
pub fn disable_flips_with(
    records: &dyn FixRecords,
    repo: &str,
    file_bead: &mut dyn FnMut(&str) -> Result<String, String>,
    disable: &mut dyn FnMut(&str, &str, &str) -> Result<DisabledRow, String>,
    results: &Path,
    round_branch: &str,
    flips: &[(String, String)],
) -> Result<Vec<DisabledRow>, String> {
    let mut rows = vec![];
    for (id, diagnosis) in flips {
        let bead = gate::flip::fix_item(records, repo, id, &mut || file_bead(id))
            .map_err(|e| format!("cannot file the follow-up for flipped {id}: {e}"))?;
        let reason =
            format!("{id} flipped in {round_branch}; its mender answered flaky: {diagnosis}");
        let row = disable(id, &bead, &reason)
            .map_err(|e| format!("cannot disable flipped {id} (follow-up {bead}): {e}"))?;
        let list = crate::vm::DenySnapshot::from_pass(results)
            .ok_or_else(|| format!("{} holds no deny list to add {id} to", results.display()))?;
        let path = results.join(crate::vm::DenySnapshot::FILE);
        let next = list.with_row(&row.state, &row.test, &row.bead, row.until);
        fs::write(&path, &next.text).map_err(|e| format!("{}: {e}", path.display()))?;
        rows.push(row);
    }
    Ok(rows)
}

/// [`disable_flips_with`] for the batcher's own round: each flip's bead quotes the failing lines
/// of `red`, the red pass's kept output, and its row goes through `registry`.
pub fn disable_flips_quoting(
    env: &Env,
    repo: &Repo,
    registry: &str,
    results: &Path,
    round_branch: &str,
    red: Option<&Path>,
    flips: &[(String, String)],
) -> Result<Vec<DisabledRow>, String> {
    disable_flips_with(
        &StoreRecords::new(env.home.clone()),
        &repo.name,
        &mut |id| file_flip_bead(env, repo, id, round_branch, red),
        &mut through_registry(registry, env),
        results,
        round_branch,
        flips,
    )
}

/// Adds `row` to the deny list a pass of the round reads from `results`.
pub fn add_row_to_pass(results: &Path, row: &crate::vm::LiftedRow) -> Result<(), String> {
    let list = crate::vm::DenySnapshot::from_pass(results).ok_or_else(|| {
        format!(
            "{} holds no deny list to add {} to",
            results.display(),
            row.test
        )
    })?;
    let path = results.join(crate::vm::DenySnapshot::FILE);
    let next = list.with_row(&row.state, &row.test, &row.bead, row.until);
    fs::write(&path, &next.text).map_err(|e| format!("{}: {e}", path.display()))
}

/// The `test:<id>` rows among `rows` that `tip` claims against `base_sha`: its diff changes the
/// body of the test the row names.
pub fn member_claims(repo: &Repo, base_sha: &str, tip: &str, rows: &[String]) -> Vec<String> {
    if rows.is_empty() {
        return vec![];
    }
    let paths: Vec<String> = changed_paths_checked(repo, base_sha, tip)
        .unwrap_or_default()
        .into_iter()
        .filter(|p| p.ends_with(".rs"))
        .collect();
    let read = |rev: &str| -> Vec<(String, Vec<u8>)> {
        paths
            .iter()
            .filter_map(|p| file_at(repo, rev, p).map(|t| (p.clone(), t.into_bytes())))
            .collect()
    };
    crate::claim::claimed_rows(rows, &read(base_sha), &read(tip))
}

/// `test-registry activate` of `test` as the batcher.
pub fn registry_activate(bin: &str, env: &Env, test: &str, reason: &str) -> Result<(), String> {
    // batch-job: a registry write, bounded by the registry's own busy timeout
    // FORK-EDGE: machine leg test-registry (activate a claimed row the round landed green)
    let out = crate::gitport::output(
        Command::new(bin)
            .args([
                "activate", "--test", test, "--reason", reason, "--actor", "batcher",
            ])
            .env("SPIRA_HOME", &env.home)
            .stdin(Stdio::null()),
    )
    .map_err(|e| format!("{bin} activate: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    Err(format!(
        "{bin} activate --test {test} exited {}: {}{}",
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).trim(),
        String::from_utf8_lossy(&out.stderr).trim()
    ))
}

/// Clears each claimed row a landed round left standing: one `activate` per row. Returns the
/// rows it could not clear, with why; a failed clear never undoes the landing.
pub fn activate_claimed_with(
    activate: &mut dyn FnMut(&str, &str) -> Result<(), String>,
    round: &str,
    claims: &[(String, String)],
) -> Vec<(String, String)> {
    claims
        .iter()
        .filter_map(|(test, member)| {
            let reason = format!("body changed by {member}; green in round {round}");
            activate(test, &reason).err().map(|e| (test.clone(), e))
        })
        .collect()
}

/// The registry rows a round lifted, and which were put back because their owner left.
#[derive(Default)]
pub struct LiftedRows {
    pub rows: Vec<crate::vm::LiftedRow>,
    restored: std::collections::BTreeSet<String>,
}

impl LiftedRows {
    pub fn new(rows: Vec<crate::vm::LiftedRow>) -> Self {
        LiftedRows {
            rows,
            ..Default::default()
        }
    }

    /// (test, owner) of each row still lifted.
    pub fn standing(&self) -> Vec<(String, String)> {
        self.rows
            .iter()
            .filter(|r| !self.restored.contains(&r.test))
            .map(|r| {
                (
                    r.test.clone(),
                    r.claimed_by.clone().unwrap_or_else(|| r.bead.clone()),
                )
            })
            .collect()
    }

    /// (test, member) of each claimed row still lifted: the rows a landing activates.
    pub fn standing_claims(&self) -> Vec<(String, String)> {
        let standing = self.standing();
        self.rows
            .iter()
            .filter(|r| standing.iter().any(|(t, _)| *t == r.test))
            .filter_map(|r| Some((r.test.clone(), r.claimed_by.clone()?)))
            .collect()
    }

    /// Puts `owner`'s lifted rows back in the pass's deny list.
    pub fn restore_rows_of(&mut self, owner: &str, results: &Path) -> Result<(), String> {
        for row in self
            .rows
            .iter()
            .filter(|r| r.claimed_by.as_deref().unwrap_or(&r.bead) == owner)
        {
            if !self.restored.insert(row.test.clone()) {
                continue;
            }
            add_row_to_pass(results, row)?;
        }
        Ok(())
    }
}

/// The local calendar date of an epoch second.
pub fn date_of(epoch: i64) -> String {
    // EXTERNAL: date — the local calendar date; std has no local time zone
    run(
        Command::new("date")
            .arg("-d")
            .arg(format!("@{epoch}"))
            .arg("+%F"),
        "date",
    )
    .map(|d| d.trim().to_string())
    .unwrap_or_else(|_| epoch.to_string())
}

// ---------------------------------------------------------------------------------------
// Locking: one round-cut at a time per repo, same lock file batch.sh itself used.
// ---------------------------------------------------------------------------------------

extern "C" {
    fn flock(fd: i32, operation: i32) -> i32;
}
const LOCK_EX: i32 = 2;
const LOCK_NB: i32 = 4;

pub struct Lock {
    file: fs::File,
    beat: Option<Beat>,
}

const BEAT_FILE: &str = "lock.beat";
const BEAT_EVERY: std::time::Duration = std::time::Duration::from_secs(20);

/// Touches `lock.beat` while the queue-lock holder lives, so the reconciler tells a landing that
/// is still working from a holder that died with the lock held (the queue crate's holder does the same).
struct Beat {
    stop: std::sync::mpsc::Sender<()>,
    thread: Option<std::thread::JoinHandle<()>>,
    path: PathBuf,
}

fn touch(path: &Path) {
    if let Ok(f) = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(path)
    {
        let _ = f.set_modified(std::time::SystemTime::now());
    }
}

impl Beat {
    fn start(path: PathBuf, every: std::time::Duration) -> Beat {
        touch(&path);
        let (stop, rx) = std::sync::mpsc::channel::<()>();
        let p = path.clone();
        let thread = std::thread::spawn(move || {
            while let Err(std::sync::mpsc::RecvTimeoutError::Timeout) = rx.recv_timeout(every) {
                touch(&p);
            }
        });
        Beat {
            stop,
            thread: Some(thread),
            path,
        }
    }
}

impl Drop for Beat {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        let _ = fs::remove_file(&self.path);
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = self.file.set_len(0);
        self.beat.take();
    }
}

fn lock_at(path: &Path, verb: &str) -> Result<Option<Lock>, String> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let f = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if unsafe { flock(f.as_raw_fd(), LOCK_EX | LOCK_NB) } != 0 {
        return Ok(None);
    }
    let _ = f.set_len(0);
    let _ = (&f).write_all(format!("pid={} verb={verb}\n", std::process::id()).as_bytes());
    let beat = path
        .file_name()
        .is_some_and(|n| n == "lock")
        .then(|| path.with_file_name(BEAT_FILE))
        .map(|b| Beat::start(b, BEAT_EVERY));
    Ok(Some(Lock { file: f, beat }))
}

/// None means another operation already holds the lock — not an error, the caller should
/// simply skip this pass, same as batch.sh's own `flock -n` behaviour. The holder is recorded
/// in the lock file so a waiter can name it.
pub fn try_lock(env: &Env, repo: &str) -> Result<Option<Lock>, String> {
    lock_at(&env.queue_dir.join(repo).join("lock"), "batcher")
}

thread_local! {
    static HELD_QUEUE_LOCK: std::cell::RefCell<Option<Lock>> = const { std::cell::RefCell::new(None) };
}

/// Parks the queue lock a cut took where `unlocked` can release it around a long leg; dropping
/// the guard releases whatever is still parked.
pub struct Parked;

pub fn park_queue_lock(lock: Lock) -> Parked {
    HELD_QUEUE_LOCK.with(|s| *s.borrow_mut() = Some(lock));
    Parked
}

impl Drop for Parked {
    fn drop(&mut self) {
        HELD_QUEUE_LOCK.with(|s| s.borrow_mut().take());
    }
}

/// Runs a long leg (a suite run) without the queue lock, so an operator verb is not refused for
/// its length, and marks `batch` driven by holding its certify lock meanwhile. The queue lock
/// is taken again before returning: state transitions stay under it.
pub fn unlocked<T>(
    env: &Env,
    repo: &str,
    batch: Option<&str>,
    wait_secs: u64,
    leg: impl FnOnce() -> T,
) -> Result<T, String> {
    unlocked_retrying(env, repo, batch, wait_secs, || {}, leg)
}

/// `unlocked`, calling `on_retry` each time the lock was still held after the wait.
pub fn unlocked_retrying<T>(
    env: &Env,
    repo: &str,
    batch: Option<&str>,
    wait_secs: u64,
    mut on_retry: impl FnMut(),
    leg: impl FnOnce() -> T,
) -> Result<T, String> {
    let Some(batch) = batch else { return Ok(leg()) };
    let held = HELD_QUEUE_LOCK.with(|s| s.borrow_mut().take()).is_some();
    let driving = if held {
        let marker = drive_marker(env, repo, batch);
        if marker.is_none() {
            return Err(format!(
                "{repo}: a leg may not run unlocked without marking {batch} driven"
            ));
        }
        marker
    } else {
        None
    };
    let out = leg();
    drop(driving);
    if held {
        let l = loop {
            if let Some(l) = wait_lock(env, repo, wait_secs)? {
                break l;
            }
            eprintln!("{repo}: another operation holds the queue lock after the leg (waited {wait_secs}s) — keeping the leg's result, retrying");
            on_retry();
        };
        HELD_QUEUE_LOCK.with(|s| *s.borrow_mut() = Some(l));
    }
    Ok(out)
}

/// The lock a `round certify` of `batch` holds for its whole run.
pub fn certify_lock_path(env: &Env, repo: &str, batch: &str) -> PathBuf {
    env.queue_dir
        .join(repo)
        .join(format!("certify-{batch}.lock"))
}

fn drive_marker(env: &Env, repo: &str, batch: &str) -> Option<fs::File> {
    let path = certify_lock_path(env, repo, batch);
    let f = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(path)
        .ok()?;
    if unsafe { flock(f.as_raw_fd(), LOCK_EX | LOCK_NB) } != 0 {
        return None;
    }
    let _ = f.set_len(0);
    let _ = (&f).write_all(format!("pid={} verb=batcher cut\n", std::process::id()).as_bytes());
    Some(f)
}

/// Whether a `round certify` of `batch` is running, asked of the lock it holds for its whole run.
pub fn certify_driven(env: &Env, repo: &str, batch: &str) -> bool {
    let path = certify_lock_path(env, repo, batch);
    if !path.exists() {
        return false;
    }
    let Ok(f) = fs::OpenOptions::new().write(true).open(&path) else {
        return false;
    };
    unsafe { flock(f.as_raw_fd(), LOCK_EX | LOCK_NB) != 0 }
}

/// Like `try_lock` but polls for up to `wait_secs`, for the hand path: a routine sweep's
/// few-second hold must not make a single invocation silently do nothing.
pub fn wait_lock(env: &Env, repo: &str, wait_secs: u64) -> Result<Option<Lock>, String> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(wait_secs);
    loop {
        if let Some(l) = try_lock(env, repo)? {
            return Ok(Some(l));
        }
        if std::time::Instant::now() >= deadline {
            return Ok(None);
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
}

/// A scratch Env for unit tests, this crate's and its binary's: nothing points anywhere real.
#[doc(hidden)]
pub fn lifecycle_tests_env(dir: &Path) -> Env {
    Env {
        home: dir.to_path_buf(),
        run: dir.to_path_buf(),
        queue_dir: dir.join("queue"),
        forge: dir.join("forge"),
        tsd_bin: None,
        round_vm: dir.join("round-vm"),
        queue_bin: dir.join("queue"),
        rebase_stale_bin: dir.join("rebase-stale"),
        testenv_bin: dir.join("testenv"),
        gate_bin: dir.join("gate"),
        test_registry_bin: Some(dir.join("test-registry")),
        round_slots: None,
        hypervisor: Hypervisor {
            host_mib: 0,
            round_vm_mib: 0,
            runner_mib: 0,
        },
        poll: std::time::Duration::from_secs(1),
        maxpar: 1,
        wall_secs: 1,
        stall_secs: 1,
        git_name: "t".into(),
        git_email: "t@t".into(),
        lc_rows: Default::default(),
        lc_handed: Default::default(),
        handed: Default::default(),
        lc_bin: None,
        lc_timeout: 5,
        verdicts: dir.join("verdicts"),
        land_lock_attempts: 3,
        land_lock_wait: Duration::from_millis(1),
        land_lock_deadline: Duration::from_secs(7),
        orphan_redrive_after: 600,
        pause_lift_after: 900,
        round_slack: 600,
        land_unpause: None,
        bus: spira_pub::report::Bus::Off,
        results_retention: spira_config::results_retention::Retention {
            keep_days: 7,
            max: 50,
            rounds_keep: 100,
        },
        commit: Err("no release".into()),
        repo: Err("no release".into()),
        home_repo: "home".into(),
        home_ships_release: Ok(true),
    }
}

#[cfg(test)]
mod filed_answer_tests {
    use super::filed_id;
    use spira_test_id::test_id;

    #[test_id(tbkn0oy)]
    #[test]
    fn only_an_answer_naming_an_item_is_a_filing() {
        assert_eq!(filed_id(r#"{"id":"it-1"}"#), Ok("it-1".to_string()));
        for none in [r#"{"id":null}"#, r#"{"id":null,"held":"alarm/r"}"#] {
            assert!(filed_id(none).is_err(), "{none}");
        }
    }
}

#[cfg(test)]
mod said_why_tests {
    use spira_test_id::test_id;

    #[test_id(tr6bx2j)]
    #[test]
    fn the_line_naming_the_lock_is_kept_ahead_of_gits_closing_advice() {
        let said = "error: cannot lock ref 'refs/x': Unable to create '/r/.git/refs/x.lock': File exists.\n\n\
                    Another git process seems to be running in this repository, or the lock file may be stale\n";
        let why = crate::io::said_why(said);
        assert!(
            why.contains("Unable to create '/r/.git/refs/x.lock'"),
            "{why}"
        );
        assert!(why.ends_with("may be stale"), "{why}");
        assert_eq!(crate::io::said_why("a\nfatal: no\n"), "fatal: no");
        assert_eq!(
            crate::io::said_why("Unable to create 'x'"),
            "Unable to create 'x'"
        );
    }
}

#[cfg(test)]
mod flip_filing_tests {
    use super::*;
    use crate::gitport::Fake;
    use spira_test_id::test_id;
    use std::cell::RefCell;
    use std::rc::Rc;

    fn repo() -> Repo {
        Repo {
            name: "r".into(),
            path: PathBuf::from("r"),
            base: "main".into(),
            forge: PathBuf::from("forge"),
            land: Land::Local,
        }
    }

    fn captured(dir: &Path, file: impl FnOnce(&Env, &Repo)) -> (Vec<String>, String) {
        let seen = Rc::new(RefCell::new(None));
        let sink = seen.clone();
        let toml = spira_config::process::fixture_toml(dir, &[]);
        let _env = testkit::env(&[
            ("SPIRA_TOML", Some(&toml.to_string_lossy())),
            ("SPIRA_RELEASE", Some(&dir.to_string_lossy())),
            (
                "SPIRA_HOME",
                Some(&testkit::manifest_dir().join("../spira").to_string_lossy()),
            ),
        ]);
        let _fake = Fake::install(move |c| {
            let at = c.args.iter().position(|a| a == "--body-file")?;
            let body = fs::read_to_string(&c.args[at + 1]).unwrap();
            *sink.borrow_mut() = Some((c.args.clone(), body));
            Some(Ok(r#"{"id":"sp-new"}"#.to_string()))
        });
        spira_config::process::with_fresh(|| file(&lifecycle_tests_env(dir), &repo())).unwrap();
        let got = seen.borrow_mut().take().expect("bead.sh file was not run");
        got
    }

    fn persona(args: &[String]) -> &str {
        let at = args.iter().position(|a| a == "--for").unwrap();
        &args[at + 1]
    }

    #[test_id(tyq4r5h)]
    #[test]
    fn a_flipped_tests_fix_item_is_filed_for_the_builder_with_a_build_section() {
        let dir = testkit::TempDir::new("flip-fix-persona");
        let (args, body) = captured(dir.path(), |env, repo| {
            assert_eq!(
                file_flip_bead(env, repo, "test:t0aaaaa", "round-1", None).unwrap(),
                "sp-new"
            );
        });
        assert_eq!(persona(&args), "builder", "{args:?}");
        let after = body.split_once("## Build\n").expect(&body).1;
        assert!(after.lines().any(|l| !l.trim().is_empty()), "{body}");
    }

    #[test_id(t62ds9l)]
    #[test]
    fn a_batcher_flips_filing_records_the_test_on_the_disable_and_unreached_paths() {
        let dir = testkit::TempDir::new("flip-filing-test");
        for unreached in [false, true] {
            let (args, _) = captured(dir.path(), |env, repo| {
                let t = "test:t0aaaaa";
                match unreached {
                    true => file_unreached_flip_bead(env, repo, t, "round-1", "r", None),
                    false => file_flip_bead(env, repo, t, "round-1", None),
                }
                .map(drop)
                .unwrap();
            });
            let at = args.iter().position(|a| a == "--flip-test").expect("named");
            assert_eq!(args[at + 1], "test:t0aaaaa", "{args:?}");
        }
    }
}

#[cfg(test)]
mod one_fix_item_tests {
    use super::*;
    use spira_test_id::test_id;
    use std::cell::Cell;

    const T: &str = "test:t0aaaaa";

    /// A flaky disable of `T` `times` over `r`: the beads its rows name, and how many it filed.
    fn disable(r: &MemoryRecords, times: usize) -> (Result<Vec<String>, String>, usize) {
        let dir = testkit::TempDir::new("one-fix-item");
        let list = dir.path().join(crate::vm::DenySnapshot::FILE);
        fs::write(list, "# test-registry deny-list at=1 rows=0\n").unwrap();
        let filed = Cell::new(0);
        let rows = disable_flips_with(
            r,
            "spira",
            &mut |test| {
                filed.set(filed.get() + 1);
                let id = format!("sp-new{}", filed.get());
                r.item(&id, test, "READY");
                Ok(id)
            },
            &mut |test, bead, _| {
                Ok(DisabledRow {
                    test: test.into(),
                    state: "disabled".into(),
                    bead: bead.into(),
                    until: 9,
                })
            },
            dir.path(),
            "round-1",
            &vec![(T.to_string(), "why".to_string()); times],
        );
        let beads = rows.map(|rows| rows.into_iter().map(|r| r.bead).collect());
        (beads, filed.get())
    }

    /// The unreached path over `r`: what it said, and how many it filed.
    fn unreached(r: &MemoryRecords, times: usize) -> (Result<Vec<String>, String>, usize) {
        let mut said = vec![];
        let mut filed = 0;
        let end = file_unreached_flips_with(
            r,
            "spira",
            &mut |test, _| {
                filed += 1;
                let id = format!("sp-new{filed}");
                r.item(&id, test, "READY");
                Ok(id)
            },
            &vec![(T.to_string(), "reading".to_string()); times],
            &mut |_, bead| said.push(bead.to_string()),
        );
        (end.map(|()| said), filed)
    }

    #[test_id(tlrfper)]
    #[test]
    fn a_flaky_disable_writes_its_row_on_the_open_item_the_latest_row_names() {
        let r = MemoryRecords::default();
        r.rows.borrow_mut().push((T.into(), "sp-hand".into()));
        r.item("sp-hand", "", "READY");
        assert_eq!(disable(&r, 1), (Ok(vec!["sp-hand".into()]), 0));
    }

    #[test_id(tc78iuu)]
    #[test]
    fn an_unreached_flip_reuses_the_item_an_earlier_one_filed_and_says_its_id() {
        let r = MemoryRecords::default();
        assert_eq!(unreached(&r, 1), (Ok(vec!["sp-new1".into()]), 1));
        assert_eq!(unreached(&r, 1), (Ok(vec!["sp-new1".into()]), 0));
    }

    #[test_id(txd2c2s)]
    #[test]
    fn a_flaky_disable_reuses_the_item_the_unreached_path_filed_with_no_row() {
        let r = MemoryRecords::default();
        assert_eq!(unreached(&r, 1).1, 1);
        assert!(r.rows.borrow().is_empty());
        assert_eq!(disable(&r, 1), (Ok(vec!["sp-new1".into()]), 0));
    }

    #[test_id(tqczsih)]
    #[test]
    fn a_landed_fix_item_is_replaced_by_one_new_item_for_every_flip_on_either_path() {
        let by_disable = MemoryRecords::default();
        by_disable.item("sp-done", T, "LANDED");
        let both = vec!["sp-new1".to_string(); 2];
        assert_eq!(disable(&by_disable, 2), (Ok(both.clone()), 1));
        let by_unreached = MemoryRecords::default();
        by_unreached.item("sp-done", T, "LANDED");
        assert_eq!(unreached(&by_unreached, 2), (Ok(both), 1));
    }

    #[test_id(t89ulzd)]
    #[test]
    fn an_unreadable_record_files_nothing_on_either_path_and_names_the_test() {
        let r = MemoryRecords::default();
        r.unreadable.set(true);
        for (end, filed) in [disable(&r, 1), unreached(&r, 1)] {
            assert!(end.unwrap_err().contains(T));
            assert_eq!(filed, 0);
        }
    }
}

#[cfg(test)]
mod handed_rows_tests {
    use super::*;
    use spira_test_id::test_id;

    #[test_id(tx0hd3a)]
    #[test]
    fn rows_the_scheduler_handed_over_are_the_pool_a_read_sees_and_none_handed_is_a_read_of_the_store(
    ) {
        let env = lifecycle_tests_env(Path::new("scratch"));
        assert!(sifted_tips(&env)
            .unwrap_err()
            .contains("no spira-lc program"));
        let row = serde_json::json!({"bead_id": "b1", "state": "CERTIFIED", "sifted_tip": "t1"});
        *env.lc_handed.lock().unwrap() = Some(vec![row]);
        assert_eq!(sifted_tips(&env).unwrap()["b1"], "t1");
    }
}

#[cfg(test)]
mod refused_record_tests {
    use super::*;
    use spira_test_id::test_id;

    #[test_id(tzmz4t6)]
    #[test]
    fn a_refusal_record_carries_the_image_and_the_executor_that_lacks_it() {
        let out = "refused=sp-a kind=image-absent image=tagz rev=c0de of=sp-a,sp-b executor=adapter-x why=sp-a: needs it\nrefused=sp-b kind=image-absent image=tagy why=sp-b: needs it\nrefused=sp-c kind=image-unknown again=next-cut why=sp-c: unnamed\n";
        let got = parse_refused(out);
        assert_eq!(
            got.iter()
                .map(|r| (r.id.as_str(), r.image.as_deref(), r.executor.as_deref()))
                .collect::<Vec<_>>(),
            [
                ("sp-a", Some("tagz"), Some("adapter-x")),
                ("sp-b", Some("tagy"), None),
                ("sp-c", None, None)
            ]
        );
        assert_eq!(got[0].kind, "image-absent");
        assert_eq!(got[0].rev.as_deref(), Some("c0de"));
        assert_eq!(got[0].of, ["sp-a", "sp-b"]);
        assert_eq!(
            got.iter().map(|r| r.again).collect::<Vec<_>>(),
            [false, false, true]
        );
        assert_eq!(got[2].kind, "image-unknown");
    }
}

#[cfg(test)]
mod red_record_reads {
    use super::*;
    use spira_test_id::test_id;

    fn git(dir: &Path, args: &[&str]) -> String {
        let o = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            o.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    }

    #[test_id(tfgn1nd)]
    #[test]
    fn a_stacked_branchs_copies_of_a_landed_bead_are_not_foreign_and_an_unlanded_beads_are() {
        let dir = testkit::TempDir::new("foreign-landed");
        let path = dir.path().to_path_buf();
        git(&path, &["init", "-q", "-b", "main"]);
        let commit = |s: &str| git(&path, &["commit", "-q", "--allow-empty", "-m", s]);
        commit("base");
        git(&path, &["checkout", "-qb", "stacked"]);
        commit("sp-aaaaaa: the decks work, copied here by a rebase");
        commit("sp-bbbbbb: the page stacked on it");
        git(&path, &["checkout", "-q", "main"]);
        let repo = Repo {
            name: "r".into(),
            path: path.clone(),
            base: "main".into(),
            forge: PathBuf::from("forge"),
            land: Land::Local,
        };
        let foreign = || foreign_beads(&repo, "main", "stacked", &["sp-bbbbbb".into()]).unwrap();
        assert_eq!(foreign(), ["sp-aaaaaa"]);
        commit("sp-cccccc: follows sp-aaaaaa, which is not landed by being named");
        assert_eq!(foreign(), ["sp-aaaaaa"]);
        commit("spira: land sp-aaaaaa \u{2014} the decks work");
        assert!(foreign().is_empty());
    }

    #[test_id(tr0wk9a)]
    #[test]
    fn a_members_diff_is_read_against_its_merge_base_and_the_kept_red_names_its_failed_tests() {
        let dir = testkit::TempDir::new("red-record-reads");
        let repo = dir.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.rs"), "pub fn gap(a: u64, b: u64, c: u64) {}\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-qm", "base"]);
        git(&repo, &["checkout", "-qb", "m1"]);
        std::fs::write(repo.join("a.rs"), "pub fn gap(a: u64, b: u64) {}\n").unwrap();
        git(&repo, &["commit", "-qam", "m1"]);
        let tip = git(&repo, &["rev-parse", "HEAD"]);
        git(&repo, &["checkout", "-q", "main"]);
        std::fs::write(repo.join("b.rs"), "x\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-qm", "moved"]);
        let diff = member_diff(&repo, "main", &tip).expect("a diff");
        assert!(
            diff.contains("+++ b/a.rs") && diff.contains("+pub fn gap(a: u64, b: u64) {}"),
            "{diff}"
        );
        assert!(!diff.contains("b.rs"), "{diff}");

        let results = round_results_dir(dir.path(), "B1");
        std::fs::create_dir_all(&results).unwrap();
        std::fs::write(
            results.join("unit.json"),
            r#"{"verdict":"red","failed":["tm688r1","tkpcut1"]}"#,
        )
        .unwrap();
        assert_eq!(
            red_named(dir.path(), "B1", &["unit-tests".into()]),
            "red suites: unit-tests; unit-tests failed: tm688r1, tkpcut1"
        );
    }
}

#[cfg(test)]
mod gate_own_tests {
    use super::*;
    use spira_test_id::test_id;

    struct Fx {
        _dir: testkit::TempDir,
        repo: Repo,
        toml: PathBuf,
        ci: String,
        docs: String,
    }

    fn pool(id: &str, tip: &str, provisional: bool) -> PoolRow {
        (id.into(), tip.into(), 0, false, Vec::new(), provisional)
    }

    fn commit_on(path: &Path, branch: &str, file: &str, body: &str) -> String {
        testkit::git(path, &["checkout", "-q", "-b", branch, "main"]);
        std::fs::create_dir_all(path.join(file).parent().unwrap()).unwrap();
        std::fs::write(path.join(file), body).unwrap();
        testkit::git(path, &["add", "."]);
        testkit::git(path, &["commit", "-qm", branch]);
        testkit::git(path, &["rev-parse", "HEAD"])
    }

    /// A queue.local repository on `main`, with `main_files` committed and `owned` registered.
    fn fixture(main_files: &[(&str, &str)], owned: Option<&str>) -> Fx {
        let dir = testkit::TempDir::new("gate-own");
        let path = dir.path().join("repo");
        std::fs::create_dir(&path).unwrap();
        testkit::git(&path, &["init", "-q", "-b", "main"]);
        std::fs::write(path.join("README.md"), "x\n").unwrap();
        for (f, body) in main_files {
            std::fs::write(path.join(f), body).unwrap();
        }
        testkit::git(&path, &["add", "."]);
        testkit::git(&path, &["commit", "-qm", "base"]);
        let ci = commit_on(&path, "ci", "ci/checks.toml", "changed\n");
        let docs = commit_on(&path, "docs", "docs/a.md", "doc\n");
        testkit::git(&path, &["checkout", "-q", "main"]);
        let toml = spira_config::process::fixture_toml(dir.path(), &[]);
        let mut section = format!(
            "\n[repo.r]\npath = \"{}\"\nmode = \"queue.local\"\nbase = \"main\"\nlanes = [\"plan\"]\n",
            path.display()
        );
        if let Some(o) = owned {
            section.push_str(&format!("gate_owned = [\"{o}\"]\n"));
        }
        let text = std::fs::read_to_string(&toml).unwrap();
        std::fs::write(&toml, text + &section).unwrap();
        let repo = Repo {
            name: "r".into(),
            path,
            base: "main".into(),
            forge: PathBuf::from("forge"),
            land: Land::Local,
        };
        Fx {
            _dir: dir,
            repo,
            toml,
            ci,
            docs,
        }
    }

    fn check(f: &Fx, rows: Vec<PoolRow>) -> (Vec<String>, Vec<(String, Cause)>) {
        let _env = testkit::env(&[("SPIRA_TOML", Some(&f.toml.to_string_lossy()))]);
        let (kept, left) = gate_own_check(&f.repo, rows).unwrap();
        (
            kept.into_iter().map(|r| r.0).collect(),
            left.into_iter().map(|l| (l.id, l.cause)).collect(),
        )
    }

    fn paths(c: &Cause) -> Vec<String> {
        match c {
            Cause::GateUnjudged { paths } => paths.clone(),
            _ => panic!("not gate-unjudged"),
        }
    }

    #[test_id(tfw5dqj)]
    #[test]
    fn a_registered_path_leaves_out_a_submitted_change_to_it_until_it_is_certified_with_no_gate_steps(
    ) {
        let f = fixture(&[], Some("ci/checks.toml"));
        let (kept, left) = check(
            &f,
            vec![pool("sp-ci", &f.ci, true), pool("sp-docs", &f.docs, true)],
        );
        assert_eq!(kept, ["sp-docs"]);
        assert_eq!(left.len(), 1);
        assert_eq!(paths(&left[0].1), ["ci/checks.toml"]);
        let (kept, left) = check(&f, vec![pool("sp-ci", &f.ci, false)]);
        assert_eq!((kept, left.len()), (vec!["sp-ci".to_string()], 0));
    }

    #[test_id(tmzw8bk)]
    #[test]
    fn a_candidate_that_deletes_the_own_line_covering_a_file_it_changes_is_still_left_out() {
        let f = fixture(&[("gate.steps", "step true\nown ci/checks.toml\n")], None);
        testkit::git(&f.repo.path, &["checkout", "-q", "-b", "drop", "main"]);
        std::fs::write(f.repo.path.join("gate.steps"), "step true\n").unwrap();
        std::fs::create_dir_all(f.repo.path.join("ci")).unwrap();
        std::fs::write(f.repo.path.join("ci/checks.toml"), "weaker\n").unwrap();
        testkit::git(&f.repo.path, &["add", "."]);
        testkit::git(&f.repo.path, &["commit", "-qm", "drop"]);
        let tip = testkit::git(&f.repo.path, &["rev-parse", "HEAD"]);
        testkit::git(&f.repo.path, &["checkout", "-q", "main"]);
        let (kept, left) = check(&f, vec![pool("sp-drop", &tip, true)]);
        assert!(kept.is_empty(), "{kept:?}");
        assert_eq!(paths(&left[0].1), ["ci/checks.toml"]);
    }

    #[test_id(trvv0hu)]
    #[test]
    fn an_unreadable_registration_and_an_unreadable_diff_each_leave_out_a_submitted_member_naming_the_cause(
    ) {
        let f = fixture(&[], Some("ci/checks.toml"));
        let (kept, left) = check(
            &f,
            vec![
                pool("sp-nodiff", &"0".repeat(40), true),
                pool("sp-docs", &f.docs, true),
            ],
        );
        assert_eq!(kept, ["sp-docs"]);
        assert!(paths(&left[0].1)[0].contains("changed paths could not be read"));
        let mut text = std::fs::read_to_string(&f.toml).unwrap();
        text = text.replace(
            "gate_owned = [\"ci/checks.toml\"]",
            "gate_owned = [\"/abs\"]",
        );
        std::fs::write(&f.toml, text).unwrap();
        let (kept, left) = check(
            &f,
            vec![
                pool("sp-docs", &f.docs, true),
                pool("sp-certified", &f.docs, false),
            ],
        );
        assert_eq!(kept, ["sp-certified"]);
        let why = &paths(&left[0].1)[0];
        assert!(
            why.contains("registered gate-owned paths") && why.contains("repo.r.gate_owned"),
            "{why}"
        );
    }
}

#[cfg(test)]
mod eject_refusal_tests {
    use super::*;
    use spira_test_id::test_id;

    #[test_id(tlqxsla)]
    #[test]
    fn a_refused_eject_carries_every_line_of_the_refusal() {
        let run = VerbRun {
            code: Some(1),
            out: String::new(),
            err: "--suites names no suite of the round:\n  merge:sp-a\n".into(),
        };
        let said = eject_result(&run, "sp-a", "why", "merge:sp-a").unwrap_err();
        assert_eq!(
            said,
            "queue round eject exited 1: --suites names no suite of the round:\n  merge:sp-a"
        );
    }

    #[test_id(tdz6v92)]
    #[test]
    fn a_failed_eject_names_its_member_and_round_and_a_held_one_is_left_as_it_came() {
        assert_eq!(
            eject_failure("sp-a", "r1", "the note was not written".into()),
            "eject of sp-a from r1 refused: the note was not written"
        );
        let held =
            format!("{EJECT_HELD}{{\"id\":\"sp-a\",\"reason\":\"\",\"csv\":\"\",\"said\":\"\"}}");
        assert_eq!(eject_failure("sp-a", "r1", held.clone()), held);
    }
}

#[cfg(test)]
mod batch_red_pool_tests {
    use super::*;
    use crate::gitport::Fake;
    use spira_test_id::test_id;

    fn sha(c: char) -> String {
        std::iter::repeat_n(c, 40).collect()
    }

    /// (bead, state, tip, recorded stack as (prerequisite, tip)).
    type Row<'a> = (&'a str, &'a str, char, &'a [(&'a str, char)]);

    /// The pool a cut reads from the store's `members`, with `red_tips`
    /// as the queue's record of tips that went red in a batch.
    fn pool(members: &[Row], red_tips: &[(&str, char)]) -> (Vec<String>, Vec<(String, String)>) {
        let dir = testkit::TempDir::new("batch-red-pool");
        let heads = dir.path().join("repo/.git/refs/heads/spira");
        fs::create_dir_all(&heads).unwrap();
        for (id, _, tip, _) in members {
            fs::write(heads.join(id), format!("{}\n", sha(*tip))).unwrap();
        }
        fs::create_dir_all(dir.path().join("queue/r")).unwrap();
        let text: String = red_tips
            .iter()
            .map(|(id, tip)| format!("{id} {}\n", sha(*tip)))
            .collect();
        fs::write(dir.path().join("queue/r/red-tips"), text).unwrap();

        let rows: Vec<serde_json::Value> = members
            .iter()
            .map(|(id, state, tip, stack)| {
                let stack: BTreeMap<&str, String> =
                    stack.iter().map(|(p, t)| (*p, sha(*t))).collect();
                serde_json::json!({"bead_id": id, "repo": "r", "state": state,
                    "tip": sha(*tip), "express": true, "stack": stack})
            })
            .collect();
        let shown = rows.clone();
        let pooled: Vec<_> = rows
            .into_iter()
            .filter(|r| r["state"] == "CERTIFIED")
            .collect();
        let _fake = Fake::install(move |c| {
            Some(Ok(match (c.args[0].as_str(), c.args[1].as_str()) {
                ("show", id) => {
                    let row = shown.iter().find(|r| r["bead_id"] == id);
                    serde_json::json!({ "bead": row }).to_string()
                }
                ("plan", "items") if c.args.iter().any(|a| a == "--full") => {
                    let items: Vec<_> = shown
                        .iter()
                        .map(|r| serde_json::json!({"id": r["bead_id"]}))
                        .collect();
                    serde_json::json!({ "items": items }).to_string()
                }
                ("plan", "items") => r#"{"items":[]}"#.to_string(),
                ("list", _) => {
                    let asked: Vec<&str> = c.args.iter().flat_map(|a| a.split(',')).collect();
                    let rows = shown
                        .iter()
                        .filter(|r| asked.iter().any(|a| r["bead_id"] == *a));
                    serde_json::Value::from_iter(rows.cloned()).to_string()
                }
                _ => "[]".to_string(),
            }))
        });
        let mut env = lifecycle_tests_env(dir.path());
        env.lc_bin = Some(dir.path().join("spira-lc"));
        *env.lc_handed.lock().unwrap() = Some(pooled);
        let repo = Repo {
            name: "r".into(),
            path: dir.path().join("repo"),
            base: "main".into(),
            forge: dir.path().join("forge"),
            land: Land::Forge,
        };
        let (kept, left) = certified_pool_left_out(&env, &repo).unwrap();
        (
            kept.into_iter().map(|m| m.id).collect(),
            left.into_iter().map(|l| (l.id.clone(), l.tag())).collect(),
        )
    }

    fn named(rows: &[(&str, &str)]) -> Vec<(String, String)> {
        rows.iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect()
    }

    #[test_id(t4e7xso)]
    #[test]
    fn a_member_at_a_tip_that_went_red_in_a_batch_is_left_out_with_those_stacked_on_it() {
        let (kept, left) = pool(
            &[
                ("sp-red", "CERTIFIED", 'a', &[]),
                ("sp-on", "CERTIFIED", 'b', &[("sp-red", 'a')]),
                ("sp-ok", "CERTIFIED", 'c', &[]),
                ("sp-moved", "CERTIFIED", 'd', &[]),
            ],
            &[("sp-red", 'a'), ("sp-moved", 'e')],
        );
        assert_eq!(kept, ["sp-moved", "sp-ok"]);
        assert_eq!(
            left,
            named(&[("sp-red", "batch-red"), ("sp-on", "stacked-on-barred")])
        );
    }

    #[test_id(tm5c8rl)]
    #[test]
    fn a_member_stacked_on_a_red_tip_is_left_out_when_its_prerequisite_is_not_in_the_pool() {
        let (kept, left) = pool(
            &[
                ("sp-gone", "REWORK", 'a', &[]),
                ("sp-on", "CERTIFIED", 'b', &[("sp-gone", 'f')]),
                ("sp-ok", "CERTIFIED", 'c', &[]),
            ],
            &[("sp-gone", 'a')],
        );
        assert_eq!(kept, ["sp-ok"]);
        assert_eq!(left, named(&[("sp-on", "stacked-on-barred")]));
    }

    #[test_id(tne8w5h)]
    #[test]
    fn a_member_is_left_out_for_a_red_tip_further_down_its_stack() {
        let (kept, left) = pool(
            &[
                ("sp-deep", "REWORK", 'a', &[]),
                ("sp-mid", "REWORK", 'b', &[("sp-deep", 'a')]),
                ("sp-top", "CERTIFIED", 'c', &[("sp-mid", 'b')]),
            ],
            &[("sp-deep", 'a')],
        );
        assert!(kept.is_empty(), "{kept:?}");
        assert_eq!(left, named(&[("sp-top", "stacked-on-barred")]));
    }

    #[test_id(tlbxblx)]
    #[test]
    fn a_landed_prerequisite_with_a_red_tip_holds_nothing_back() {
        let (kept, left) = pool(
            &[
                ("sp-done", "LANDED", 'a', &[]),
                ("sp-on", "CERTIFIED", 'b', &[("sp-done", 'a')]),
            ],
            &[("sp-done", 'a')],
        );
        assert_eq!(kept, ["sp-on"]);
        assert_eq!(left, named(&[]));
    }
}

#[cfg(test)]
mod unchanged_tests {
    use super::*;
    use crate::gitport::Fake;
    use spira_test_id::test_id;
    use std::cell::RefCell;
    use std::rc::Rc;

    /// What the store is told when the row of `sp-a` stands at `state` and `tip`.
    fn told(state: &str, tip: &str) -> Vec<String> {
        let row = serde_json::json!({"bead": {"state": state, "tip": tip, "version": "3"}});
        let events = Rc::new(RefCell::new(Vec::new()));
        let seen = events.clone();
        let _fake = Fake::install(move |c| {
            if c.args[0] == "event" {
                seen.borrow_mut().push(c.args.join(" "));
            }
            Some(Ok(row.to_string()))
        });
        let dir = testkit::TempDir::new("land-unchanged");
        let mut env = lifecycle_tests_env(dir.path());
        env.lc_bin = Some(dir.path().join("spira-lc"));
        lc_land_unchanged(&env, "sp-a", "t1", "sha0").unwrap();
        let said = events.borrow().clone();
        said
    }

    #[test_id(tjy12o6)]
    #[test]
    fn a_member_waiting_for_a_round_is_landed_on_the_commit_that_names_it() {
        for state in ["SUBMITTED", "CERTIFIED"] {
            assert_eq!(
                told(state, "t1"),
                [format!(
                    r#"event bead sp-a --expect {state} --version 3 --actor batcher --kind {{"ContentOnBase":{{"proof":"ancestry:sha0"}}}}"#
                )]
            );
        }
    }

    #[test_id(trl2jv6)]
    #[test]
    fn a_member_that_moved_since_is_left_alone() {
        assert!(told("SUBMITTED", "t2").is_empty());
        assert!(told("REWORK", "t1").is_empty());
    }
}

#[cfg(test)]
mod steward_pool_tests {
    use super::*;
    use crate::gitport::Fake;
    use spira_test_id::test_id;
    use std::cell::RefCell;
    use std::rc::Rc;

    const BRIEF: &str = "## Surfaces\n- Cards: served by `web/cards.rs`\n";

    /// The pool cut from one CERTIFIED, non-express member whose tip the brief selects and
    /// which has no verdict, with the facts it wrote.
    fn pool(external_ref: &'static str, holds: &[&str]) -> (Vec<String>, Vec<String>, Vec<String>) {
        let tip = "a".repeat(40);
        let dir = testkit::TempDir::new("steward-pool");
        let heads = dir.path().join("repo/.git/refs/heads/spira");
        fs::create_dir_all(&heads).unwrap();
        fs::write(heads.join("sp-a"), format!("{tip}\n")).unwrap();
        fs::write(
            dir.path().join("repo/.git/refs/heads/main"),
            format!("{}\n", "b".repeat(40)),
        )
        .unwrap();
        let row = serde_json::json!({"bead_id": "sp-a", "repo": "r", "state": "CERTIFIED",
            "tip": tip, "express": false, "holds": holds});
        let added = Rc::new(RefCell::new(Vec::new()));
        let (facts, shown) = (added.clone(), row.clone());
        let _fake = Fake::install(move |c| {
            let a: Vec<&str> = c.args.iter().map(String::as_str).collect();
            Some(Ok(match a.as_slice() {
                ["ls-tree", ..] => ".spira/product.md\n".to_string(),
                ["show", rev] if rev.ends_with(":.spira/product.md") => BRIEF.to_string(),
                ["diff", ..] => "web/cards.rs\n".to_string(),
                ["show", _] => serde_json::json!({ "bead": shown }).to_string(),
                ["plan", "items", rest @ ..] if rest.contains(&"--full") => serde_json::json!(
                    {"items": [{"id": "sp-a", "external_ref": external_ref}]}
                )
                .to_string(),
                ["plan", "items", ..] => r#"{"items":[]}"#.to_string(),
                ["list", ..] => serde_json::json!([shown]).to_string(),
                ["fact", "add", rest @ ..] => {
                    facts.borrow_mut().push(rest.join(" "));
                    String::new()
                }
                _ => "[]".to_string(),
            }))
        });
        let mut env = lifecycle_tests_env(dir.path());
        env.lc_bin = Some(dir.path().join("spira-lc"));
        *env.lc_handed.lock().unwrap() = Some(vec![row]);
        let repo = Repo {
            name: "r".into(),
            path: dir.path().join("repo"),
            base: "main".into(),
            forge: dir.path().join("forge"),
            land: Land::Local,
        };
        let (kept, left) = certified_pool_left_out(&env, &repo).unwrap();
        let wrote = added.borrow().clone();
        (
            kept.into_iter().map(|m| m.id).collect(),
            left.into_iter().map(|l| l.tag()).collect(),
            wrote,
        )
    }

    #[test_id(te9d5yw)]
    #[test]
    fn a_selected_member_the_steward_never_read_stays_in_the_pool() {
        let (kept, left, wrote) = pool("", &[]);
        assert_eq!(kept, ["sp-a"], "{left:?}");
        assert!(wrote.is_empty(), "{wrote:?}");
    }
}

#[cfg(test)]
mod not_in_force_tests {
    use super::*;
    use spira_test_id::test_id;
    use std::collections::BTreeMap;

    struct Fx {
        dir: testkit::TempDir,
        repo: Repo,
        release: String,
        blocker: String,
    }

    /// `main` owns `queue/`; the release is the base commit, and sp-a landed a change under `queue/` after it.
    fn fixture(owned_path: &str) -> Fx {
        let dir = testkit::TempDir::new("not-in-force");
        let path = dir.path().join("repo");
        std::fs::create_dir(&path).unwrap();
        testkit::git(&path, &["init", "-q", "-b", "main"]);
        std::fs::write(path.join("gate.steps"), "step true\nown queue/\n").unwrap();
        testkit::git(&path, &["add", "."]);
        testkit::git(&path, &["commit", "-qm", "base"]);
        let release = testkit::git(&path, &["rev-parse", "HEAD"]);
        std::fs::create_dir_all(path.join(owned_path).parent().unwrap()).unwrap();
        std::fs::write(path.join(owned_path), "x\n").unwrap();
        testkit::git(&path, &["add", "."]);
        testkit::git(&path, &["commit", "-qm", "sp-a"]);
        let blocker = testkit::git(&path, &["rev-parse", "HEAD"]);
        let repo = Repo {
            name: "r".into(),
            path,
            base: "main".into(),
            forge: PathBuf::from("forge"),
            land: Land::Local,
        };
        Fx {
            dir,
            repo,
            release,
            blocker,
        }
    }

    fn judged(
        fx: &Fx,
        ships: Result<bool, String>,
        release: Result<String, String>,
    ) -> Vec<LeftOut> {
        let mut env = lifecycle_tests_env(fx.dir.path());
        env.home_repo = "r".into();
        env.home_ships_release = ships;
        env.commit = release;
        env.repo = Ok("r".into());
        let rows = format!(
            r#"[{{"bead_id":"sp-a","state":"LANDED","tip":"{}","repo":"r"}}]"#,
            fx.blocker
        );
        *env.handed.lock().unwrap() = Some(std::sync::Arc::new(crate::handed::Handed::new(
            None,
            Some(&rows),
            &["sp-a".to_string()],
            &BTreeMap::new(),
        )));
        let member = Member {
            id: "sp-b".into(),
            tip: "b".repeat(40),
            title: String::new(),
            priority: Some(2),
            express: false,
            base_fix: false,
            certified_at: 0,
            stack: Default::default(),
            blocked_by: Vec::new(),
            provisional: false,
            entangled: Vec::new(),
        };
        let blockers = BTreeMap::from([("sp-b".to_string(), vec!["sp-a".to_string()])]);
        let (kept, left) = left_out_not_in_force(&env, &fx.repo, vec![member], &blockers);
        assert_eq!(kept.len() + left.len(), 1);
        left
    }

    #[test_id(tjrw9b1)]
    #[test]
    fn a_member_whose_landed_blocker_changed_an_owned_path_the_release_lacks_is_taken_when_the_home_repository_ships_no_runtime(
    ) {
        let fx = fixture("queue/x.rs");
        let left = judged(&fx, Ok(false), Ok(fx.release.clone()));
        assert!(
            left.is_empty(),
            "{:?}",
            left.iter().map(|l| &l.id).collect::<Vec<_>>()
        );
    }

    #[test_id(tjrw9b2)]
    #[test]
    fn a_member_is_taken_when_the_runtimes_commit_cannot_be_read_and_the_home_repository_ships_no_runtime(
    ) {
        let fx = fixture("docs/x.md");
        let left = judged(&fx, Ok(false), Err("no release".into()));
        assert!(left.is_empty());
    }

    #[test_id(tjrw9b3)]
    #[test]
    fn the_same_member_is_still_left_out_as_not_in_force_when_the_home_repository_ships_the_runtime(
    ) {
        let fx = fixture("queue/x.rs");
        let left = judged(&fx, Ok(true), Ok(fx.release.clone()));
        assert!(matches!(
            left[..],
            [LeftOut {
                cause: Cause::NotInForce { .. },
                ..
            }]
        ));
        let unread = judged(&fx, Ok(true), Err("no release".into()));
        assert!(matches!(
            unread[..],
            [LeftOut {
                cause: Cause::InForceUnread { .. },
                ..
            }]
        ));
    }

    #[test_id(tjrw9b4)]
    #[test]
    fn an_unreadable_key_leaves_a_member_of_the_home_repository_out_naming_it() {
        let fx = fixture("queue/x.rs");
        let left = judged(
            &fx,
            Err("SPIRA_HOME_REPO_SHIPS_RELEASE is not set".into()),
            Ok(fx.release.clone()),
        );
        match &left[..] {
            [LeftOut {
                cause: Cause::InForceUnread { error, .. },
                ..
            }] => {
                assert!(error.contains("SPIRA_HOME_REPO_SHIPS_RELEASE"), "{error}")
            }
            other => panic!("{}", other.len()),
        }
    }
}

#[cfg(test)]
mod red_reason_tests {
    use super::*;
    use spira_test_id::test_id;

    #[test_id(tq7r4nc)]
    #[test]
    fn a_reds_reason_keeps_the_verdict_and_leaves_the_stall_captures_to_the_evidence_file() {
        let run = testkit::TempDir::new("red-reason");
        let results = round_results_dir(run.path(), "b1");
        fs::create_dir_all(&results).unwrap();
        fs::write(
            results.join("unit.json"),
            r#"{"verdict":"red","failed":["t::hangs"]}"#,
        )
        .unwrap();
        fs::write(
            results.join("unit-tests.out"),
            "TIMEOUT fx t::hangs\n    stall-capture: wchan: thread 7 t::hangs: pipe_read\n    stall-capture: backtrace: #1 read\n",
        )
        .unwrap();
        let verdict = format!("Returned by the mender: {}", "defect ".repeat(400));
        let reason = keep_red_evidence(
            run.path(),
            "b1",
            &verdict,
            &["unit-tests".to_string()],
            Ok(7),
        );
        assert!(reason.starts_with(&format!("{verdict}\n")), "{reason}");
        assert!(reason.contains("TIMEOUT fx t::hangs"), "{reason}");
        assert!(!reason.contains("stall-capture:"), "{reason}");
        let kept = reason.rsplit_once("evidence kept: ").unwrap().1;
        let kept = fs::read_to_string(kept).unwrap();
        assert!(kept.contains("stall-capture: wchan: thread 7"), "{kept}");
        assert!(kept.contains("stall-capture: backtrace: #1 read"), "{kept}");
    }
}

#[cfg(test)]
mod fence_note_tests {
    use super::*;
    use spira_test_id::test_id;

    #[test_id(trsnrbq)]
    #[test]
    fn an_ejection_note_names_the_fences_failing_line_or_says_it_cannot() {
        let dir = testkit::TempDir::new("fence-note");
        let note = |out: &str| {
            fs::write(dir.path().join("fence-gate.out"), out).unwrap();
            let line = suite_first_fail(dir.path(), None, "fence-gate").unwrap();
            let fails = [("fence-gate".to_string(), line)];
            eject_reason(
                "sp-a",
                &["fence-gate".to_string()],
                &fails,
                true,
                None,
                None,
            )
        };
        let passed = "fence: fixture-config checked 594 keys\n";
        let told = note(&format!(
            "{passed}pilgrimage/src/tools.rs:20: a program started here is not counted\n"
        ));
        assert!(
            told.contains("fence-gate: pilgrimage/src/tools.rs:20: a program"),
            "{told}"
        );
        let untold = note(&format!("{passed}the tally gave up\n"));
        assert!(
            untold.contains("cannot tell which line failed")
                && untold.ends_with("the tally gave up"),
            "{untold}"
        );
        assert!(!untold.contains("594 keys"), "{untold}");
    }
}

#[cfg(test)]
mod land_lock_tests {
    use super::*;
    use spira_test_id::test_id;

    #[test_id(tsnmuhg)]
    #[test]
    fn a_busy_lock_is_one_queue_wait_up_to_the_deadline_and_a_refusal_naming_the_holder() {
        let dir = testkit::TempDir::new("land-lock-deadline");
        let mut env = lifecycle_tests_env(dir.path());
        env.land_lock_deadline = Duration::from_secs(41);
        let calls = dir.path().join("calls");
        testkit::write_exe(
            &env.queue_bin,
            &format!(
                "#!/bin/sh\necho \"$SPIRA_QUEUE_LOCK_WAIT\" >> {}\necho 'queue round land: another queue operation holds the lock (waited 41s; pid=7 verb=hand-land)' >&2\nexit 6\n",
                calls.display()
            ),
        );
        let repo = Repo {
            name: "r".into(),
            path: dir.path().join("r"),
            base: "main".into(),
            forge: dir.path().join("forge"),
            land: Land::Local,
        };
        let run = round_land(&env, &repo, "b1").unwrap();
        assert!(lock_busy(run.code), "{run:?}");
        assert!(run.refusal.contains("pid=7"), "{run:?}");
        assert_eq!(fs::read_to_string(calls).unwrap(), "41\n");
    }
}

#[cfg(test)]
mod review_admission_tests {
    use super::*;
    use gate::test_review::admit::Admission;
    use spira_test_id::test_id;

    fn row(id: &str, provisional: bool) -> PoolRow {
        (id.into(), "t1".into(), 0, false, Vec::new(), provisional)
    }

    #[test_id(tcut1rv)]
    #[test]
    fn only_a_member_admitted_by_its_review_stays_in_the_cut_and_the_returned_ones_are_acted_on() {
        let pool = vec![
            row("sp-clean", false),
            row("sp-running", true),
            row("sp-back", false),
            row("sp-none", true),
            row("sp-unbegun", true),
        ];
        let mut acted = Vec::new();
        let (kept, left) = review_apply(
            pool,
            &mut |r| match r.0.as_str() {
                "sp-clean" => Admission::Admit,
                "sp-running" => Admission::Wait("its test review is running".into()),
                "sp-back" => Admission::Return("Send-back: a.rs:1".into()),
                "sp-none" => Admission::Return("the test review gave no verdict".into()),
                _ => Admission::Begin,
            },
            &mut |r, a| acted.push((r.0.clone(), matches!(a, Admission::Return(_)))),
        );
        assert_eq!(
            kept.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(),
            ["sp-clean"]
        );
        assert_eq!(left.len(), 4);
        assert!(left
            .iter()
            .all(|l| matches!(l.cause, Cause::TestReview { .. })));
        let returned: Vec<_> = acted.iter().filter(|a| a.1).map(|a| a.0.as_str()).collect();
        assert_eq!(returned, ["sp-back", "sp-none"]);
    }
}
