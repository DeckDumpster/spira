//! The reads behind the ops panel's document, in two groups the scheduler runs on its own tiers:
//! the fast group (rows, rounds, asks, live dwarves, VMs, tails, config) and the slow group (the
//! state machine's edges and dwell, and the 24 h counts). Each keeps its last answer in [`Held`], so
//! a source that fails shows what it last read and names the error. Nothing here is time-dependent
//! but `now`, which the caller passes in.

use crate::lcview::{
    apply_claim_views, carry_forward, holder_pid, latest_gate_runs, live_row, num, own_ids,
    repo_column, tail_lines, text, AccountUsage, BatchRow, Closed24h, DwellRow, EdgeRow, FullAt,
    GraphEdge, Inflight, LiveDwarf, MenderRow, Meta, PassProgress, Row, Snapshot, Tail, VmRun,
    DAY_SECS, EDGE_WINDOW_SECS, TAIL_BYTES,
};
use crate::narrow::Landing;
use spira_config::repos::Registry;
use spira_store::lc_call::LcError;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// What one gather reads through: the store's served reads, the unit manager, the VM pool, and the
/// config, release and repositories of the world it describes.
pub struct Env<'a> {
    pub run_dir: &'a Path,
    pub lc: &'a dyn Fn(&[&str]) -> Result<String, LcError>,
    pub units: Option<&'a dyn runtime::units::Units>,
    pub vm_status: Option<&'a dyn Fn() -> Result<String, String>>,
    pub cfg: &'a dyn Fn(&str) -> Result<String, String>,
    /// The release root the document names; `None` shows `?`.
    pub release: Option<&'a Path>,
    /// The registry whose home repository's base the document names.
    pub repos: &'a Registry,
    /// A stamp of the config layers: while it is unmoved, the values read through `cfg` and the
    /// `release` are kept. `None` reads them every pass.
    pub config_digest: Option<u64>,
    /// The last 24 h counts and applied edges from the logs store.
    pub logs: &'a dyn Fn() -> Result<(Closed24h, Vec<EdgeRow>), String>,
    /// The snapshot retained on `cockpit/snapshot`; `None` when it cannot be read.
    pub snapshot: &'a dyn Fn() -> Option<String>,
    /// The costs retained on `cost/units`.
    pub costs: &'a dyn Fn() -> Result<spira_pub::costs::Costs, String>,
}

/// How long a read of the 24 h counts stands.
pub const CLOSED_24H_HOLD_SECS: i64 = 300;
/// A pass this much early still reads again, so a tier ticking at the hold is never one pass late.
const CLOSED_24H_SLACK_SECS: i64 = 5;

/// The logs read of [`Env::logs`] against the VictoriaLogs store `cfg` names.
pub fn victorialogs(
    cfg: &dyn Fn(&str) -> Result<String, String>,
) -> Result<(Closed24h, Vec<EdgeRow>), String> {
    let logs =
        spira_otel::vlogs::Logs::new(&cfg("SPIRA_VICTORIALOGS_URL")?).map_err(|e| e.to_string())?;
    let mut closed = crate::lcview::closed_24h(&logs)?;
    closed.applied_oldest = crate::lcview::oldest_applied_1h(&logs)?;
    closed.closed_oldest = crate::lcview::oldest_closed_24h(&logs, &closed)?;
    Ok((closed, crate::lcview::applied_edges_1h(&logs)?))
}

/// What `gather_config` read, and the stamp of the config layers it was read under.
#[derive(Clone)]
struct ConfigRead {
    digest: u64,
    release: String,
    ask_label: String,
    /// The mail root, where what was said on each question is kept.
    mail: Option<String>,
    operator: String,
    trace_mark: String,
    forge_base: String,
    loom_base: Option<String>,
    ceiling: usize,
    ceiling_pending: String,
    ceiling_waits: String,
    runtime_socket: Result<String, String>,
    instance: Result<String, String>,
}

/// The base's commits, and what they were read under.
#[derive(Clone)]
struct BaseRead {
    config: Option<u64>,
    refs: u64,
    answer: (String, HashMap<String, String>),
}

#[derive(Default, Clone)]
struct GateRead {
    signature: Option<Option<(u64, SystemTime)>>,
    error: Option<String>,
}

/// The last answer of each group, and what the cheap re-reads are keyed on.
#[derive(Default, Clone)]
pub struct Held {
    fast: Option<Snapshot>,
    slow: Option<Snapshot>,
    gate: GateRead,
    cockpit_env: Option<CockpitEnv>,
    config: Option<ConfigRead>,
    base: Option<BaseRead>,
    ejects: Option<((String, usize), Vec<i64>)>,
    window_due: Option<i64>,
}

impl Held {
    /// The fast group's last answer.
    pub fn fast(&self) -> Option<&Snapshot> {
        self.fast.as_ref()
    }

    /// Sets the collectors' cost on the fast group's last answer.
    pub fn set_collect_cpu_ms_s(&mut self, ms_s: Option<u64>) {
        if let Some(f) = self.fast.as_mut() {
            f.collect_cpu_ms_s = ms_s;
        }
    }

    /// When the slow group is next read again though nothing moves: when the oldest entry of a
    /// windowed count leaves its window, the logs' hold ends after a pass that answered from it,
    /// or a failed logs read is due again.
    pub fn window_due(&self) -> Option<i64> {
        self.window_due
    }

    /// The document the fast group's `Held` and the slow group's make together; `None` until each
    /// has been read once.
    pub fn document(fast: &Held, slow: &Held) -> Option<Snapshot> {
        let (fast, slow) = (fast.fast.as_ref()?, slow.slow.as_ref()?);
        let mut s = fast.clone();
        s.graph = slow.graph.clone();
        s.edges = slow.edges.clone();
        s.dwell = slow.dwell.clone();
        s.closed = slow.closed.clone();
        s.now = fast.now.max(slow.now);
        s.good_at = [fast.good_at, slow.good_at]
            .into_iter()
            .filter(|g| *g > 0)
            .min()
            .unwrap_or(0);
        s.errors.extend(slow.errors.iter().cloned());
        s.store_errors.extend(slow.store_errors.iter().cloned());
        s.not_running |= slow.not_running;
        s.gather_ms += slow.gather_ms;
        s.failed = s
            .errors
            .iter()
            .chain(s.store_errors.iter())
            .cloned()
            .collect();
        Some(s)
    }
}

/// What a cockpit snapshot said, beside its text.
#[derive(Clone)]
struct CockpitEnv {
    text: String,
    inflight: Inflight,
    accounts: Vec<AccountUsage>,
}

/// A file's inode and length: a replaced or truncated one no longer matches what its write left.
type Left = Option<(u64, u64)>;

/// By path, what was last written there and the file as the write left it.
#[derive(Default)]
struct Written {
    documents: HashMap<PathBuf, (Snapshot, Left)>,
    tails: HashMap<PathBuf, (HashMap<String, Tail>, Left)>,
}

/// What this process last wrote at each path.
fn written() -> std::sync::MutexGuard<'static, Written> {
    static WRITTEN: std::sync::OnceLock<std::sync::Mutex<Written>> = std::sync::OnceLock::new();
    WRITTEN
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|p| p.into_inner())
}

/// Writes the document the two groups make into `view_dir`, its log tails to their own file
/// ([`crate::lcview::tails_path`]), each only when it shows something other than what this process
/// last wrote there, or the file is no longer that write. A pass where only the clock moved leaves
/// both alone, so their age is the age of what they show; whether their writer runs is the
/// scheduler's to say ([`crate::lcview::read_document_of`]). Neither is read back. Nothing is
/// written until both groups have read.
///
/// A heartbeat's lease and a probe's observation time are also left unwritten while the written
/// copy is good for a reader at `now`. The answer is then the time by which the caller must call
/// again, though nothing else moved.
pub fn write_document(
    view_dir: &Path,
    fast: &Held,
    slow: &Held,
    now: i64,
) -> Result<Option<i64>, String> {
    let Some(mut doc) = Held::document(fast, slow) else {
        return Ok(None);
    };
    let tails = std::mem::take(&mut doc.tails);
    let mut written = written();
    // The tails first: a reader woken by the new document finds the output of the rows it names.
    write_when_changed(
        &mut written.tails,
        crate::lcview::tails_path(view_dir),
        tails,
        PartialEq::eq,
    )?;
    let path = crate::lcview::document_path(view_dir);
    let mut due = None;
    if let Some((old, _)) = written.documents.get(&path) {
        due = refresh_due(old, &doc);
        keep_heartbeat_places(old, &mut doc);
    }
    let same = |old: &Snapshot, new: &Snapshot| {
        due.is_none_or(|at| now < at) && same_but_renewals(old, new)
    };
    let wrote = write_when_changed(&mut written.documents, path, doc, same)?;
    Ok(due.filter(|_| !wrote))
}

/// Whether the file was written.
fn write_when_changed<T: serde::Serialize>(
    written: &mut HashMap<PathBuf, (T, Left)>,
    path: PathBuf,
    new: T,
    same: impl Fn(&T, &T) -> bool,
) -> Result<bool, String> {
    let now = crate::lcpane::stamp(&path);
    if written
        .get(&path)
        .is_some_and(|(old, left)| now.is_some() && *left == now && same(old, &new))
    {
        return Ok(false);
    }
    let body = serde_json::to_string(&new).map_err(|e| e.to_string())?;
    ctx_meter::files::try_write_by_rename(&path, &body)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let left = crate::lcpane::stamp(&path);
    written.insert(path, (new, left));
    Ok(true)
}

/// The WORKING row of `old` that `new` is, when only a heartbeat can tell them apart: the lease is
/// no earlier, and nothing but it and `updated_at` differs.
fn before_heartbeat<'a>(old: &'a Snapshot, new: &Row) -> Option<&'a Row> {
    old.rows.iter().find(|o| {
        o.state == "WORKING"
            && o.lease_until.is_some()
            && new.lease_until >= o.lease_until
            && Row {
                lease_until: o.lease_until,
                updated_at: o.updated_at,
                ..new.clone()
            } == **o
    })
}

/// `new` is a later probe of what `old` shows of one account: the same windows and time to full.
fn account_probed_again(old: &AccountUsage, new: &AccountUsage) -> bool {
    let (Some(was), Some(is)) = (old.observed_at, new.observed_at) else {
        return old == new;
    };
    let full = match old.full {
        FullAt::At(at) => FullAt::At(at + (is - was)),
        other => other,
    };
    is >= was
        && *new
            == AccountUsage {
                full,
                observed_at: new.observed_at,
                ..old.clone()
            }
}

/// [`account_probed_again`] of every account, the roster unchanged.
fn probed_again(old: &[AccountUsage], new: &[AccountUsage]) -> bool {
    old.len() == new.len() && old.iter().zip(new).all(|(o, n)| account_probed_again(o, n))
}

/// A heartbeat is not a transition: it must not move its row among the recent ones.
fn keep_heartbeat_places(old: &Snapshot, new: &mut Snapshot) {
    for r in &mut new.rows {
        if let Some(o) = before_heartbeat(old, r) {
            r.updated_at = o.updated_at;
        }
    }
}

/// The pane shows a reading's age in whole minutes, so the written observation lags by under one.
const AGE_PRECISION_SECS: i64 = 60;

/// When the written `old` stops standing in for `new`'s renewals: with under half a lease left on
/// a renewed row, or [`AGE_PRECISION_SECS`] after a renewed account's written observation. Taken before
/// [`keep_heartbeat_places`], as the lease's length runs from the heartbeat's `updated_at`.
fn refresh_due(old: &Snapshot, new: &Snapshot) -> Option<i64> {
    let leases = new.rows.iter().filter_map(|r| {
        let (was, is) = (before_heartbeat(old, r)?.lease_until?, r.lease_until?);
        (is > was).then(|| was - (is - r.updated_at).max(0) / 2 + 1)
    });
    let renewed = probed_again(&old.accounts, &new.accounts);
    let readings = old
        .accounts
        .iter()
        .zip(&new.accounts)
        .filter(|(o, n)| renewed && o != n)
        .filter_map(|(o, _)| o.observed_at);
    leases
        .chain(readings.map(|at| at + AGE_PRECISION_SECS))
        .min()
}

/// [`same_but_clock`], a heartbeat's lease and a probe's observation aside.
fn same_but_renewals(old: &Snapshot, new: &Snapshot) -> bool {
    let mut o = old.clone();
    for r in &new.rows {
        if before_heartbeat(old, r).is_some() {
            for row in o
                .rows
                .iter_mut()
                .filter(|row| row.id == r.id && row.state == r.state)
            {
                row.lease_until = r.lease_until;
            }
        }
    }
    if probed_again(&old.accounts, &new.accounts) {
        o.accounts = new.accounts.clone();
    }
    same_but_clock(&o, new)
}

/// Both groups read once at `now` and written to `view_dir`, for a caller with no tiers of its own.
pub fn publish_once(env: &Env, now: i64, view_dir: &Path) -> Result<(), String> {
    let mut held = Held::default();
    gather_fast(env, now, &mut held);
    gather_slow(env, now, &mut held);
    write_document(view_dir, &held, &held, now).map(drop)
}

/// Whether `new` shows what `old` shows, the clock fields aside.
pub fn same_but_clock(old: &Snapshot, new: &Snapshot) -> bool {
    let mut o = old.clone();
    (o.now, o.good_at, o.gather_ms, o.collect_cpu_ms_s) =
        (new.now, new.good_at, new.gather_ms, new.collect_cpu_ms_s);
    // As values, not text: two maps of the same entries serialise in different orders.
    serde_json::to_value(&o).ok() == serde_json::to_value(new).ok()
}

/// A read that found the landed list still filling is a state of the list, not a failed source.
fn landed_read_failed(s: &mut Snapshot, e: LcError) {
    let text = e.to_string();
    let said = text
        .split_once(": ")
        .map_or(text.as_str(), |(_, rest)| rest);
    let said = if said.starts_with(spira_store::lc_call::LANDED_FILLING) {
        said
    } else {
        &text
    };
    if said.starts_with(spira_store::lc_call::LANDED_FILLING) {
        s.landed_filling = Some(said.to_string());
    } else {
        store_failed(s, e);
    }
}

fn store_failed(s: &mut Snapshot, e: LcError) {
    s.not_running |= matches!(e, LcError::NotRunning(_));
    s.store_errors.push(e.to_string());
}

fn lc_json(env: &Env, args: &[&str]) -> Result<Vec<serde_json::Value>, LcError> {
    let name = format!("spira-lc {}", args.join(" "));
    (env.lc)(args)
        .and_then(|t| {
            serde_json::from_str::<serde_json::Value>(&t)
                .map_err(|e| LcError::Fault(format!("{name}: {e}")))
        })
        .map(|v| v.as_array().cloned().unwrap_or_default())
}

fn plan_items(env: &Env, args: &[&str]) -> Result<Vec<serde_json::Value>, LcError> {
    let name = format!("spira-lc {}", args.join(" "));
    let v: serde_json::Value = (env.lc)(args).and_then(|t| {
        serde_json::from_str(&t).map_err(|e| LcError::Fault(format!("{name}: {e}")))
    })?;
    v["items"]
        .as_array()
        .cloned()
        .ok_or_else(|| LcError::Fault(format!("{name}: no items in the answer")))
}

fn world_plane(run_dir: &Path) -> String {
    let stamp = spira_world::halt_stamp_in(run_dir);
    let text = stamp
        .is_file()
        .then(|| std::fs::read_to_string(&stamp).unwrap_or_default());
    crate::lcview::world_line(text.as_deref())
}

fn read_tail(path: &Path, mark: &str) -> Option<Tail> {
    let meta = std::fs::metadata(path).ok()?;
    let mtime = meta
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_secs() as i64;
    let (ran, lines) = match saga::read_tail_ran(path, mark, TAIL_BYTES) {
        Ok(read) => {
            let (ran, entries) = read?;
            (ran, tail_lines(&entries, 2))
        }
        Err(refusal) => (None, vec![refusal.to_string()]),
    };
    Some(Tail { ran, lines, mtime })
}

fn home_root_and_base(reg: &Registry) -> Result<(String, String), String> {
    let name = reg.home_repo();
    let root = reg
        .root(name)
        .ok_or_else(|| format!("spira-config repo root {name}: exit 1 "))?;
    let base = reg
        .base(name)
        .ok_or_else(|| format!("spira-config repo base {name}: exit 1 "))?;
    Ok((root, base))
}

/// The base's name and the commits that name their own beads, re-read only when the base moves.
fn base_commits(
    env: &Env,
    held: &mut Option<BaseRead>,
) -> Result<(String, HashMap<String, String>), String> {
    let (root, base) = home_root_and_base(env.repos)?;
    let (root, base) = (root.trim().to_string(), base.trim().to_string());
    let repo = Path::new(&root);
    let refs = spira_config::git_refs::refs_digest(repo);
    if let (Some(refs), Some(h)) = (refs, held.as_ref()) {
        if h.refs == refs
            && h.config == env.config_digest
            && h.answer.0 == base
            && env.config_digest.is_some()
        {
            return Ok(h.answer.clone());
        }
    }
    let log = || -> Result<HashMap<String, String>, String> {
        let sha = spira_config::git_refs::sha_of(repo, &base)
            .ok_or_else(|| format!("{root}: cannot read {base}"))?;
        let out = spira_config::bounded::bounded("git")
            .arg("-C")
            .arg(repo)
            .args(["log", "--format=%H %s", "-n", "4000", &sha])
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(|e| format!("git: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "git log {base}: exit {}",
                out.status.code().unwrap_or(-1)
            ));
        }
        let mut m = HashMap::new();
        for l in String::from_utf8_lossy(&out.stdout).lines() {
            if let Some((h, subj)) = l.split_once(' ') {
                for id in own_ids(subj) {
                    m.entry(id).or_insert_with(|| h.to_string());
                }
            }
        }
        Ok(m)
    };
    let commits = match spira_config::git_refs::sha_of(repo, &base) {
        Some(tip) => {
            spira_config::git_refs::held(repo, &format!("own-bead commits {base}"), &tip, log)
        }
        None => log(),
    }?;
    if let Some(refs) = refs {
        *held = Some(BaseRead {
            config: env.config_digest,
            refs,
            answer: (base.clone(), commits.clone()),
        });
    }
    Ok((base, commits))
}

fn live_dwarves(env: &Env) -> Result<Vec<LiveDwarf>, String> {
    let units = env.units.ok_or("no unit manager to list the dwarves")?;
    let mut found = std::collections::BTreeMap::new();
    for glob in runtime::units::dwarf_globs() {
        for d in units.list(&glob).map_err(|e| e.to_string())? {
            if runtime::units::is_live_dwarf(&d.name, d.state) && d.main_pid.is_some_and(|p| p > 0)
            {
                found.insert(
                    d.name.clone(),
                    LiveDwarf {
                        unit: d.name,
                        pid: d.main_pid.unwrap_or(0) as i64,
                        started: d.since_ms.map_or(0, |ms| (ms / 1000) as i64),
                        phase: String::new(),
                    },
                );
            }
        }
    }
    Ok(found.into_values().collect())
}

fn gather_vm_runs(env: &Env, s: &mut Snapshot, last: Option<&Snapshot>) {
    let status = match env.vm_status {
        Some(read) => read().and_then(|t| {
            serde_json::from_str::<serde_json::Value>(&t)
                .map_err(|e| format!("round-vm status: {e}"))
        }),
        None => Err("round-vm status: no pool configured".to_string()),
    };
    let v = match status {
        Ok(v) => v,
        Err(e) => {
            s.errors.push(e);
            s.vm_runs = last.map(|l| l.vm_runs.clone()).unwrap_or_default();
            return;
        }
    };
    let strs = |x: &serde_json::Value| {
        x.as_array()
            .map(|a| a.iter().map(text).collect())
            .unwrap_or_default()
    };
    for l in v["leases"].as_array().cloned().unwrap_or_default() {
        s.vm_runs.push(VmRun {
            vm: text(&l["vm"]),
            since: num(&l["since"]).unwrap_or(0),
            owner: text(&l["owner"]),
            cmd: strs(&l["cmd"]),
            run: text(&l["run"]),
            held: l["held"].as_bool().unwrap_or(false),
            held_since: num(&l["held_since"]).unwrap_or(0),
        });
    }
}

fn gather_gate_runs(env: &Env, s: &mut Snapshot, held: &mut GateRead, last: Option<&Snapshot>) {
    let path = tsd::family_path(env.run_dir, "gate-run");
    let signature = std::fs::metadata(&path)
        .ok()
        .and_then(|m| Some((m.len(), m.modified().ok()?)));
    if held.signature != Some(signature) {
        let src = tsd::query::Source {
            reader: None,
            root: env.run_dir,
        };
        let from = (s.now.max(0) as u64).saturating_sub(7 * 86_400);
        match src.rows("gate-run", from) {
            Ok(rows) => (s.gate_runs, held.error) = (latest_gate_runs(&rows), None),
            Err(f) if f.code == tsd::query::ERR_NO_FAMILY => {
                (s.gate_runs, held.error) = (Default::default(), None)
            }
            Err(f) => {
                (s.gate_runs, held.error) = (
                    last.map(|l| l.gate_runs.clone()).unwrap_or_default(),
                    Some(f.message),
                )
            }
        }
        held.signature = Some(signature);
    } else {
        s.gate_runs = last.map(|l| l.gate_runs.clone()).unwrap_or_default();
    }
    if let Some(e) = &held.error {
        s.errors.push(e.clone());
    }
}

fn gather_batches(env: &Env, s: &mut Snapshot, held: &mut Held) {
    match lc_json(env, &["list", "--batches"]) {
        // BDQ_READ_CONSIDERED="the spira-lc lifecycle door (LcClient), not a bd read"
        Ok(rows) => {
            let mut by_time: Vec<(i64, String, String)> = Vec::new();
            for b in &rows {
                let at = num(&b["last_at"])
                    .or_else(|| num(&b["opened_at"]))
                    .unwrap_or(0);
                for e in b["ejected"].as_array().cloned().unwrap_or_default() {
                    if let (Some(id), Some(why)) = (e["bead_id"].as_str(), e["reason"].as_str()) {
                        by_time.push((at, id.to_string(), why.to_string()));
                    }
                }
            }
            by_time.sort();
            for (_, id, why) in by_time {
                s.eject_why.insert(id, why);
            }
            s.batches = rows
                .iter()
                .map(|b| BatchRow {
                    id: text(&b["batch_id"]),
                    state: text(&b["state"]),
                    last_at: num(&b["last_at"])
                        .or_else(|| num(&b["opened_at"]))
                        .unwrap_or(0),
                    members: b["members"]
                        .as_array()
                        .map(|arr| arr.iter().map(|x| text(&x["bead_id"])).collect())
                        .unwrap_or_default(),
                    opened_at: num(&b["opened_at"]).unwrap_or(0),
                    parent: text(&b["parent"]),
                    repo: text(&b["repo"]),
                    pr: num(&b["pr"]).unwrap_or(0),
                    phase: text(&b["phase"]),
                    progress: PassProgress::from_json(&b["progress"]),
                    run_url: b["progress"]["run_url"].as_str().unwrap_or("").to_string(),
                    log: b["progress"]["log"].as_str().unwrap_or("").to_string(),
                    eject_at: Vec::new(),
                    ejected: b["ejected"]
                        .as_array()
                        .map(|arr| {
                            arr.iter()
                                .map(|x| {
                                    x["bead_id"]
                                        .as_str()
                                        .map(String::from)
                                        .unwrap_or_else(|| text(x))
                                })
                                .collect()
                        })
                        .unwrap_or_default(),
                })
                .collect()
        }
        Err(e) => store_failed(s, e),
    }
    if let Some(b) = s
        .batches
        .iter_mut()
        .max_by_key(|b| b.opened_at.max(b.last_at))
        .filter(|b| !b.ejected.is_empty())
    {
        let key = (b.id.clone(), b.ejected.len());
        if let Some((_, at)) = held.ejects.as_ref().filter(|(k, _)| *k == key) {
            b.eject_at = at.clone();
        } else {
            match lc_json(env, &["history", &b.id, "--machine", "batch"]) {
                // BDQ_READ_CONSIDERED="the spira-lc lifecycle door (LcClient), not a bd read"
                Ok(evs) => {
                    b.eject_at = evs
                        .iter()
                        .filter(|e| {
                            e["evidence"]
                                .as_str()
                                .is_some_and(|x| x.starts_with("{\"Eject\""))
                        })
                        .filter_map(|e| num(&e["at"]))
                        .collect();
                    held.ejects = Some((key, b.eject_at.clone()));
                }
                Err(e) => store_failed(s, e),
            }
        }
    }
}

fn gather_menders(env: &Env, s: &mut Snapshot) {
    match lc_json(env, &["mending", "list", "--live"]) {
        Ok(rows) => {
            s.menders = rows
                .iter()
                .map(|m| MenderRow {
                    batch_id: text(&m["batch_id"]),
                    pass: num(&m["pass"]).unwrap_or(0),
                    suite: text(&m["suite"]),
                    state: text(&m["state"]),
                    deadline: num(&m["deadline"]),
                })
                .collect()
        }
        Err(e) => store_failed(s, e),
    }
}

/// What keeps a claimable row from a dwarf besides the lifecycle row itself.
fn gather_kept_out(env: &Env, s: &mut Snapshot) {
    s.stops = spira_config::scoped_stop::repo_stops(env.run_dir);
    s.reservations = spira_config::scoped_stop::reservations(env.run_dir);
    let ids: Vec<String> = s
        .rows
        .iter()
        .filter(|r| r.claim.is_some())
        .map(|r| r.id.clone())
        .collect();
    s.occupied = spira_claim::cli::occupied_worktrees(env.run_dir, &ids);
}

fn gather_bias(env: &Env, s: &mut Snapshot) {
    let read = (env.lc)(&["bias", "show"])
        .map_err(|e| e.to_string())
        .and_then(|t| crate::biasview::is_set(&t))
        .and_then(|set| {
            if !set {
                return Ok(None);
            }
            let t = (env.lc)(&["claimable"]).map_err(|e| e.to_string())?;
            let labels = crate::biasview::RepairLabels::KEYS
                .iter()
                .map(|k| (env.cfg)(k))
                .collect::<Result<Vec<_>, _>>()?;
            crate::biasview::BiasRead::from_claimable(
                &t,
                &crate::biasview::RepairLabels::answering(move || Ok(labels.clone())),
            )
        });
    match read {
        Ok(bias) => s.bias = bias,
        Err(e) => s.errors.push(format!("spira-lc bias: {e}")),
    }
}

fn gather_rows(env: &Env, s: &mut Snapshot) -> HashMap<i64, String> {
    let mut phases = HashMap::new();
    match lc_json(env, &["list", "--live"]) {
        // BDQ_READ_CONSIDERED="the spira-lc lifecycle door (LcClient), not a bd read"
        Ok(rows) => {
            let mut read = true;
            for r in rows {
                let (row, meta) = match live_row(&r) {
                    Ok(x) => x,
                    Err(e) => {
                        s.errors.push(format!("spira-lc list --live: {e}"));
                        read = false;
                        break;
                    }
                };
                if let (Some(pid), Some(ph)) = (
                    r["holder"].as_str().and_then(holder_pid),
                    r["dwarf_phase"].as_str(),
                ) {
                    phases.insert(pid, ph.to_string());
                }
                s.meta.insert(row.id.clone(), meta);
                s.rows.push(row);
            }
            if read {
                gather_kept_out(env, s);
                apply_claim_views(s);
                gather_bias(env, s);
            }
            s.rows_unread = !read;
        }
        Err(e) => {
            s.rows_unread = true;
            store_failed(s, e);
        }
    }
    gather_landings(env, s);
    match (env.lc)(&["ops-view", "ops_recent", "--epics"])
        .and_then(|t| {
            serde_json::from_str::<serde_json::Value>(&t)
                .map_err(|e| LcError::Fault(format!("spira-lc ops-view ops_recent: {e}")))
        })
        .map(|v| match v {
            serde_json::Value::Array(rows) => rows,
            mut o => {
                s.epics = serde_json::from_value(o["epics"].take()).unwrap_or_default();
                o["rows"].as_array().cloned().unwrap_or_default()
            }
        }) {
        Ok(rows) => {
            for r in rows {
                let repo = match repo_column(&r) {
                    Ok(repo) => repo,
                    Err(e) => {
                        s.errors.push(format!("spira-lc ops-view ops_recent: {e}"));
                        break;
                    }
                };
                let id = text(&r["bead_id"]);
                let updated_at = num(&r["updated_at"]).unwrap_or(0);
                s.meta.entry(id.clone()).or_insert_with(|| Meta {
                    title: text(&r["title"]),
                    priority: num(&r["priority"]),
                    ..Default::default()
                });
                s.rows.push(Row {
                    id,
                    state: "LANDED".into(),
                    updated_at,
                    since: num(&r["since"]).unwrap_or(updated_at),
                    repo,
                    ..Default::default()
                });
            }
        }
        Err(e) => landed_read_failed(s, e),
    }
    phases
}

fn gather_landings(env: &Env, s: &mut Snapshot) {
    match lc_json(env, &["ops-view", "ops_landed"]) {
        Ok(rows) => {
            let landing = |r: &serde_json::Value| {
                Some(Landing {
                    repo: repo_column(r).ok()?,
                    at: num(&r["at"])?,
                })
            };
            s.landings = rows.iter().map(landing).collect();
            if s.landings.is_none() {
                s.errors
                    .push("spira-lc ops-view ops_landed: a row without repo or at".into());
            }
        }
        Err(e) => landed_read_failed(s, e),
    }
}

fn gather_asks(env: &Env, s: &mut Snapshot, mail: Option<&str>) {
    s.unrecorded_trees = hel::refused::unrecorded(env.run_dir);
    match (env.lc)(&["list-asks"]).and_then(|t| crate::lcview::ask_rows(&t).map_err(LcError::Fault))
    {
        Ok(mut asks) => {
            if let Some(mail) = mail {
                let back = mail::thread::asked_back(Path::new(mail));
                for a in &mut asks {
                    a.asked_back = back.contains(&a.id);
                }
            }
            let label = s.ask_label.clone();
            if !label.is_empty() {
                for a in &asks {
                    s.meta
                        .entry(a.id.clone())
                        .or_default()
                        .labels
                        .push(label.clone());
                }
            }
            s.asks = asks;
        }
        Err(e) => {
            s.asks_error = Some(e.to_string());
            store_failed(s, e);
        }
    }
    if !s.asks.is_empty() {
        let ids = s
            .asks
            .iter()
            .map(|a| a.id.as_str())
            .collect::<Vec<_>>()
            .join(",");
        match plan_items(env, &["plan", "items", "--ids", &ids]) {
            Ok(rows) => crate::lcview::fill_asks(&mut s.asks, &mut s.meta, &rows),
            Err(e) => store_failed(s, e),
        }
    }
}

fn gather_stuck(env: &Env, s: &mut Snapshot) {
    use spira_config::batcher_condition::OWNER;
    match (env.lc)(&["condition", "list", "--owner", OWNER, "--status", "True"])
        .and_then(|t| crate::lcview::stuck_batchers(&t).map_err(LcError::Fault))
    {
        Ok(stuck) => s.batcher_stuck = Some(stuck),
        Err(e) => store_failed(s, e),
    }
}

fn gather_programs(socket: Result<String, String>, s: &mut Snapshot) {
    let asked = socket.and_then(|sock| {
        spira_config::scheduler_link::call(Path::new(sock.trim()), &["scheduler", "programs"])
    });
    match crate::lcview::stopped_programs(asked) {
        Ok(stopped) => s.programs_stopped = stopped,
        Err(e) => s.programs_error = Some(e),
    }
}

/// The broker is a unit of its own, not a program the scheduler hosts, so the unit manager is asked.
/// A unit it cannot answer for is unknown, never running.
pub fn gather_broker(
    units: Option<&dyn runtime::units::Units>,
    instance: Result<String, String>,
    s: &mut Snapshot,
) {
    let asked = instance.and_then(|i| {
        let name = spira_config::unit::unit_name("broker", "service", &i);
        let units = units.ok_or_else(|| format!("no unit manager to ask about {name}"))?;
        let found = units.list(&name).map_err(|e| e.to_string())?;
        found
            .into_iter()
            .next()
            .ok_or_else(|| format!("the unit manager lists no {name}"))
    });
    match asked {
        Ok(d) if d.state == runtime::units::UnitState::Active => {}
        Ok(d) => s.programs_stopped.push(crate::lcview::StoppedProgram {
            name: "broker".into(),
            kind: "service".into(),
            how: format!(
                "{} ({})",
                d.active_state.unwrap_or_else(|| format!("{:?}", d.state)),
                d.sub_state.unwrap_or_default()
            ),
            since_ms: d.since_ms.unwrap_or(0),
        }),
        Err(e) => s.errors.push(format!("broker: {e}")),
    }
}

const DUTY_PAGE: &str = "500";
const DUTY_PAGES_MAX: usize = 20;

pub const DUTIES_OPEN_GAUGE: &str = "spira_ops_duties_open";
pub const DUTIES_OVERDUE_GAUGE: &str = "spira_ops_duties_overdue";
pub const DUTIES_OLDEST_OPEN_SECONDS_GAUGE: &str = "spira_ops_duties_oldest_open_seconds";

fn read_duties(env: &Env) -> Result<Vec<crate::lcview::DutyRow>, LcError> {
    let mut all = Vec::new();
    let mut after: Option<String> = None;
    for _ in 0..DUTY_PAGES_MAX {
        let mut args = vec!["list-duties", "--limit", DUTY_PAGE];
        if let Some(a) = after.as_deref() {
            args.extend(["--after", a]);
        }
        let (rows, next) = crate::lcview::duty_page(&(env.lc)(&args)?).map_err(LcError::Fault)?;
        all.extend(rows);
        match next {
            Some(n) => after = Some(n),
            None => return Ok(all),
        }
    }
    Err(LcError::Fault(format!(
        "list-duties: more than {DUTY_PAGES_MAX} pages of duties"
    )))
}

fn gather_duties(env: &Env, s: &mut Snapshot) {
    match read_duties(env) {
        Ok(duties) => {
            push_duty_gauges(env, &duties, s.now);
            s.duties = duties;
        }
        Err(e) => {
            s.duties_error = Some(e.to_string());
            store_failed(s, e);
        }
    }
}

/// Sent only on a read that succeeded: an unreadable store leaves a gap in the panel, never a 0.
fn push_duty_gauges(env: &Env, duties: &[crate::lcview::DutyRow], now: i64) {
    use spira_otel::metrics::{sink_for, Point};
    let oldest = duties
        .iter()
        .map(|d| (now - d.opened_at).max(0))
        .max()
        .unwrap_or(0);
    let sink = sink_for(
        (env.cfg)("SPIRA_METRICS_ENDPOINT").ok().as_deref(),
        "cockpit-ops",
    );
    sink.push(
        &[
            Point::Gauge {
                name: DUTIES_OPEN_GAUGE,
                value: duties.len() as f64,
            },
            Point::Gauge {
                name: DUTIES_OVERDUE_GAUGE,
                value: duties.iter().filter(|d| d.overdue).count() as f64,
            },
            Point::Gauge {
                name: DUTIES_OLDEST_OPEN_SECONDS_GAUGE,
                value: oldest as f64,
            },
        ],
        &[],
    );
}

fn gather_config(env: &Env, s: &mut Snapshot, held: &mut Option<ConfigRead>) {
    let stale = match (held.as_ref(), env.config_digest) {
        (Some(h), Some(d)) => h.digest != d || !h.ceiling_pending.is_empty(),
        _ => true,
    };
    if stale {
        *held = Some(read_config(env));
    }
    if let Some(h) = held.as_ref() {
        s.release = h.release.clone();
        s.ask_label = h.ask_label.clone();
        s.operator = h.operator.clone();
        s.forge_base = h.forge_base.clone();
        s.loom_base = h.loom_base.clone();
        s.ceiling = h.ceiling;
        s.ceiling_pending = h.ceiling_pending.clone();
        s.ceiling_waits = h.ceiling_waits.clone();
    }
}

fn read_config(env: &Env) -> ConfigRead {
    let cfg = |key: &str| (env.cfg)(key).map(|v| v.trim().to_string());
    let release = env
        .release
        .and_then(|p| std::fs::canonicalize(p).ok())
        .and_then(|p| p.file_name().map(|f| f.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "?".into());
    let file_ceiling = cfg("SPIRA_MAX_LIVE_DWARVES").ok();
    let runtime_socket = (env.cfg)("SPIRA_RUNTIME_SOCKET");
    let limit = spira_config::scheduler_link::Limit::read_at(
        "SPIRA_MAX_LIVE_DWARVES",
        file_ceiling.as_deref(),
        runtime_socket.clone(),
    );
    let (ceiling_pending, ceiling_waits) = limit
        .pending()
        .map(|p| (p.config.clone(), p.waits.clone()))
        .unwrap_or_default();
    ConfigRead {
        digest: env.config_digest.unwrap_or_default(),
        release,
        ask_label: cfg("SPIRA_ASK_LABEL").unwrap_or_default(),
        mail: cfg("SPIRA_MAIL").ok().filter(|m| !m.is_empty()),
        operator: cfg("SPIRA_OPERATOR_ACTOR").unwrap_or_default(),
        trace_mark: cfg("SPIRA_TRACE_MARK")
            .ok()
            .filter(|m| !m.is_empty())
            .unwrap_or_else(|| "=== spira attempt".to_string()),
        forge_base: cfg("SPIRA_FORGE_REPO")
            .ok()
            .and_then(|r| {
                r.split_once('/')
                    .map(|(o, _)| format!("https://github.com/{o}"))
            })
            .unwrap_or_default(),
        loom_base: cfg("SPIRA_LOOM_ADDR")
            .ok()
            .filter(|a| !a.is_empty())
            .map(|a| format!("http://{}", a.replacen("0.0.0.0", "localhost", 1))),
        ceiling: limit.shown().and_then(|v| v.parse().ok()).unwrap_or(0),
        ceiling_pending,
        ceiling_waits,
        runtime_socket,
        instance: (env.cfg)("SPIRA_INSTANCE").map(|i| i.trim().to_string()),
    }
}

pub(crate) fn mtime_secs(path: &Path) -> Option<i64> {
    let m = std::fs::metadata(path).ok()?.modified().ok()?;
    Some(m.duration_since(UNIX_EPOCH).ok()?.as_secs() as i64)
}

/// The cockpit snapshot's work in flight and account usage, parsed only when its text moved.
fn gather_cockpit_env(text: Option<String>, s: &mut Snapshot, held: &mut Option<CockpitEnv>) {
    let Some(text) = text else {
        return;
    };
    if held.as_ref().is_none_or(|h| h.text != text) {
        let kv = crate::health::model::Snapshot::parse(&text);
        *held = Some(CockpitEnv {
            inflight: Inflight::from_cockpit_env(&kv),
            accounts: AccountUsage::roster_from_cockpit_env(&kv),
            text,
        });
    }
    if let Some(h) = held {
        (s.inflight, s.accounts) = (h.inflight.clone(), h.accounts.clone());
    }
}

fn finish(s: &mut Snapshot, started: std::time::Instant) {
    s.failed = s
        .errors
        .iter()
        .chain(s.store_errors.iter())
        .cloned()
        .collect();
    s.gather_ms = started.elapsed().as_millis() as u64;
}

/// Reads the fast group at `now` into `held`.
pub fn gather_fast(env: &Env, now: i64, held: &mut Held) {
    let started = std::time::Instant::now();
    let last = held.fast.take();
    let mut s = Snapshot {
        now,
        ..Default::default()
    };
    gather_config(env, &mut s, &mut held.config);
    s.repos = env
        .repos
        .all()
        .into_iter()
        .filter(|r| !r.is_empty())
        .collect();
    let phases = gather_rows(env, &mut s);
    let mail = held.config.as_ref().and_then(|c| c.mail.as_deref());
    gather_asks(env, &mut s, mail);
    gather_duties(env, &mut s);
    let socket = held.config.as_ref().map_or_else(
        || Err("the config was not read".to_string()),
        |c| c.runtime_socket.clone(),
    );
    gather_programs(socket, &mut s);
    let instance = held.config.as_ref().map_or_else(
        || Err("the config was not read".to_string()),
        |c| c.instance.clone(),
    );
    gather_broker(env.units, instance, &mut s);
    gather_stuck(env, &mut s);
    gather_batches(env, &mut s, held);
    gather_menders(env, &mut s);
    match base_commits(env, &mut held.base) {
        Ok((base, m)) => (s.base, s.on_base) = (base, m),
        Err(e) => {
            s.errors.push(e);
            if let Some(l) = &last {
                (s.base, s.on_base) = (l.base.clone(), l.on_base.clone());
            }
        }
    }
    s.world = world_plane(env.run_dir);
    s.live = match live_dwarves(env) {
        Ok(mut l) => {
            for a in l.iter_mut() {
                a.phase = phases
                    .get(&a.pid)
                    .cloned()
                    .unwrap_or_else(|| "working".into());
            }
            Some(l)
        }
        Err(e) => {
            s.errors.push(e);
            None
        }
    };
    let live_pids: Vec<i64> = s
        .live
        .as_ref()
        .map(|l| l.iter().map(|a| a.pid).collect())
        .unwrap_or_default();
    let mark = held
        .config
        .as_ref()
        .map_or_else(String::new, |c| c.trace_mark.clone());
    for r in s.rows.iter().filter(|r| {
        (r.state == "WORKING" && r.holder.is_some())
            || r.holder
                .as_deref()
                .and_then(holder_pid)
                .is_some_and(|p| live_pids.contains(&p))
    }) {
        if let Some(t) = read_tail(&env.run_dir.join(format!("{}.saga", r.id)), &mark) {
            s.tails.insert(r.id.clone(), t);
        }
    }
    gather_cockpit_env((env.snapshot)(), &mut s, &mut held.cockpit_env);
    match (env.costs)() {
        Ok(c) => s.costs = Some(c),
        Err(e) => s.costs_error = Some(e),
    }
    gather_vm_runs(env, &mut s, last.as_ref());
    gather_gate_runs(env, &mut s, &mut held.gate, last.as_ref());
    if let Some(l) = &last {
        carry_forward(&mut s, l);
    }
    finish(&mut s, started);
    held.fast = Some(s);
}

/// How long after a failed logs read it is made again: one cadence of the tier that makes it.
fn retry_secs(env: &Env) -> Result<i64, String> {
    let key = crate::snapshot::serve::MINUTE.cadence_key;
    let v = (env.cfg)(key)?;
    v.trim().parse().map_err(|e| format!("{key}={v}: {e}"))
}

/// Reads the slow group at `now` into `held`.
pub fn gather_slow(env: &Env, now: i64, held: &mut Held) {
    let started = std::time::Instant::now();
    let last = held.slow.take();
    let mut s = Snapshot {
        now,
        ..Default::default()
    };
    match lc_json(env, &["ops-graph"]) {
        Ok(rows) => {
            s.graph = rows
                .iter()
                .map(|g| GraphEdge {
                    from: text(&g["from"]),
                    event: text(&g["event"]),
                    to: text(&g["to"]),
                })
                .collect()
        }
        Err(e) => store_failed(&mut s, e),
    }
    let mut refused_due = None;
    match lc_json(env, &["ops-view", "ops_edges"]) {
        Ok(rows) => {
            refused_due = rows
                .iter()
                .filter_map(|e| num(&e["falls_at"]))
                .filter(|t| *t > now)
                .min();
            s.edges = rows
                .iter()
                .map(|e| EdgeRow {
                    kind: text(&e["kind"]),
                    from_state: text(&e["from_state"]),
                    to_state: e["to_state"].as_str().map(String::from),
                    event: e["event"].as_str().map(String::from),
                    refusal: e["refusal"].as_str().map(String::from),
                    n_1h: num(&e["n_1h"]).unwrap_or(0),
                })
                .collect()
        }
        Err(e) => store_failed(&mut s, e),
    }
    match lc_json(env, &["ops-view", "ops_dwell"]) {
        Ok(rows) => {
            s.dwell = rows
                .iter()
                .map(|d| DwellRow {
                    bead_id: text(&d["bead_id"]),
                    state: text(&d["state"]),
                    entered_at: num(&d["entered_at"]).unwrap_or(0),
                    p95_s: num(&d["p95_s"]),
                })
                .collect()
        }
        Err(e) => store_failed(&mut s, e),
    }
    let standing = last.as_ref().filter(|l| {
        l.closed
            .as_ref()
            .is_some_and(|c| now - c.at + CLOSED_24H_SLACK_SECS < CLOSED_24H_HOLD_SECS)
    });
    held.window_due = None;
    if let Some(l) = standing {
        held.window_due = l.closed.as_ref().map(|c| c.at + CLOSED_24H_HOLD_SECS);
        s.closed = l.closed.clone();
        s.edges.retain(|e| e.kind != "applied");
        s.edges
            .extend(l.edges.iter().filter(|e| e.kind == "applied").cloned());
    } else {
        match (env.logs)() {
            Ok((c, applied)) => {
                let moved = applied
                    .iter()
                    .any(|e| e.n_1h > 0)
                    .then(|| c.applied_oldest.unwrap_or(now) + EDGE_WINDOW_SECS + 1);
                let closed = c.closed_oldest.map(|at| at + DAY_SECS as i64 + 1);
                // The logs are read at most once a hold, so no earlier time is worth naming.
                held.window_due = moved
                    .into_iter()
                    .chain(closed)
                    .min()
                    .map(|at| at.max(now + CLOSED_24H_HOLD_SECS));
                s.closed = Some(Closed24h { at: now, ..c });
                s.edges.retain(|e| e.kind != "applied");
                s.edges.extend(applied);
            }
            Err(e) => {
                s.errors.push(e);
                s.closed = last.as_ref().and_then(|l| l.closed.clone());
                // A poll of a service that cannot push here, armed by the failed read.
                match retry_secs(env) {
                    Ok(wait) => held.window_due = Some(now + wait),
                    Err(e) => s.errors.push(e),
                }
            }
        }
    }
    held.window_due = held.window_due.into_iter().chain(refused_due).min();
    if let Some(l) = &last {
        carry_forward(&mut s, l);
    }
    finish(&mut s, started);
    held.slow = Some(s);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::health::sections::RATELIM_STALE_SECS;
    use runtime::units::{ScriptedUnits, UnitDetail, UnitState};
    use spira_store::lc_call::{LcClient, Reply, Transport};
    use std::os::unix::fs::MetadataExt;
    use std::sync::{Arc, LazyLock, Mutex};
    use std::time::Duration;

    fn file_stamp(path: &Path) -> Option<(u64, u64, Option<SystemTime>)> {
        std::fs::metadata(path)
            .ok()
            .map(|m| (m.ino(), m.len(), m.modified().ok()))
    }

    fn gathered_bias(
        bias_show: &'static str,
    ) -> (Option<crate::biasview::BiasRead>, Vec<String>, usize) {
        let calls = Mutex::new(0usize);
        let lc = |a: &[&str]| -> Result<String, LcError> {
            match a {
                ["bias", "show"] => Ok(bias_show.into()),
                ["claimable"] => {
                    *calls.lock().unwrap() += 1;
                    Ok(
                        r#"{"bias":{"rules":["label:a"],"set_by":"r","set_at":1},"beads":[]}"#
                            .into(),
                    )
                }
                _ => Ok("[]".into()),
            }
        };
        let dir = Path::new("run");
        let mut s = Snapshot::default();
        let cfg = |_: &str| Ok("repair-x".to_string());
        gather_bias(
            &Env {
                cfg: &cfg,
                ..env(dir, &lc)
            },
            &mut s,
        );
        let n = *calls.lock().unwrap();
        (s.bias, s.errors, n)
    }

    #[test_id(tytf8ya)]
    #[test]
    fn a_set_bias_is_read_with_the_claim_views_content_and_none_costs_no_claimable_read() {
        let (bias, errors, reads) = gathered_bias(r#"{"rules":["label:a"]}"#);
        assert_eq!(bias.unwrap().bias.rules, ["label:a"]);
        assert_eq!((errors.len(), reads), (0, 1));
        let (bias, errors, reads) = gathered_bias("null");
        assert_eq!((bias, errors.len(), reads), (None, 0, 0));
    }

    fn answered(_: &[&str]) -> Result<String, LcError> {
        Ok("[]".into())
    }

    fn no_costs() -> Result<spira_pub::costs::Costs, String> {
        Err("no costs".into())
    }

    fn env<'a>(run_dir: &'a Path, lc: &'a dyn Fn(&[&str]) -> Result<String, LcError>) -> Env<'a> {
        Env {
            run_dir,
            lc,
            units: None,
            vm_status: None,
            cfg: &undeclared,
            release: None,
            repos: &UNMAPPED,
            config_digest: None,
            logs: &no_logs,
            snapshot: &no_snapshot,
            costs: &no_costs,
        }
    }

    fn no_snapshot() -> Option<String> {
        None
    }

    fn no_logs() -> Result<(Closed24h, Vec<EdgeRow>), String> {
        Err("no logs".into())
    }

    fn undeclared(key: &str) -> Result<String, String> {
        Err(format!("{key} is not declared"))
    }

    static UNMAPPED: LazyLock<Registry> =
        LazyLock::new(|| Registry::new(None, &Default::default(), Path::new("")));

    fn registry(dir: &Path, home_repo: &str, map: &str) -> Registry {
        let env = [("SPIRA_HOME_REPO".to_string(), home_repo.to_string())].into();
        Registry::new(Some(map), &env, dir)
    }

    #[test_id(thgryfl)]
    #[test]
    fn the_base_is_read_for_the_registrys_home_repository_never_one_named_in_the_code() {
        let dir = testkit::TempDir::new("lcgather-home");
        let sim = "sim|w/sim|queue.local|local/main|||plan\n";
        let both = format!("spira|w/spira|push|origin/main|||plan\n{sim}");
        let at = |root: &str, base: &str| Ok((root.to_string(), base.to_string()));
        assert_eq!(
            home_root_and_base(&registry(dir.path(), "sim", sim)),
            at("w/sim", "local/main")
        );
        assert_eq!(
            home_root_and_base(&registry(dir.path(), "spira", &both)),
            at("w/spira", "origin/main")
        );
        assert_eq!(
            home_root_and_base(&registry(dir.path(), "elsewhere", &both)),
            Err("spira-config repo root elsewhere: exit 1 ".to_string())
        );
    }

    #[test_id(ta6v4al)]
    #[test]
    fn a_store_read_that_found_no_store_running_marks_the_snapshot_and_a_fault_does_not() {
        let mut s = Snapshot::default();
        store_failed(
            &mut s,
            LcError::Fault("spira-lc list --live: exit 2 x".into()),
        );
        assert!(!s.not_running && s.store_errors.len() == 1);
        store_failed(
            &mut s,
            LcError::NotRunning("store not running: nothing was sent".into()),
        );
        assert!(s.not_running && s.store_errors.len() == 2 && s.errors.is_empty());
    }

    #[test_id(tqg0x7l)]
    #[test]
    fn the_live_dwarves_the_scheduler_started_are_listed_through_the_unit_manager() {
        let units = ScriptedUnits::new(Arc::new(runtime::ports::VirtualClock::new(0)));
        let unit = |name: &str, state, pid| UnitDetail {
            name: name.into(),
            state,
            main_pid: pid,
            since_ms: Some(1_794_000_000_000),
            ..Default::default()
        };
        let own = "spira-run-sentinel_2dcall-builder_2d1794009721297_2d1.service";
        units.install_detail(unit(own, UnitState::Active, Some(4242)));
        units.install_detail(unit(
            "spira-run-sentinel_2dcall-builder_2d1794000000000_2d0.service",
            UnitState::Failed,
            None,
        ));
        units.install_detail(unit(
            "spira-run-landing_2dstart-landing.service",
            UnitState::Active,
            Some(77),
        ));
        units.install_detail(unit(
            "spira-dwarf-builder-1794000000.service",
            UnitState::Active,
            Some(9),
        ));
        let dir = testkit::TempDir::new("lcgather-units");
        let lc = answered;
        let e = Env {
            units: Some(&units),
            ..env(dir.path(), &lc)
        };
        let live = live_dwarves(&e).unwrap();
        assert_eq!(
            live.iter()
                .map(|d| (d.unit.as_str(), d.pid))
                .collect::<Vec<_>>(),
            [("spira-dwarf-builder-1794000000.service", 9), (own, 4242)],
            "the live dwarves of either name, never a pass or a failed one"
        );
        assert_eq!(live[1].started, 1_794_000_000);
        assert!(
            live_dwarves(&env(dir.path(), &lc)).is_err(),
            "no unit manager is an error, not no dwarves"
        );
    }

    #[test_id(tbrk5st)]
    #[test]
    fn a_stopped_broker_is_gathered_and_drawn_as_a_stopped_program_on_the_ops_pane() {
        let units = ScriptedUnits::new(Arc::new(runtime::ports::VirtualClock::new(0)));
        let broker = |state, active: &str, sub: &str| UnitDetail {
            name: "spira-broker-beta.service".into(),
            state,
            active_state: Some(active.into()),
            sub_state: Some(sub.into()),
            ..Default::default()
        };
        let dir = testkit::TempDir::new("lcgather-broker");
        let lc = answered;
        let cfg = |key: &str| match key {
            "SPIRA_INSTANCE" => Ok("beta".to_string()),
            other => undeclared(other),
        };
        let pane = |detail: UnitDetail| {
            units.install_detail(detail);
            let mut held = Held::default();
            gather_fast(
                &Env {
                    units: Some(&units),
                    cfg: &cfg,
                    ..env(dir.path(), &lc)
                },
                1_000,
                &mut held,
            );
            let s = held.fast.expect("a gathered snapshot");
            let v = crate::lcview::view(&s);
            crate::lctui::tree(&v)
                .into_iter()
                .filter(|n| n.key == "programs")
                .map(|n| n.line)
                .collect::<Vec<_>>()
        };
        let stopped = pane(broker(UnitState::Inactive, "inactive", "dead"));
        assert!(
            stopped
                .iter()
                .any(|l| l.contains("service broker stopped: inactive (dead)")),
            "{stopped:?}"
        );
        let running = pane(broker(UnitState::Active, "active", "running"));
        assert!(!running.iter().any(|l| l.contains("broker")), "{running:?}");
    }

    #[test_id(tbrk6un)]
    #[test]
    fn a_broker_the_unit_manager_cannot_answer_for_is_an_error_not_a_running_one() {
        let units = ScriptedUnits::new(Arc::new(runtime::ports::VirtualClock::new(0)));
        for units in [None, Some(&units as &dyn runtime::units::Units)] {
            let mut s = Snapshot::default();
            gather_broker(units, Ok("beta".into()), &mut s);
            assert!(s.programs_stopped.is_empty());
            assert!(
                s.errors[0].contains("spira-broker-beta.service"),
                "{:?}",
                s.errors
            );
        }
    }

    #[test_id(trifra9)]
    #[test]
    fn an_unmoved_config_digest_keeps_the_config_values_and_a_moved_one_reads_them_again() {
        let dir = testkit::TempDir::new("lcgather-config-held");
        let calls = std::cell::Cell::new(0usize);
        let cfg = |key: &str| {
            calls.set(calls.get() + 1);
            Ok(format!("{key}-{}", calls.get().min(1)))
        };
        let lc = answered;
        let mut held = Held::default();
        let at = |digest| Env {
            cfg: &cfg,
            config_digest: Some(digest),
            ..env(dir.path(), &lc)
        };
        gather_fast(&at(1), 1_000, &mut held);
        let first = calls.get();
        assert!(first >= 5, "the first pass reads the config: {first}");
        gather_fast(&at(1), 1_010, &mut held);
        assert_eq!(calls.get(), first, "an unmoved digest makes no cfg call");
        assert_eq!(held.fast().unwrap().ask_label, "SPIRA_ASK_LABEL-1");
        gather_fast(&at(2), 1_020, &mut held);
        assert!(calls.get() >= first + 5, "a moved digest reads again");
    }

    #[test_id(ts2eaho)]
    #[test]
    fn the_24h_counts_are_queried_again_only_after_their_hold() {
        let dir = testkit::TempDir::new("lcgather-closed-held");
        let queries = std::cell::Cell::new(0usize);
        let logs = || {
            queries.set(queries.get() + 1);
            Ok((Closed24h::default(), vec![]))
        };
        let lc = answered;
        let e = Env {
            logs: &logs,
            ..env(dir.path(), &lc)
        };
        let mut held = Held::default();
        gather_slow(&e, 1_000, &mut held);
        gather_slow(&e, 1_060, &mut held);
        assert_eq!(
            queries.get(),
            1,
            "a pass inside the hold answers from the last read"
        );
        assert_eq!(
            held.slow.as_ref().unwrap().closed.as_ref().map(|c| c.at),
            Some(1_000)
        );
        gather_slow(&e, 1_000 + CLOSED_24H_HOLD_SECS - 1, &mut held);
        assert_eq!(
            queries.get(),
            2,
            "a pass a hair before the hold ends reads again, as one on the hold does"
        );
    }

    #[test_id(tn1zlra)]
    #[test]
    fn a_failed_logs_read_names_a_time_one_minute_tier_cadence_on_and_is_made_again_then() {
        let dir = testkit::TempDir::new("lcgather-logs-retry");
        let up = std::cell::Cell::new(false);
        let logs = || match up.get() {
            true => Ok((
                Closed24h {
                    landed: 3,
                    ..Default::default()
                },
                vec![],
            )),
            false => Err("victorialogs: connection refused".to_string()),
        };
        let cfg = |key: &str| match key {
            "SPIRA_RUNTIME_COCKPIT_TIER_60S_SECS" => Ok("47".to_string()),
            _ => undeclared(key),
        };
        let lc = answered;
        let e = Env {
            logs: &logs,
            cfg: &cfg,
            ..env(dir.path(), &lc)
        };
        let mut held = Held::default();
        gather_slow(&e, 10_000, &mut held);
        assert_eq!(held.window_due(), Some(10_047));
        up.set(true);
        gather_slow(&e, 10_047, &mut held);
        let slow = held.slow.as_ref().unwrap();
        assert_eq!(slow.closed.as_ref().map(|c| c.landed), Some(3));
        assert!(slow.errors.is_empty(), "{:?}", slow.errors);
        assert_eq!(
            held.window_due(),
            None,
            "a read that answered ends the retries"
        );
    }

    #[test_id(tsewo7w)]
    #[test]
    fn the_log_counts_name_when_their_oldest_move_leaves_the_hour_and_when_a_held_read_ends() {
        let dir = testkit::TempDir::new("lcgather-logs-due");
        let moved = std::cell::Cell::new(2);
        let logs = || {
            Ok((
                Closed24h {
                    applied_oldest: Some(9_000),
                    ..Default::default()
                },
                vec![EdgeRow {
                    kind: "applied".into(),
                    n_1h: moved.get(),
                    ..Default::default()
                }],
            ))
        };
        let lc = answered;
        let e = Env {
            logs: &logs,
            ..env(dir.path(), &lc)
        };
        let mut held = Held::default();
        gather_slow(&e, 10_000, &mut held);
        assert_eq!(held.window_due(), Some(9_000 + EDGE_WINDOW_SECS + 1));
        gather_slow(&e, 10_060, &mut held);
        assert_eq!(held.window_due(), Some(10_000 + CLOSED_24H_HOLD_SECS));
        moved.set(0);
        gather_slow(&e, 10_000 + CLOSED_24H_HOLD_SECS, &mut held);
        assert_eq!(held.window_due(), None, "nothing counted, nothing to leave");
    }

    #[test_id(tkl7wsd)]
    #[test]
    fn a_refusal_only_hour_names_when_its_count_falls() {
        let dir = testkit::TempDir::new("lcgather-refused-due");
        let lc = |args: &[&str]| -> Result<String, LcError> {
            Ok(match args {
                ["ops-view", "ops_edges"] => serde_json::json!([
                    {"kind": "refused", "from_state": "READY", "event": "Submit",
                     "refusal": "IllegalTransition", "n_1h": "2", "falls_at": "12000"},
                ])
                .to_string(),
                _ => "[]".into(),
            })
        };
        let logs = || Ok((Closed24h::default(), vec![]));
        let e = Env {
            logs: &logs,
            ..env(dir.path(), &lc)
        };
        let mut held = Held::default();
        gather_slow(&e, 10_000, &mut held);
        assert_eq!(held.window_due(), Some(12_000));
    }

    #[test_id(tky4wn7)]
    #[test]
    fn a_closed_only_day_names_when_its_oldest_close_leaves_it() {
        let dir = testkit::TempDir::new("lcgather-closed-due");
        let logs = || {
            Ok((
                Closed24h {
                    landed: 1,
                    closed_oldest: Some(5_000),
                    ..Default::default()
                },
                vec![],
            ))
        };
        let lc = answered;
        let e = Env {
            logs: &logs,
            ..env(dir.path(), &lc)
        };
        let mut held = Held::default();
        gather_slow(&e, 10_000, &mut held);
        assert_eq!(held.window_due(), Some(5_000 + DAY_SECS as i64 + 1));
    }

    #[test_id(ti6bcsn)]
    #[test]
    fn the_base_commits_are_read_again_only_when_a_ref_or_the_config_moves() {
        let dir = testkit::TempDir::new("lcgather-base-held");
        let repo = dir.path().join("home");
        let git = |args: &[&str]| {
            let ok = std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args([
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@t",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args)
                .stdin(std::process::Stdio::null())
                .output()
                .unwrap()
                .status
                .success();
            assert!(ok, "git {args:?}");
        };
        std::fs::create_dir_all(&repo).unwrap();
        git(&["init", "-q", "-b", "main"]);
        git(&["commit", "-q", "--allow-empty", "-m", "sp-aaaaaa: first"]);
        let map = format!("sim|{}|queue.local|main|||plan\n", repo.display());
        let reg = registry(dir.path(), "sim", &map);
        let lc = answered;
        let e = |digest| Env {
            repos: &reg,
            config_digest: Some(digest),
            ..env(dir.path(), &lc)
        };
        let mut held = None;
        assert!(base_commits(&e(1), &mut held)
            .unwrap()
            .1
            .contains_key("sp-aaaaaa"));
        held.as_mut()
            .unwrap()
            .answer
            .1
            .insert("sp-marker".into(), "x".into());
        assert!(
            base_commits(&e(1), &mut held)
                .unwrap()
                .1
                .contains_key("sp-marker"),
            "unmoved refs and config answer from memory"
        );
        assert!(
            !base_commits(&e(2), &mut held)
                .unwrap()
                .1
                .contains_key("sp-marker"),
            "a moved config reads again"
        );
        held.as_mut()
            .unwrap()
            .answer
            .1
            .insert("sp-marker".into(), "x".into());
        git(&["commit", "-q", "--allow-empty", "-m", "sp-bbbbbb: second"]);
        let moved = base_commits(&e(2), &mut held).unwrap().1;
        assert!(
            moved.contains_key("sp-bbbbbb") && !moved.contains_key("sp-marker"),
            "a moved ref reads again"
        );
    }

    #[test_id(tqen8ui)]
    #[test]
    fn one_gather_writes_a_document_that_counts_the_stores_ready_bead_as_claimable() {
        let dir = testkit::TempDir::new("lcgather-once");
        let lc = |args: &[&str]| -> Result<String, LcError> {
            Ok(match args {
                ["list", "--live"] => r#"[{"bead_id":"sp-seed","state":"READY","repo":"spira","title":"standing","claim_view":{"verdict":"claimable","blocker":null,"runes":["builder"]}}]"#.into(),
                _ => "[]".into(),
            })
        };
        let view = dir.path().join("xdg/spira-cockpit");
        publish_once(&env(dir.path(), &lc), 1_000, &view).unwrap();
        let (doc, _) = crate::lcview::read_document(&view, 1_000).unwrap();
        assert_eq!(
            doc.claimable,
            Some(vec!["sp-seed".to_string()]),
            "{:?}",
            doc.failed
        );

        spira_config::scoped_stop::pause_repo(
            dir.path(),
            "spira",
            &["claims".into()],
            "pat",
            "moved",
            "u",
            1,
        )
        .unwrap();
        let tree = dir.path().join("worktree/sp-other");
        std::fs::create_dir_all(&tree).unwrap();
        std::fs::write(tree.join(hel::terminal::KEEP_MARKER), "").unwrap();
        let stopped = |args: &[&str]| -> Result<String, LcError> {
            Ok(match args {
                ["list", "--live"] => r#"[{"bead_id":"sp-seed","state":"READY","repo":"spira","claim_view":{"verdict":"stopped","blocker":null,"runes":["builder"]}},{"bead_id":"sp-other","state":"READY","repo":"spira","claim_view":{"verdict":"claimable","blocker":null,"runes":["builder"]}}]"#.into(),
                _ => "[]".into(),
            })
        };
        let cfg = |key: &str| match key {
            "SPIRA_OPERATOR_ACTOR" => Ok("pat".to_string()),
            other => undeclared(other),
        };
        let asked = Env {
            cfg: &cfg,
            ..env(dir.path(), &stopped)
        };
        publish_once(&asked, 1_001, &view).unwrap();
        let (doc, _) = crate::lcview::read_document(&view, 1_001).unwrap();
        let shown = crate::lcview::view(&doc);
        let claim = |id: &str| {
            shown
                .machine
                .iter()
                .flat_map(|m| &m.beads)
                .find(|b| b.id == id)
                .map(|b| b.claim.as_str())
        };
        assert_eq!(claim("sp-seed"), Some("stopped by you: moved"));
        assert_eq!(claim("sp-other"), Some("in use: its worktree is open"));
    }

    #[test_id(tnxvcrf)]
    #[test]
    fn the_fields_the_store_does_not_serve_come_from_the_environment_the_gather_was_handed() {
        let dir = testkit::TempDir::new("lcgather-world");
        let release = dir.path().join("rel-world");
        std::fs::create_dir_all(&release).unwrap();
        let stamp = "2026-11-20T00:00:00Z world stop";
        std::fs::write(dir.path().join("world.halted"), stamp).unwrap();
        let cfg = |key: &str| match key {
            "SPIRA_ASK_LABEL" => Ok("world-asks".to_string()),
            "SPIRA_FORGE_REPO" => Ok("world-org/spira".to_string()),
            "SPIRA_LOOM_ADDR" => Ok("0.0.0.0:7777".to_string()),
            "SPIRA_MAX_LIVE_DWARVES" => Ok("3".to_string()),
            other => Err(format!("{other} is not in the world's config")),
        };
        let repos = registry(
            dir.path(),
            "world-repo",
            "sim|w/sim|queue.local|local/main|||plan\n",
        );
        let lc = |args: &[&str]| -> Result<String, LcError> {
            Ok(match args {
                ["list-asks"] => r#"[{"ask_id":"sp-ask","title":"which world?"}]"#.into(),
                _ => "[]".into(),
            })
        };
        let logs = || victorialogs(&cfg);
        let e = Env {
            cfg: &cfg,
            release: Some(&release),
            repos: &repos,
            logs: &logs,
            ..env(dir.path(), &lc)
        };
        let view = dir.path().join("xdg/spira-cockpit");
        publish_once(&e, 1_000, &view).unwrap();
        let (doc, _) = crate::lcview::read_document(&view, 1_000).unwrap();
        assert_eq!(
            (
                doc.release.as_str(),
                doc.ask_label.as_str(),
                doc.forge_base.as_str(),
                doc.loom_base.as_deref(),
                doc.ceiling
            ),
            (
                "rel-world",
                "world-asks",
                "https://github.com/world-org",
                Some("http://localhost:7777"),
                3
            )
        );
        assert_eq!(
            doc.meta["sp-ask"].labels,
            ["world-asks"],
            "an ask row carries the world's label"
        );
        assert_eq!(doc.world, crate::lcview::world_line(Some(stamp)));
        for want in [
            "spira-config repo root world-repo",
            "SPIRA_VICTORIALOGS_URL is not in the world's config",
        ] {
            assert!(
                doc.failed.iter().any(|f| f.contains(want)),
                "{want}: {:?}",
                doc.failed
            );
        }
        assert!(doc.closed.is_none(), "{:?}", doc.closed);
    }

    /// The ask bead `mail send` creates, as its title and labels.
    #[derive(Default)]
    struct FiledAsk(std::cell::RefCell<(String, Vec<String>)>);

    impl mail::bead::Bd for FiledAsk {
        fn ensure_ask(&self, _: &str, _: &str, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn close(&self, _: &str, _: &str) -> Result<(), LcError> {
            Ok(())
        }
        fn run(&self, args: &[String], _: Option<&str>) -> mail::bead::BdOut {
            let stdout = match args[0].as_str() {
                "create" => {
                    let labels = args[3].split(',').map(String::from).collect();
                    *self.0.borrow_mut() = (args[1].clone(), labels);
                    "sp-new1\n"
                }
                _ => "[]",
            };
            mail::bead::BdOut {
                stdout: stdout.into(),
                ..Default::default()
            }
        }
    }

    const FIRST_RULING: &str = "law-scratch-disk-growth-is-refused";
    const SECOND_RULING: &str = "law-scratch-disk-proposals-need-a-measurement";

    fn filed(subject: &str, shelf: bool) -> (String, Vec<String>) {
        let dir = testkit::TempDir::new("lcgather-law");
        let root = dir.path();
        for d in ["mail/operator/new", "run", "shelf"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        for (slug, text) in [
            (
                FIRST_RULING,
                "Proposals to grow the scratch disk are refused.",
            ),
            (
                SECOND_RULING,
                "A scratch disk proposal states what was measured.",
            ),
        ] {
            std::fs::write(root.join(format!("shelf/{slug}.txt")), text).unwrap();
        }
        let env = mail::env::Env {
            mail_root: root.join("mail"),
            kinds_dir: root.join("kinds"),
            index_file: root.join("index"),
            mute: false,
            loom_budget_ms: 1000,
            repeat_window_s: 0,
            tidy_fresh_s: 0,
            id_prefix: "sp".into(),
            ask_label: "needs-x".into(),
            db: "db".into(),
            bd_conn_retries: 0,
            operator_actor: "op".into(),
            run_dir: root.join("run"),
            home: root.to_path_buf(),
            mail_from: None,
            lint_considered: Some("test".into()),
            repeat_considered: Some("test".into()),
            operator_considered: None,
            statute_guards: String::new(),
            statute_dir: root.join(if shelf { "shelf" } else { "no-shelf" }),
            statute_considered: None,
            allow_blocking: false,
            bead_id: None,
            lock_timeout_ms: 1000,
            condition: None,
        };
        let args = mail::cmds::SendArgs {
            mailbox: "operator",
            from: None,
            subject,
            kind: "question",
            default: "refuse",
            class: "policy",
            bead: "",
            urgent: false,
            digest: false,
            dry_run: false,
            requested_by: "",
        };
        let body = "## Class basis\nit is policy\n## What was read\nthe statutes\n";
        let ask = FiledAsk::default();
        mail::cmds::send(&ask, &env, &args, body.into()).unwrap();
        ask.0.into_inner()
    }

    fn pane(title: &str, labels: &[String], width: usize) -> String {
        let dir = testkit::TempDir::new("lcgather-law-pane");
        let asks = serde_json::json!([{"ask_id": "sp-new1", "title": title}]).to_string();
        let items = serde_json::json!({"items": [{"id": "sp-new1", "labels": labels}]}).to_string();
        let lc = |args: &[&str]| -> Result<String, LcError> {
            Ok(match args {
                ["list-asks"] => asks.clone(),
                ["plan", "items", "--ids", "sp-new1"] => items.clone(),
                _ => "[]".into(),
            })
        };
        let view = dir.path().join("view");
        publish_once(&env(dir.path(), &lc), 1_000, &view).unwrap();
        let (doc, _) = crate::lcview::read_document(&view, 1_000).unwrap();
        let ui = crate::lctui::Ui::default();
        let frame = crate::lctui::layout(&crate::lcview::view(&doc), &ui, width, 40);
        let ansi = regex::Regex::new("\x1b\\[[0-9;]*m").unwrap();
        let lines: Vec<_> = frame
            .lines
            .iter()
            .map(|l| ansi.replace_all(l, "").into_owned())
            .collect();
        lines.join("\n")
    }

    // covers: UC-operator-channel-15
    #[test_id(t5hw8qd)]
    #[test]
    fn the_pane_says_a_question_was_asked_back_until_someone_replies() {
        let dir = testkit::TempDir::new("lcgather-asked-back");
        let thread = dir.path().join("mail/thread/cur");
        std::fs::create_dir_all(&thread).unwrap();
        let said = |name: &str, kind: &str| {
            let raw = format!("X-Spira-Thread: sp-ask\n{kind}\nwords\n");
            std::fs::write(thread.join(name), raw).unwrap();
        };
        let mail = dir.path().join("mail").to_string_lossy().into_owned();
        let cfg = |key: &str| match key {
            "SPIRA_MAIL" => Ok(mail.clone()),
            _ => Err("unset".to_string()),
        };
        let lc = |args: &[&str]| -> Result<String, LcError> {
            Ok(match args {
                ["list-asks"] => r#"[{"ask_id":"sp-ask","title":"which world?"}]"#.into(),
                _ => "[]".into(),
            })
        };
        let note = || {
            let mut held = Held::default();
            let e = Env {
                cfg: &cfg,
                ..env(dir.path(), &lc)
            };
            gather_fast(&e, 1_000, &mut held);
            crate::lcview::view(held.fast().unwrap()).decide[0]
                .note
                .clone()
        };
        said("m1", "X-Spira-Kind: ask-back\n");
        assert_eq!(note(), "you asked something back");
        std::thread::sleep(std::time::Duration::from_millis(20));
        said("m2", "");
        assert_eq!(note(), "");
    }

    #[test_id(tlw4q7m)]
    #[test]
    fn a_filed_questions_line_on_the_pane_says_what_law_was_found_however_long_it_is() {
        let long = format!("Grow the scratch disk {}?", "and then ".repeat(70));
        let (ruled_title, ruled) = filed(&long, true);
        let (none_title, none) = filed("Rename the zebra?", true);
        let (failed_title, failed) = filed("Rename the zebra?", false);
        for width in [163, 70] {
            let p = pane(&ruled_title, &ruled, width);
            assert!(p.contains(&format!("law: {FIRST_RULING}")), "{p}");
            assert!(p.contains(SECOND_RULING) || p.contains("(+1 more)"), "{p}");
            let p = pane(&none_title, &none, width);
            assert!(p.contains("law: none found"), "{p}");
            let p = pane(&failed_title, &failed, width);
            assert!(p.contains("law: lookup failed"), "{p}");
        }
    }

    #[test_id(tlw4r2d)]
    #[test]
    fn a_question_recording_no_lookup_claims_nothing_and_one_naming_rulings_in_its_title_shows_them(
    ) {
        let p = pane("Grow the disk?", &[], 163);
        assert!(p.contains("Grow the disk?") && !p.contains("law:"), "{p}");
        let p = pane("Grow the disk? — rulings found: law-a, law-b", &[], 163);
        assert!(p.contains("law: law-a, law-b"), "{p}");
        assert!(!p.contains("rulings found"), "{p}");
    }

    fn duty_json(id: &str, opened_at: i64, overdue: bool) -> String {
        format!(
            r#"{{"duty_id":"{id}","owner":"concierge","text":"t {id}","opened_at":{opened_at},"overdue":{overdue}}}"#
        )
    }

    #[test_id(tx3b7qd)]
    #[test]
    fn the_open_overdue_and_oldest_age_of_the_duties_are_pushed_as_gauges_and_shown_in_the_view() {
        let dir = testkit::TempDir::new("lcgather-duties");
        let cap = spira_otel::metrics::fixture::Capture::start();
        let cfg = |key: &str| {
            if key == "SPIRA_METRICS_ENDPOINT" {
                Ok(cap.addr.clone())
            } else {
                undeclared(key)
            }
        };
        let pages = [
            format!(
                r#"{{"duties":[{}],"next":"d2"}}"#,
                duty_json("d1", 900, false)
            ),
            format!(
                r#"{{"duties":[{},{}],"next":null}}"#,
                duty_json("d2", 400, true),
                duty_json("d3", 700, false)
            ),
        ];
        let lc = |args: &[&str]| -> Result<String, LcError> {
            Ok(match args {
                ["list-duties", "--limit", _] => pages[0].clone(),
                ["list-duties", "--limit", _, "--after", "d2"] => pages[1].clone(),
                _ => "[]".into(),
            })
        };
        let e = Env {
            cfg: &cfg,
            ..env(dir.path(), &lc)
        };
        let mut held = Held::default();
        gather_fast(&e, 1_000, &mut held);
        let s = held.fast().unwrap();
        let v = crate::lcview::view(s);
        assert_eq!(
            (
                v.duties.open,
                v.duties.overdue,
                v.duties.oldest_overdue.map(|d| d.id)
            ),
            (3, 1, Some("d2".into())),
            "{:?}",
            s.duties_error
        );
        let got: std::collections::BTreeMap<String, f64> = cap
            .samples(3)
            .into_iter()
            .map(|m| (m.name, m.value))
            .collect();
        assert_eq!(got.get(DUTIES_OPEN_GAUGE), Some(&3.0), "{got:?}");
        assert_eq!(got.get(DUTIES_OVERDUE_GAUGE), Some(&1.0));
        assert_eq!(got.get(DUTIES_OLDEST_OPEN_SECONDS_GAUGE), Some(&600.0));
    }

    #[test_id(tv5h1ya)]
    #[test]
    fn an_unreadable_duty_list_is_an_error_in_the_view_and_pushes_no_gauge() {
        let dir = testkit::TempDir::new("lcgather-duties-down");
        let cap = spira_otel::metrics::fixture::Capture::start();
        let cfg = |key: &str| {
            if key == "SPIRA_METRICS_ENDPOINT" {
                Ok(cap.addr.clone())
            } else {
                undeclared(key)
            }
        };
        let lc = |args: &[&str]| -> Result<String, LcError> {
            match args {
                ["list-duties", ..] => Err(LcError::Fault("store down".into())),
                _ => Ok("[]".into()),
            }
        };
        let e = Env {
            cfg: &cfg,
            ..env(dir.path(), &lc)
        };
        let mut held = Held::default();
        gather_fast(&e, 1_000, &mut held);
        let v = crate::lcview::view(held.fast().unwrap());
        assert!(
            v.duties
                .error
                .as_deref()
                .is_some_and(|e| e.contains("store down")),
            "{:?}",
            v.duties
        );
        spira_otel::metrics::sink_for(Some(&cap.addr), "fixture").push(
            &[spira_otel::metrics::Point::Gauge {
                name: "fixture_after_gather",
                value: 1.0,
            }],
            &[],
        );
        let got = cap.samples(1);
        assert!(
            got.iter().any(|m| m.name == "fixture_after_gather"),
            "the capture saw the push after the gather: {got:?}"
        );
        assert!(
            got.iter().all(|m| !m.name.starts_with("spira_ops_duties")),
            "a failed read sends no zero: {got:?}"
        );
    }

    #[test_id(tr2d6ne)]
    #[test]
    fn the_bead_store_dashboard_has_a_panel_querying_the_three_duty_gauges_by_name() {
        let board: serde_json::Value = serde_json::from_str(include_str!(
            "../../../spira/metrics/grafana/dashboards/bead-store.json"
        ))
        .unwrap();
        let panel = board["panels"].as_array().unwrap().iter().find(|p| {
            let exprs: String = p["targets"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|t| t["expr"].as_str())
                .collect();
            [
                DUTIES_OPEN_GAUGE,
                DUTIES_OVERDUE_GAUGE,
                DUTIES_OLDEST_OPEN_SECONDS_GAUGE,
            ]
            .iter()
            .all(|g| exprs.contains(g))
        });
        assert!(panel.is_some(), "no panel queries all three duty gauges");
    }

    /// The requests it was asked; its sender is never dropped, so a long watch is held open for the process.
    struct Counting(Mutex<Vec<String>>, Mutex<std::sync::mpsc::Receiver<()>>);

    impl Counting {
        fn new() -> Self {
            let (end, ended) = std::sync::mpsc::channel();
            std::mem::forget(end);
            Counting(Mutex::new(Vec::new()), Mutex::new(ended))
        }
    }

    impl Transport for Counting {
        fn exchange(&self, argv: &[String], _: Option<&str>, _: Duration) -> Result<Reply, String> {
            self.0.lock().unwrap().push(argv.join(" "));
            let out = match argv[0].as_str() {
                "rc" => r#"{"ok":{"items":[],"list_rev":5}}"#.to_string(),
                "watch" => {
                    if argv.windows(2).any(|w| w[0] == "--wait-ms" && w[1] != "0") {
                        let _ = self.1.lock().unwrap().recv();
                    }
                    r#"{"progress_rev":5}"#.to_string()
                }
                _ => "[]".to_string(),
            };
            Ok(Reply {
                code: 0,
                out,
                err: String::new(),
                read_ended: false,
            })
        }
    }

    #[test_id(tc3yv6k)]
    #[test]
    fn a_raised_batcher_condition_is_gathered_onto_the_pane_and_an_unread_one_is_an_error() {
        let dir = testkit::TempDir::new("lcgather-stuck");
        let raised = |a: &[&str]| -> Result<String, LcError> {
            Ok(match a {
                ["condition", "list", "--owner", "batcher", "--status", "True"] => {
                    r#"{"rev":1,"conditions":[{"key":"repo-a","message":"lock held"}]}"#
                }
                _ => "[]",
            }
            .into())
        };
        let mut held = Held::default();
        gather_fast(&env(dir.path(), &raised), 1_000, &mut held);
        let v = crate::lcview::view(held.fast.as_ref().unwrap());
        assert_eq!(v.batcher_stuck.len(), 1);
        assert_eq!(v.batcher_stuck[0].why, "lock held");
        gather_fast(&env(dir.path(), &answered), 1_005, &mut held);
        let kept = held.fast.as_ref().unwrap();
        assert_eq!(kept.batcher_stuck.as_ref().map(Vec::len), Some(1));
    }

    #[test_id(tpnit22)]
    #[test]
    fn a_second_gather_with_no_store_change_sends_no_live_or_round_list() {
        let store = Arc::new(Counting::new());
        let views = store_view::install(Arc::new(store_view::Projection::new(
            LcClient::over(store.clone(), true),
            Duration::from_secs(30),
            Arc::new(std::time::Instant::now),
        )));
        views.load().unwrap();
        let watcher = views.clone();
        std::thread::spawn(move || {
            watcher.run(&std::sync::atomic::AtomicBool::new(false), &mut |_| {})
        });
        // clock-safe: a cap on the wait for the watch thread to start
        for _ in 0..6000 {
            let watched_long = store
                .0
                .lock()
                .unwrap()
                .iter()
                .any(|a| a.starts_with("watch ") && a.contains("--wait-ms 30000"));
            if views.watching() && watched_long {
                break;
            }
            // clock-safe: a poll interval under that cap
            std::thread::sleep(Duration::from_millis(5));
        }
        let read = |a: &[&str]| store_view::held_read(a).unwrap_or_else(|| Ok("[]".to_string()));
        let dir = testkit::TempDir::new("lcgather-held");
        let mut held = Held::default();
        gather_fast(&env(dir.path(), &read), 1_000, &mut held);
        let loaded = store.0.lock().unwrap().len();
        gather_fast(&env(dir.path(), &read), 1_005, &mut held);
        let sent = store.0.lock().unwrap().clone();
        assert!(
            !sent[loaded..]
                .iter()
                .any(|a| a.starts_with("list --live") || a.starts_with("list --batches")),
            "{sent:?}"
        );
        assert!(
            sent.iter()
                .any(|a| a.starts_with("watch ") && a.contains("--wait-ms 30000")),
            "{sent:?}"
        );
    }

    /// The cockpit body of a roster, each account `(seven-day percent, observed)`.
    fn roster(accounts: &[(i64, i64)]) -> String {
        let mut body = format!("SP_RATELIM_N='{}'\n", accounts.len());
        for (i, (pct, observed)) in accounts.iter().enumerate() {
            body += &format!("SP_RATELIM{i}_NAME='a{i}'\nSP_RATELIM{i}_7D_PCT='{pct}'\nSP_RATELIM{i}_7D_ETA='100630'\nSP_RATELIM{i}_7D_MIN='900000'\nSP_RATELIM{i}_AGE='{observed}'\n");
        }
        body
    }

    // covers: UC-cockpit-observability-52
    #[test_id(tr0lnah)]
    #[test]
    fn one_accounts_renewal_is_held_back_and_anothers_moved_percent_is_written_at_once() {
        let dir = testkit::TempDir::new("lcgather-roster");
        let lc = answered;
        let retained = std::cell::RefCell::new(String::new());
        let snapshot = || Some(retained.borrow().clone());
        let mut passes = Passes::new(Env {
            snapshot: &snapshot,
            ..env(dir.path(), &lc)
        });
        let mut at = |now: i64, accounts: &[(i64, i64)]| {
            *retained.borrow_mut() = roster(accounts);
            let due = passes.at(now);
            (passes.writes, due)
        };
        assert_eq!(at(1_000, &[(13, 1_000), (20, 100)]).0, 1);
        assert_eq!(
            at(1_010, &[(13, 1_010), (20, 100)]),
            (1, Some(1_060)),
            "due from the renewed account's observation, not the idle one's"
        );
        assert_eq!(at(1_020, &[(13, 1_020), (21, 1_020)]).0, 2);
    }

    /// The cockpit body of a roster of one, its seven-day window alone.
    fn one_account(pct: i64, reset: i64, observed: i64) -> String {
        format!("SP_RATELIM_N='1'\nSP_RATELIM0_NAME='builder'\nSP_RATELIM0_7D_PCT='{pct}'\nSP_RATELIM0_7D_ETA='100630'\nSP_RATELIM0_7D_MIN='{reset}'\nSP_RATELIM0_AGE='{observed}'\n")
    }

    /// What the view holds of [`one_account`] at 13 percent.
    fn builder_read(full: i64, reset: i64, observed: i64) -> AccountUsage {
        AccountUsage {
            name: "builder".into(),
            five_hour: Default::default(),
            seven_day: crate::lcview::UsageWindow {
                pct: Some(13),
                resets_at: Some(reset),
            },
            full: crate::lcview::FullAt::At(full),
            observed_at: Some(observed),
            kind: "?".into(),
            ..Default::default()
        }
    }

    // covers: UC-cockpit-observability-52
    #[test_id(tg318ce)]
    #[test]
    fn one_gather_fills_the_week_from_the_files_the_runtime_keeps() {
        let dir = testkit::TempDir::new("lcgather-week");
        let lc = answered;
        let mut none = Held::default();
        gather_fast(&env(dir.path(), &lc), 2_000_000_000, &mut none);
        assert_eq!(none.fast.unwrap().accounts, Vec::new());

        let broker = testkit::broker::Broker::up();
        let body = one_account(13, 2_000_000_000 + 8_970 * 60, 2_000_000_000);
        testkit::broker::retain(
            broker.socket(),
            &[(
                "cockpit/snapshot".into(),
                spira_pub::cockpit::payload(&body).to_string(),
            )],
        );
        let snapshot = || spira_pub::cockpit::read(broker.socket()).ok();
        let mut held = Held::default();
        gather_fast(
            &Env {
                snapshot: &snapshot,
                ..env(dir.path(), &lc)
            },
            2_000_000_000,
            &mut held,
        );
        let both = held.fast.unwrap();
        let now = 2_000_000_000;
        assert_eq!(
            both.accounts,
            [builder_read(now + 100_630, now + 8_970 * 60, now)]
        );
    }

    // covers: UC-cockpit-observability-52
    #[test_id(tr42j7j)]
    #[test]
    fn both_accounts_of_a_cockpit_body_reach_the_view() {
        let dir = testkit::TempDir::new("lcgather-accounts");
        let lc = answered;
        let account = |i: usize, name: &str, pct: i64| {
            format!("SP_RATELIM{i}_NAME='{name}'\nSP_RATELIM{i}_5H_PCT='-'\nSP_RATELIM{i}_5H_MIN='-'\nSP_RATELIM{i}_7D_PCT='{pct}'\nSP_RATELIM{i}_7D_MIN='900000'\nSP_RATELIM{i}_7D_ETA='?'\nSP_RATELIM{i}_AGE='993'\n")
        };
        let body = format!(
            "SP_RATELIM_N='2'\n{}{}",
            account(0, "builder", 99),
            account(1, "builder2", 93)
        );
        let snapshot = || Some(body.clone());
        let mut held = Held::default();
        gather_fast(
            &Env {
                snapshot: &snapshot,
                ..env(dir.path(), &lc)
            },
            1_000,
            &mut held,
        );
        let doc = serde_json::to_value(held.fast.unwrap()).unwrap();
        let names: Vec<&str> = doc["accounts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|a| a["name"].as_str())
            .collect();
        assert_eq!(names, ["builder", "builder2"], "{doc}");
    }

    // covers: UC-cockpit-observability-52
    #[test_id(teevrvf)]
    #[test]
    fn another_tiers_publish_neither_moves_the_week_nor_keeps_a_stopped_probe_fresh() {
        let dir = testkit::TempDir::new("lcgather-week-republish");
        let lc = answered;
        let retained = std::cell::RefCell::new(String::new());
        let snapshot = || Some(retained.borrow().clone());
        let e = Env {
            snapshot: &snapshot,
            ..env(dir.path(), &lc)
        };
        let mut held = Held::default();
        let mut at = |now: i64| {
            let body = format!(
                "SP_AT='{now}'\n{}",
                one_account(13, 1_000 + 8_970 * 60, 993)
            );
            *retained.borrow_mut() = body;
            gather_fast(&e, now, &mut held);
            held.fast.clone().unwrap().accounts
        };
        let first = at(1_005);
        assert_eq!(first, [builder_read(101_623, 1_000 + 8_970 * 60, 993)]);
        assert_eq!(
            at(5_000),
            first,
            "the snapshot was republished and the probe did not run"
        );
    }

    #[test_id(t3z239u)]
    #[test]
    fn the_gate_runs_are_read_again_only_when_their_family_file_changes() {
        let dir = testkit::TempDir::new("lcgather-gate");
        let path = tsd::family_path(dir.path(), "gate-run");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let row = |bead: &str| {
            format!(
                "{{\"ts\":\"2026-11-20T00:00:00Z\",\"bead\":\"{bead}\",\"phases\":\"build 1s\"}}\n"
            )
        };
        let now = tsd::parse_ts("2026-11-21T00:00:00Z").unwrap() as i64;
        std::fs::write(&path, row("sp-a")).unwrap();
        let mtime = std::fs::metadata(&path).unwrap().modified().unwrap();
        let lc = answered;
        let e = env(dir.path(), &lc);
        let mut held = Held::default();
        let beads = |h: &Held| {
            h.fast
                .as_ref()
                .unwrap()
                .gate_runs
                .keys()
                .cloned()
                .collect::<Vec<_>>()
        };
        gather_fast(&e, now, &mut held);
        assert_eq!(beads(&held), ["sp-a"]);
        std::fs::write(&path, row("sp-b")).unwrap();
        std::fs::File::open(&path)
            .unwrap()
            .set_modified(mtime)
            .unwrap();
        gather_fast(&e, now + 5, &mut held);
        assert_eq!(
            beads(&held),
            ["sp-a"],
            "a file of the same length and time is not read again"
        );
        std::fs::write(&path, format!("{}{}", row("sp-b"), row("sp-c"))).unwrap();
        gather_fast(&e, now + 10, &mut held);
        assert_eq!(beads(&held), ["sp-b", "sp-c"]);
    }

    #[test_id(txuldnn)]
    #[test]
    fn the_collectors_cost_is_set_on_the_fast_answer_only_once_there_is_one() {
        let mut held = Held::default();
        held.set_collect_cpu_ms_s(Some(5));
        assert!(held.fast().is_none());
        held.fast = Some(Snapshot::default());
        held.set_collect_cpu_ms_s(Some(5));
        assert_eq!(held.fast().unwrap().collect_cpu_ms_s, Some(5));
    }

    #[test_id(tjg148t)]
    #[test]
    fn a_failed_vm_read_keeps_the_last_vms_and_names_the_error_and_a_clock_alone_changes_nothing() {
        let dir = testkit::TempDir::new("lcgather-vm");
        let lc = answered;
        let status = || {
            Ok::<String, String>(serde_json::json!({"leases": [{"vm": "109", "since": 100, "owner": "5@1", "cmd": [], "run": "r-1", "held": false}], "vms": []}).to_string())
        };
        let down = || Err::<String, String>("round-vm: state unreadable".into());
        let mut held = Held::default();
        gather_fast(
            &Env {
                vm_status: Some(&status),
                ..env(dir.path(), &lc)
            },
            1_000,
            &mut held,
        );
        let first = held.fast.clone().unwrap();
        assert_eq!((first.vm_runs.len(), first.vm_runs[0].since), (1, 100));
        gather_fast(
            &Env {
                vm_status: Some(&down),
                ..env(dir.path(), &lc)
            },
            1_010,
            &mut held,
        );
        let after = held.fast.clone().unwrap();
        assert_eq!(after.vm_runs.len(), 1, "the last read stands in");
        assert!(
            after.errors.iter().any(|e| e.contains("state unreadable")),
            "{:?}",
            after.errors
        );
        assert!(
            same_but_clock(&first, &{
                let mut moved = first.clone();
                (moved.now, moved.good_at, moved.gather_ms) = (9, 9, 9);
                moved
            }),
            "only the clock fields moved"
        );
        let mut metered = first.clone();
        metered.collect_cpu_ms_s = Some(77);
        assert!(
            same_but_clock(&first, &metered),
            "the collectors' cost alone does not rewrite the document"
        );
        let mut changed = first.clone();
        changed.vm_runs[0].since += 1;
        assert!(
            !same_but_clock(&first, &changed),
            "a VM's start is part of what the document shows"
        );
    }

    #[test_id(te0956i)]
    #[test]
    fn a_pass_where_only_the_clock_moved_leaves_the_document_alone_and_a_moved_value_rewrites_it() {
        let dir = testkit::TempDir::new("lcgather-untouched");
        let view = dir.path().join("spira-cockpit");
        let path = crate::lcview::document_path(&view);
        let held = |now: i64, world: &str| Held {
            fast: Some(Snapshot {
                now,
                world: world.into(),
                ..Default::default()
            }),
            slow: Some(Snapshot {
                now,
                ..Default::default()
            }),
            ..Default::default()
        };
        write_document(&view, &held(10, "running"), &held(10, "running"), 10).unwrap();
        let long_ago = UNIX_EPOCH + Duration::from_secs(1_000);
        std::fs::File::open(&path)
            .unwrap()
            .set_modified(long_ago)
            .unwrap();
        let before = file_stamp(&path);
        write_document(&view, &held(15, "running"), &held(15, "running"), 15).unwrap();
        assert_eq!(file_stamp(&path), before, "neither rewritten nor touched");
        write_document(&view, &held(20, "halted"), &held(20, "halted"), 20).unwrap();
        assert_ne!(file_stamp(&path), before);
        std::fs::remove_file(&path).unwrap();
        write_document(&view, &held(25, "halted"), &held(25, "halted"), 25).unwrap();
        assert!(path.is_file(), "a document that is gone is written again");
    }

    #[test_id(tbow9ih)]
    #[test]
    fn a_saga_of_another_version_or_with_a_broken_line_is_shown_refused_by_name() {
        let dir = testkit::TempDir::new("lcgather-refused-saga");
        let version = saga::make::opened().replace("\"version\":1", "\"version\":2");
        for (name, text, line) in [
            ("version.saga", version, 1),
            ("broken.saga", saga::make::opened() + "{not an entry\n", 2),
        ] {
            let log = dir.path().join(name);
            std::fs::write(&log, text).unwrap();
            let tail = read_tail(&log, "=== spira attempt").unwrap();
            let named = format!("refused saga {}:{line}:", log.display());
            assert!(tail.lines[0].contains(&named), "{:?}", tail.lines);
        }
    }

    #[test_id(trxubxe)]
    #[test]
    fn another_tools_saga_is_read_from_its_tail() {
        macro_rules! acp {
            ($($name:literal),*) => {[$((
                $name,
                include_str!(concat!("../../../saga/tests/fixtures/acp/", $name, ".saga")),
            )),*]};
        }
        let dir = testkit::TempDir::new("lcgather-acp");
        for (name, text) in acp!(
            "agy-never-answered",
            "agy-refused-then-told-why",
            "codex-refused-then-told-why"
        ) {
            let log = dir.path().join(name);
            std::fs::write(&log, text).unwrap();
            let tail = read_tail(&log, "=== spira attempt").unwrap();
            assert!(!tail.lines.is_empty(), "{name}");
            assert!(!tail.lines[0].contains("refused saga"), "{:?}", tail.lines);
        }
    }

    #[test_id(tab8p5s)]
    #[test]
    fn a_working_beads_growing_log_reaches_the_pane_without_rewriting_the_document() {
        let dir = testkit::TempDir::new("lcgather-tails");
        let view = dir.path().join("spira-cockpit");
        let path = crate::lcview::document_path(&view);
        let log = dir.path().join("sp-w.saga");
        let said = |lines: &[&str], mtime: u64| {
            let body = saga::make::opened()
                + &lines
                    .iter()
                    .map(|l| saga::make::said(l))
                    .collect::<String>();
            std::fs::write(&log, body).unwrap();
            std::fs::File::open(&log)
                .unwrap()
                .set_modified(UNIX_EPOCH + Duration::from_secs(mtime))
                .unwrap();
        };
        let state = std::cell::Cell::new("WORKING");
        let lc = |args: &[&str]| -> Result<String, LcError> {
            Ok(match args {
                ["list", "--live"] => format!(
                    r#"[{{"bead_id":"sp-w","state":"{}","holder":"dwarf-x@7.1","repo":"spira","title":"t","since":900,"updated_at":900}}]"#,
                    state.get()
                ),
                _ => "[]".into(),
            })
        };
        let e = env(dir.path(), &lc);
        let mut held = Held::default();
        let mut pass = |now: i64| {
            gather_fast(&e, now, &mut held);
            gather_slow(&e, now, &mut held);
            write_document(&view, &held, &held, now).unwrap();
        };
        let drawn = |now: i64| {
            let v = crate::lcpane::read_view(&view, now, None).unwrap();
            let it = &v.now_items[0];
            (it.out.clone(), it.out_age.clone(), it.out_level.clone())
        };

        said(&["first line"], 1_000);
        pass(1_010);
        let row = &crate::lcpane::read_view(&view, 1_010, None)
            .unwrap()
            .now_items[0];
        assert_eq!(
            row.ran, "stand-in untold",
            "the row names the tool and model"
        );
        let v = crate::lcpane::read_view(&view, 1_010, None).unwrap();
        let text = crate::lcview::render(&v, 120).join("\n");
        let head = crate::lctui::tree(&v);
        assert!(
            text.contains("stand-in untold") && format!("{head:?}").contains("stand-in untold"),
            "{text}\n{head:?}"
        );
        assert_eq!(
            drawn(1_010),
            (
                vec!["first line".to_string()],
                crate::lcview::age(10),
                "ok".to_string()
            )
        );
        std::fs::File::open(&path)
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_secs(1_010))
            .unwrap();
        let before = file_stamp(&path);

        said(&["first line", "second line"], 1_020);
        pass(1_025);
        assert_eq!(
            file_stamp(&path),
            before,
            "only the log moved: the document is neither rewritten nor touched"
        );
        assert_eq!(
            drawn(1_027),
            (
                vec!["first line".to_string(), "second line".to_string()],
                crate::lcview::age(7),
                "ok".to_string()
            )
        );
        let (_, untouched) = crate::lcview::read_document(&view, 2_000_000_000).unwrap();
        assert!(
            untouched < 2_000_000_000 - 1_010,
            "output written since keeps a quiet document current: {untouched}"
        );

        state.set("SUBMITTED");
        pass(1_030);
        assert_ne!(file_stamp(&path), before, "a row's state changed");
    }

    // covers: UC-cockpit-observability-54
    #[test_id(tt4is5k)]
    #[test]
    fn the_weeks_landings_are_read_and_a_failed_read_leaves_them_unknown() {
        let dir = testkit::TempDir::new("lcgather-landed");
        let read = |lc: &dyn Fn(&[&str]) -> Result<String, LcError>| {
            let mut held = Held::default();
            gather_fast(&env(dir.path(), lc), 1_000, &mut held);
            let s = held.fast.unwrap();
            (s.landings, s.rows_unread)
        };
        let answers = |args: &[&str]| -> Result<String, LcError> {
            Ok(match args {
                ["ops-view", "ops_landed"] => r#"[{"bead_id":"sp-a","repo":"alpha","at":"900"}]"#,
                _ => "[]",
            }
            .into())
        };
        let landed = Landing {
            repo: "alpha".into(),
            at: 900,
        };
        assert_eq!(read(&answers), (Some(vec![landed]), false));
        let fails = |_: &[&str]| Err(LcError::Fault("down".into()));
        assert_eq!(read(&fails), (None, true));
    }

    #[test_id(tf1l9n2)]
    #[test]
    fn a_landed_list_still_filling_is_said_once_with_its_progress_and_is_not_a_failed_source() {
        let dir = testkit::TempDir::new("lcgather-filling");
        let read = |lc: &dyn Fn(&[&str]) -> Result<String, LcError>| {
            let mut held = Held::default();
            gather_fast(&env(dir.path(), lc), 1_000, &mut held);
            held.fast.unwrap()
        };
        let filling = |args: &[&str]| -> Result<String, LcError> {
            match args {
                ["ops-view", ..] => Err(LcError::Fault(
                    "cannot tell: the landed list is filling: read 5 of 9 revisions".into(),
                )),
                _ => Ok("[]".into()),
            }
        };
        let s = read(&filling);
        assert_eq!(
            s.landed_filling.as_deref(),
            Some("the landed list is filling: read 5 of 9 revisions")
        );
        assert!(
            !s.failed
                .iter()
                .chain(&s.errors)
                .chain(&s.store_errors)
                .any(|e| e.contains("landed")),
            "{s:?}"
        );
        assert_eq!(s.landings, None);
        let broken = |args: &[&str]| -> Result<String, LcError> {
            match args {
                ["ops-view", "ops_landed"] => Err(LcError::Fault("down".into())),
                _ => Ok("[]".into()),
            }
        };
        let s = read(&broken);
        assert!(s.landed_filling.is_none() && s.store_errors.iter().any(|e| e == "down"));
    }

    /// Gather and write as the scheduler's tier does, over a stub store, counting the writes.
    struct Passes<'a> {
        env: Env<'a>,
        view: PathBuf,
        held: Held,
        writes: usize,
    }

    impl<'a> Passes<'a> {
        fn new(env: Env<'a>) -> Self {
            let view = env.run_dir.join("spira-cockpit");
            Passes {
                env,
                view,
                held: Held::default(),
                writes: 0,
            }
        }

        fn at(&mut self, now: i64) -> Option<i64> {
            gather_fast(&self.env, now, &mut self.held);
            gather_slow(&self.env, now, &mut self.held);
            self.write(now)
        }

        /// A pass that only writes: what the scheduler's timed wake does when nothing moved.
        fn write(&mut self, now: i64) -> Option<i64> {
            let path = crate::lcview::document_path(&self.view);
            if let Ok(f) = std::fs::File::open(&path) {
                f.set_modified(UNIX_EPOCH).unwrap();
            }
            let before = file_stamp(&path);
            let due = write_document(&self.view, &self.held, &self.held, now).unwrap();
            self.writes += usize::from(file_stamp(&path) != before);
            due
        }

        fn view(&self, now: i64) -> crate::lcview::View {
            crate::lcpane::read_view(&self.view, now, None).unwrap()
        }
    }

    fn live_json(
        id: &str,
        state: &str,
        holder: &str,
        holds: &str,
        updated_at: i64,
        lease_until: i64,
    ) -> String {
        serde_json::json!({"bead_id": id, "state": state, "holder": holder, "holds": holds, "repo": "spira", "title": id, "since": 900, "updated_at": updated_at, "lease_until": lease_until}).to_string()
    }

    fn working(v: &crate::lcview::View) -> &str {
        &v.machine
            .iter()
            .find(|m| m.name == "WORKING")
            .unwrap()
            .detail
    }

    #[test_id(t7ex4qq)]
    #[test]
    fn heartbeats_rewrite_the_document_rarely_and_never_let_a_live_holder_read_as_dead() {
        let dir = testkit::TempDir::new("lcgather-heartbeat");
        let beat = std::cell::Cell::new(1_000);
        let lc = |args: &[&str]| -> Result<String, LcError> {
            Ok(match args {
                ["list", "--live"] => format!(
                    "[{}]",
                    live_json(
                        "sp-w",
                        "WORKING",
                        "dwarf-x@7.1",
                        "[]",
                        beat.get(),
                        beat.get() + 600
                    )
                ),
                _ => "[]".into(),
            })
        };
        let mut passes = Passes::new(env(dir.path(), &lc));
        let mut due = None;
        for now in (1_000..=1_600).step_by(30) {
            beat.set(now);
            due = passes.at(now);
            let v = passes.view(now);
            let note = &v.now_items[0].note;
            assert!(
                note.starts_with("lease ") && note != "lease EXPIRED",
                "{now}: {note}"
            );
            assert!(
                !working(&v).contains("dead holder"),
                "{now}: {}",
                working(&v)
            );
        }
        assert_eq!(
            passes.writes, 2,
            "the first write and one renewal, where every pass wrote before"
        );

        let last = beat.get() + 600;
        let due = due.expect("a held-back lease names when to write it");
        assert!(due < last, "before the written lease can run out");
        passes.at(due);
        assert_eq!(
            passes.view(last - 1).now_items[0].note,
            format!("lease {}", crate::lcview::age(1)),
            "the store's lease, once its holder stops"
        );
        let dead = passes.view(last + 1);
        assert_eq!(dead.now_items[0].note, "lease EXPIRED");
        assert!(
            working(&dead).contains("dead holder 1"),
            "{}",
            working(&dead)
        );
    }

    #[test_id(tq0vpuj)]
    #[test]
    fn a_probe_that_reads_the_same_week_rewrites_once_a_minute_and_a_stopped_one_goes_stale_on_time(
    ) {
        let dir = testkit::TempDir::new("lcgather-probes");
        let lc = answered;
        let retained = std::cell::RefCell::new(String::new());
        let snapshot = || Some(retained.borrow().clone());
        let mut passes = Passes::new(Env {
            snapshot: &snapshot,
            ..env(dir.path(), &lc)
        });
        let probe = |at: i64, pct: i64| {
            *retained.borrow_mut() = one_account(pct, 900_000, at);
        };
        let line = |passes: &Passes, now: i64| {
            let group = crate::lctui::capacity_node(&passes.view(now));
            group.kids.into_iter().map(|k| k.line).collect::<String>()
        };
        let mut due = None;
        for now in (1_000..=2_230).step_by(15) {
            probe(now, 13);
            due = passes.at(now);
            let shown = line(&passes, now);
            assert!(!shown.contains("ago"), "{now}: {shown}");
            let age = now - passes.view(now).accounts[0].observed_at.unwrap();
            assert!(age < 60, "{now}: age {age}");
        }
        assert_eq!(
            passes.writes, 21,
            "one a minute, where every pass wrote before"
        );

        let last = 2_230;
        // Nothing but the wake the writer asked for follows a stopped probe.
        while let Some(at) = due {
            assert!(at <= last + 60, "{at}");
            due = passes.write(at);
        }
        assert!(
            !line(&passes, last + RATELIM_STALE_SECS - 1).contains("ago)"),
            "{}",
            line(&passes, last + RATELIM_STALE_SECS - 1)
        );
        assert!(
            line(&passes, last + RATELIM_STALE_SECS).contains("(15m ago)"),
            "{}",
            line(&passes, last + RATELIM_STALE_SECS)
        );

        let writes = passes.writes;
        probe(last + 960, 14);
        passes.at(last + 960);
        assert_eq!(
            passes.writes,
            writes + 1,
            "a moved percent is written on the pass that reads it"
        );
    }

    #[test_id(tnxb3gd)]
    #[test]
    fn a_heartbeat_leaves_its_row_where_it_was_among_the_recent_and_any_other_change_is_written_at_once(
    ) {
        let dir = testkit::TempDir::new("lcgather-recent");
        let w = std::cell::RefCell::new(("dwarf-x@7.1", "[]", 1_000));
        let other = std::cell::Cell::new(("SUBMITTED", 1_010));
        let lc = |args: &[&str]| -> Result<String, LcError> {
            let (holder, holds, beat) = *w.borrow();
            let (state, moved) = other.get();
            Ok(match args {
                ["list", "--live"] => format!(
                    "[{},{}]",
                    live_json("sp-w", "WORKING", holder, holds, beat, beat + 600),
                    live_json("sp-o", state, "", "[]", moved, 0)
                ),
                _ => "[]".into(),
            })
        };
        let mut passes = Passes::new(env(dir.path(), &lc));
        let recent = |passes: &Passes, now: i64| {
            passes
                .view(now)
                .recent
                .iter()
                .map(|i| i.id.clone())
                .collect::<Vec<_>>()
        };
        passes.at(1_020);
        assert_eq!(recent(&passes, 1_020), ["sp-o", "sp-w"]);

        w.borrow_mut().2 = 1_030;
        passes.at(1_030);
        assert_eq!(
            (passes.writes, recent(&passes, 1_030)),
            (1, vec!["sp-o".to_string(), "sp-w".to_string()])
        );

        other.set(("CERTIFIED", 1_040));
        w.borrow_mut().2 = 1_060;
        passes.at(1_060);
        assert_eq!(
            (passes.writes, recent(&passes, 1_060)),
            (2, vec!["sp-o".to_string(), "sp-w".to_string()]),
            "a rewrite for another row carries no heartbeat into the order"
        );

        w.borrow_mut().1 = r#"["ask"]"#;
        w.borrow_mut().2 = 1_090;
        passes.at(1_090);
        assert_eq!(
            (passes.writes, recent(&passes, 1_090)),
            (3, vec!["sp-w".to_string(), "sp-o".to_string()]),
            "a hold is a change to the row"
        );

        w.borrow_mut().0 = "dwarf-y@8.1";
        passes.at(1_095);
        assert_eq!(passes.writes, 4, "a new holder");

        other.set(("WORKING", 1_100));
        passes.at(1_100);
        assert_eq!(passes.writes, 5, "a new state");
    }

    #[test_id(tj3ps3i)]
    #[test]
    fn two_gathers_of_the_same_beads_show_the_same_thing_whatever_order_their_maps_iterate_in() {
        let gathered = || Snapshot {
            meta: (0..32)
                .map(|n| (format!("sp-{n}"), crate::lcview::Meta::default()))
                .collect(),
            ..Default::default()
        };
        assert!(same_but_clock(&gathered(), &gathered()));
    }

    #[test_id(tcd5ir1)]
    #[test]
    fn a_document_write_that_failed_is_made_again_by_the_next_pass() {
        let dir = testkit::TempDir::new("lcgather-failed-write");
        let view = dir.path().join("spira-cockpit");
        let path = crate::lcview::document_path(&view);
        let held = |world: &str| Held {
            fast: Some(Snapshot {
                world: world.into(),
                ..Default::default()
            }),
            slow: Some(Snapshot::default()),
            ..Default::default()
        };
        write_document(&view, &held("running"), &held("running"), 0).unwrap();
        // A directory where the sibling is written fails the write and leaves the old document.
        let sibling = PathBuf::from(format!("{}.{}", path.display(), std::process::id()));
        std::fs::create_dir(&sibling).unwrap();
        assert!(write_document(&view, &held("halted"), &held("halted"), 0).is_err());
        std::fs::remove_dir(&sibling).unwrap();
        write_document(&view, &held("halted"), &held("halted"), 0).unwrap();
        assert!(std::fs::read_to_string(&path).unwrap().contains("halted"));
    }

    #[test_id(tzb7ue5)]
    #[test]
    fn the_programs_the_scheduler_reports_stopped_are_gathered_and_a_scheduler_that_cannot_be_asked_leaves_them_unknown(
    ) {
        let dir = testkit::TempDir::new("gather-programs");
        let sock = dir.path().join("control.sock");
        let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        std::thread::spawn(move || {
            let _ = runtime::socket::answer(&listener, &|argv| {
                assert_eq!(argv, ["scheduler", "programs"]);
                Ok(r#"[{"name":"worker-git","kind":"worker","state":"stopped","how":"exit status: 3","since":5000}]"#.to_string())
            });
        });
        let lc = |_: &[&str]| Ok("[]".to_string());
        let path = sock.display().to_string();
        let answers = |key: &str| {
            if key == "SPIRA_RUNTIME_SOCKET" {
                Ok(path.clone())
            } else {
                Err(format!("{key} is not declared"))
            }
        };
        let mut asked = Env {
            cfg: &answers,
            ..env(dir.path(), &lc)
        };
        let mut s = Snapshot::default();
        gather_programs((asked.cfg)("SPIRA_RUNTIME_SOCKET"), &mut s);
        assert_eq!(s.programs_error, None);
        assert_eq!(s.programs_stopped.len(), 1);
        assert_eq!(s.programs_stopped[0].name, "worker-git");
        asked.cfg = &undeclared;
        let mut s = Snapshot::default();
        gather_programs((asked.cfg)("SPIRA_RUNTIME_SOCKET"), &mut s);
        assert!(s.programs_error.is_some() && s.programs_stopped.is_empty());
        assert!(crate::lcview::view(&s).programs.lines[0].contains("unknown"));
    }
}
