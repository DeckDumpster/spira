//! `release activate`, `release rollback`, `release status`, and the hotfix rule
//! (DESIGN.md "activate", "Hotfix", "rollback").

use crate::broker;
use crate::config::Config;
use crate::config_delta::{self, Txn};
use crate::deploy;
use crate::downtime::Timings;
use crate::fsutil;
use crate::git::Git;
use crate::machine::{self, Cause, Detail, Previous, Ready, ReleaseState};
use crate::sessions;
use crate::spira_env;
use crate::systemctl::{Loaded, ReloadFailure, Settled, Systemctl, Watch};
use crate::units;
use crate::verify;
use crate::waiting;
use spira_config::bounded::Counted as _;
use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

pub use spira_config::config_delta::CURRENT;
const HISTORY: &str = "history";
const HOTFIX: &str = "hotfix";
/// History is a rollback stack, not an audit log: the oldest entries go past this depth.
const HISTORY_DEPTH: usize = 50;

/// The bound on one read; a hung store is a refusal.
const READ_BOUND: Duration = Duration::from_secs(20);

/// The bound on `admin-ensure-indexes`: building an index walks every bead.
const INDEX_BOUND: Duration = Duration::from_secs(120);

/// The calls activation makes through the new release's own `spira-lc`, once its units are up.
pub trait Reads {
    /// `spira-lc <args>` from the release at `rel`, cut at `bound`: its stdout, or the refusal in its words.
    fn lc_within(&self, rel: &Path, bound: Duration, args: &[&str]) -> Result<String, ReadError>;

    /// [`Reads::lc_within`] bounded as a read.
    fn lc(&self, rel: &Path, args: &[&str]) -> Result<String, ReadError> {
        self.lc_within(rel, READ_BOUND, args)
    }
}

/// A read that did not answer: what it said, and the exit status of `spira-lc` when it ran.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadError {
    pub said: String,
    pub status: Option<i32>,
}

impl ReadError {
    pub fn unrun(said: String) -> ReadError {
        ReadError { said, status: None }
    }

    fn cause(&self) -> Option<Cause> {
        self.status
            .is_some_and(spira_store::lc_call::cannot_tell)
            .then_some(Cause::StoreCannotTell)
    }
}

impl std::fmt::Display for ReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.said)
    }
}

/// Runs the release's own `spira-lc` under the environment its services get.
pub struct RealReads<'a>(pub &'a Config);

impl Reads for RealReads<'_> {
    fn lc_within(&self, rel: &Path, bound: Duration, args: &[&str]) -> Result<String, ReadError> {
        let bin = rel.join("bin/spira-lc");
        // batch-job: one call through the new release, bounded by timeout(1)
        let mut cmd = spira_config::bounded::timeout();
        cmd.arg(bound.as_secs().to_string())
            .arg(&bin)
            .args(args)
            .env_remove("SPIRA_REPO");
        for (k, v) in verify::pre_activate_env(self.0, rel).map_err(ReadError::unrun)? {
            cmd.env(k, v);
        }
        let out = cmd
            .counted()
            .output()
            .map_err(|e| ReadError::unrun(format!("cannot run {}: {e}", bin.display())))?;
        let text = |b: &[u8]| String::from_utf8_lossy(b).trim().to_string();
        if out.status.success() {
            return Ok(text(&out.stdout));
        }
        let said = [text(&out.stderr), text(&out.stdout)].join(" ");
        Err(ReadError {
            said: format!("{} ({}): {}", args.join(" "), out.status, one_line(&said)),
            status: out.status.code(),
        })
    }
}

/// One lifecycle read and one content read through the release that was just started: a
/// release whose store layout or client cannot answer them serves no caller. An empty
/// listing passes; there is nothing to show.
fn serves_reads(reads: &dyn Reads, rel: &Path) -> Result<(), (String, Option<Cause>)> {
    let listed = reads
        .lc(rel, &["list", "--state", "READY"])
        .map_err(|e| (format!("lifecycle read refused: spira-lc {e}"), e.cause()))?;
    eprintln!(
        "release: read through {}: spira-lc list --state READY",
        rel.display()
    );
    let rows: Vec<serde_json::Value> = serde_json::from_str(&listed).map_err(|e| {
        (
            format!("lifecycle read unreadable: spira-lc list --state READY: {e}"),
            None,
        )
    })?;
    let Some(id) = rows.first().and_then(|r| r["bead_id"].as_str()) else {
        return Ok(());
    };
    reads
        .lc(rel, &["content", "show", id])
        .map_err(|e| (format!("content read refused: spira-lc {e}"), e.cause()))?;
    eprintln!(
        "release: read through {}: spira-lc content show {id}",
        rel.display()
    );
    Ok(())
}

/// The reads watchers make first after a store server restart, each of which must answer inside
/// `Ctx::steady` before activation is done: the server's first reads pay for its cold build.
const WARM_READS: [&[&str]; 2] = [&["dwell"], &["list", "--state", "READY"]];

/// The unit that serves the control store.
const STORE_SERVER: &str = "lc-serve.service";

/// The unit that serves the content store, and a query of rows it stored.
const CONTENT_STORE: &str = "dolt-beads.service";
const CONTENT_QUERY: &[&str] = &["admin-store", "config", "get", "types.custom"];

/// Asks a just-restarted store unit its first query until it answers, up to `warm_wait`: its
/// downtime ends there, so it is asked before any later unit is restarted. Returns how long it
/// was asked for.
fn first_answer(
    ctx: &Ctx,
    rel: &Path,
    unit: &str,
    restarted: Instant,
    timings: &mut Timings,
) -> Duration {
    let (store, query) = if unit == CONTENT_STORE {
        ("the content store", CONTENT_QUERY)
    } else {
        ("the store", WARM_READS[0])
    };
    let began = (ctx.now)();
    loop {
        let answered = ctx.reads.lc(rel, query).is_ok();
        let at = (ctx.now)();
        if answered || at.duration_since(began) >= ctx.warm_wait {
            timings.answered(unit, at);
            let bound = ctx.warm_wait.as_secs();
            (ctx.report)(&if answered {
                format!(
                    "release: {store} answered {} ms after its restart (bound {bound} s)",
                    at.duration_since(restarted).as_millis()
                )
            } else {
                format!("release: WARN: {store} did not answer inside {bound} s of its restart")
            });
            return at.duration_since(began);
        }
        std::thread::sleep(ctx.warm_pause);
    }
}

/// Asks each of `WARM_READS` until it answers inside `steady`, up to `warm_wait` in all, less the
/// `spent` already waiting for the store's first answer. A server that stays slow is reported, not
/// rolled back: the release served its reads, and another restart would only make it cold again.
fn warmed(ctx: &Ctx, rel: &Path, spent: Duration) -> Result<(), String> {
    let give_up = (ctx.now)() + ctx.warm_wait.saturating_sub(spent);
    for args in WARM_READS {
        loop {
            let began = (ctx.now)();
            let said = ctx.reads.lc(rel, args);
            let took = (ctx.now)().duration_since(began);
            if said.is_ok() && took <= ctx.steady {
                eprintln!(
                    "release: warm read through {}: spira-lc {} in {} ms",
                    rel.display(),
                    args.join(" "),
                    took.as_millis()
                );
                break;
            }
            if (ctx.now)() >= give_up {
                return Err(format!(
                    "spira-lc {} still not answering inside {} ms after {} s ({})",
                    args.join(" "),
                    ctx.steady.as_millis(),
                    ctx.warm_wait.as_secs(),
                    said.err().map_or_else(
                        || format!("took {} ms", took.as_millis()),
                        |e| e.to_string()
                    )
                ));
            }
            std::thread::sleep(ctx.warm_pause);
        }
    }
    Ok(())
}

/// Runs the `world` of the release at a path, with these arguments.
pub type World<'a> = dyn Fn(&Config, &Path, &[&str]) -> Result<(), String> + 'a;

pub struct Ctx<'a> {
    pub cfg: &'a Config,
    pub reads: &'a dyn Reads,
    pub sc: &'a dyn Systemctl,
    pub nix: &'a dyn spira_env::Nix,
    pub git: &'a dyn Git,
    /// The repository the hotfix rule asks about ancestry in.
    pub repo: Option<PathBuf>,
    /// The ref a hotfix commit must be contained in to count as landed.
    pub landed_ref: String,
    /// The cap on waiting for restarted units to reach `active` (or `failed`).
    pub settle: Duration,
    /// The steady read limit a warm-up read must answer inside.
    pub steady: Duration,
    /// The cap on waiting for the store server's reads to answer inside `steady`.
    pub warm_wait: Duration,
    /// The pause between warm-up attempts.
    pub warm_pause: Duration,
    /// The clock restart downtimes and the warm-up wait are measured on.
    pub now: &'a dyn Fn() -> Instant,
    /// Where the lines that state a measurement, and a post-activation warning, go.
    pub report: &'a dyn Fn(&str),
    /// Asks the deployment adapter `SPIRA_DEPLOY_ADAPTER` names for a release's files.
    pub adapter: &'a dyn deploy::Adapter,
    /// Installs the units the new release adds: [`ensure_new_units`], which runs its `unit-ensure`.
    pub unit_ensure: &'a dyn Fn(&Config, &str) -> Result<(), String>,
    /// Gives the client the channel plugin the new release ships: [`install_channel_plugin`].
    pub channel_plugin: &'a dyn Fn(&Config, &str) -> Result<(), String>,
    /// Runs a release's `world` with these arguments: [`crate::sessions::run_world`].
    pub world: &'a World<'a>,
    /// The publisher `release/active` goes out on, built only once an activation stands.
    pub publisher: &'a dyn Fn() -> Result<spira_pub::Publisher, spira_pub::PubError>,
    /// The broker's retained values under a filter, read once an activation stands.
    pub retained: &'a dyn Fn(&str) -> Result<spira_pub::Values, String>,
    /// Where each restarted unit's downtime is pushed; `None` pushes nothing.
    pub downtime: Option<&'a crate::downtime::Downtime>,
}

/// A standing hotfix: the running system is on a commit that has not landed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hotfix {
    pub sha: String,
    pub reason: String,
    pub at: String,
}

/// One activation on the rollback stack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistEntry {
    pub sha: String,
    /// `Some(reason)` when it was activated as a hotfix.
    pub hotfix: Option<String>,
}

fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn read_hotfix(state: &Path) -> Result<Option<Hotfix>, String> {
    let p = state.join(HOTFIX);
    let text = match fs::read_to_string(&p) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("cannot read {}: {e}", p.display())),
    };
    let mut h = Hotfix {
        sha: String::new(),
        reason: String::new(),
        at: String::new(),
    };
    for line in text.lines() {
        match line.split_once(' ') {
            Some(("sha", v)) => h.sha = v.to_string(),
            Some(("reason", v)) => h.reason = v.to_string(),
            Some(("at", v)) => h.at = v.to_string(),
            _ => {}
        }
    }
    if !crate::is_sha(&h.sha) {
        return Err(format!(
            "{} names no hotfix sha; refusing to guess whether one stands",
            p.display()
        ));
    }
    Ok(Some(h))
}

fn write_hotfix(state: &Path, h: Option<&Hotfix>) -> Result<(), String> {
    let p = state.join(HOTFIX);
    match h {
        None => match fs::remove_file(&p) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("cannot clear {}: {e}", p.display())),
        },
        Some(h) => fsutil::write_atomic(
            &p,
            &format!(
                "sha {}\nreason {}\nat {}\n",
                h.sha,
                one_line(&h.reason),
                h.at
            ),
        ),
    }
}

pub fn read_history(state: &Path) -> Result<Vec<HistEntry>, String> {
    let p = state.join(HISTORY);
    let text = match fs::read_to_string(&p) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("cannot read {}: {e}", p.display())),
    };
    let mut out = Vec::new();
    for (i, line) in text
        .lines()
        .enumerate()
        .filter(|(_, l)| !l.trim().is_empty())
    {
        let mut parts = line.splitn(3, ' ');
        let sha = parts.next().unwrap_or("");
        let kind = parts.next().unwrap_or("");
        let reason = parts.next().unwrap_or("");
        let hotfix = match kind {
            "landed" => None,
            "hotfix" => Some(reason.to_string()),
            _ => {
                return Err(format!(
                    "{} line {}: cannot parse {line:?}",
                    p.display(),
                    i + 1
                ))
            }
        };
        if !crate::is_sha(sha) {
            return Err(format!(
                "{} line {}: {sha:?} is not a sha",
                p.display(),
                i + 1
            ));
        }
        out.push(HistEntry {
            sha: sha.to_string(),
            hotfix,
        });
    }
    Ok(out)
}

fn write_history(state: &Path, h: &[HistEntry]) -> Result<(), String> {
    let start = h.len().saturating_sub(HISTORY_DEPTH);
    let text: String = h[start..]
        .iter()
        .map(|e| match &e.hotfix {
            None => format!("{} landed\n", e.sha),
            Some(r) => format!("{} hotfix {}\n", e.sha, one_line(r)),
        })
        .collect();
    fsutil::write_atomic(&state.join(HISTORY), &text)
}

/// The release `current` names, if any.
pub fn current(cfg: &Config) -> Option<String> {
    fs::read_link(cfg.releases.join(CURRENT)).ok().map(|t| {
        t.to_string_lossy()
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or("")
            .to_string()
    })
}

/// The release whose tree holds `exe` (`<releases>/<sha>/bin/<tool>`), if any.
pub fn release_of_exe(cfg: &Config, exe: &Path) -> Option<String> {
    let exe = fs::canonicalize(exe).ok()?;
    let releases = fs::canonicalize(&cfg.releases).ok()?;
    let sha = exe.strip_prefix(releases).ok()?.components().next()?;
    Some(sha.as_os_str().to_string_lossy().into_owned())
}

/// What the hotfix record should become after an activation.
#[derive(Debug, PartialEq, Eq)]
pub enum HotfixAfter {
    /// No hotfix before, none after.
    Unchanged,
    /// This activation is a hotfix; record it (replacing any standing one).
    Record(Hotfix),
    /// A standing hotfix is superseded: its commit has landed and is in the new release.
    Superseded(Hotfix),
}

/// THE supersede rule (DESIGN.md "Hotfix"). A refusal is `Err`, and nothing has changed.
pub fn hotfix_rule(
    ctx: &Ctx,
    standing: Option<Hotfix>,
    sha: &str,
    hotfix_reason: Option<&str>,
) -> Result<HotfixAfter, String> {
    if let Some(reason) = hotfix_reason {
        if one_line(reason).is_empty() {
            return Err(
                "--hotfix needs a reason: it is what doctor and the ops pane show while it runs"
                    .into(),
            );
        }
        return Ok(HotfixAfter::Record(Hotfix {
            sha: sha.to_string(),
            reason: one_line(reason),
            at: fsutil::now_rfc3339(),
        }));
    }
    let Some(h) = standing else {
        return Ok(HotfixAfter::Unchanged);
    };
    let refuse = |why: String| {
        Err(format!(
            "refusing to activate {sha} over RUNNING UNLANDED {}: {} — {why}. Land the fix or `release rollback` first.",
            h.sha, h.reason
        ))
    };
    let Some(repo) = &ctx.repo else {
        return refuse("no --repo to check whether it has landed".into());
    };
    let in_new = ctx.git.is_ancestor(repo, &h.sha, sha)?;
    if !in_new {
        return refuse(format!("{sha} does not contain it"));
    }
    let landed = ctx.git.is_ancestor(repo, &h.sha, &ctx.landed_ref)?;
    if !landed {
        return refuse(format!("{} does not contain it", ctx.landed_ref));
    }
    Ok(HotfixAfter::Superseded(h))
}

/// A unit file this switch rewrote.
pub(crate) struct Change {
    pub(crate) unit: String,
    pub(crate) path: PathBuf,
    pub(crate) old: String,
    pub(crate) new: String,
}

/// What a successful switch did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Switched {
    /// What the operator is told beyond the switch: a line each, never a reason to refuse it.
    pub notices: Vec<String>,
    pub rewritten: Vec<String>,
    pub restarted: Vec<String>,
    /// Installed services found failed that this activation did not restart: reset and
    /// started. One that fails again is reported, never a reason to roll back.
    pub revived: Vec<String>,
    /// Services whose unit text changed but were not restarted (inactive, or a oneshot):
    /// they pick up the new file on their next start.
    pub deferred: Vec<String>,
    /// An already-installed unit whose template's gate (`units::gate_open`) is now closed —
    /// disabled, stopped and removed rather than re-rendered (sp-xtdqi-2): the same thing
    /// `install`'s manifest does for a template it declines, applied to a copy that was
    /// already on disk before the gate existed. Best-effort and never rolled back: a
    /// disable/stop/remove failure here is printed to stderr (named, not silent) but never
    /// fails the activation or undoes an otherwise-successful one — the box not wanting this
    /// unit is a fact about its config, not about whether this activation's own restarts
    /// came up.
    pub retired: Vec<String>,
    /// Units this activation started because it changed a path they list
    /// (`X-Spira-StartWhenChanged`), each with why. A start that failed is reported to stderr
    /// and never undoes the activation.
    pub started: Vec<String>,
    /// A rollback only: units still not up after their second restart under the target. The
    /// target stays current; the caller names each one rather than undoing onto the release
    /// being left.
    pub down: Vec<Down>,
    /// `~/.local/bin` links into the releases directory or the tool environment that pointed
    /// at nothing once this release was current, each as "link -> old target", now removed.
    pub unlinked: Vec<String>,
    /// A deployment adapter's plan: the units enabled and started because they are new.
    pub enabled: Vec<String>,
    /// The files the last plan placed that this switch took away.
    pub removed: Vec<String>,
    /// A rollback only: why the adapter's probe says the target is not ready. The target stays current.
    pub not_ready: Option<String>,
}

/// A unit a rollback could not bring up, and how it stood.
#[derive(Debug, PartialEq, Eq)]
pub struct Down {
    pub unit: String,
    pub state: String,
}

fn unit_files(dir: &Path) -> BTreeSet<String> {
    fs::read_dir(dir)
        .map(|d| {
            d.flatten()
                .map(|e| e.file_name().to_string_lossy().to_string())
                .collect()
        })
        .unwrap_or_default()
}

fn is_up(active: &str) -> bool {
    matches!(active, "active" | "activating" | "reloading")
}

/// Builds `rel`'s tool env and links it; `None` for a release that carries no flake.
fn build_env(ctx: &Ctx, rel: &Path, sha: &str) -> Result<Option<spira_env::Built>, String> {
    if !spira_env::has_flake(rel) {
        eprintln!("release: spira-env not built: {sha} has no flake.nix and flake.lock");
        return Ok(None);
    }
    let home = ctx.cfg.home()?;
    let link = home.join(spira_config::SPIRA_ENV_REL);
    let held = fs::canonicalize(&link).ok();
    let tailscale = ctx.cfg.tailscale()?;
    let built = spira_env::build(ctx.nix, rel, &home, tailscale).map_err(|e| {
        // Claimed only when true: a root that failed may also have failed to put the link back.
        let unchanged = if fs::canonicalize(&link).ok() == held {
            "; nothing changed"
        } else {
            ""
        };
        format!("cannot build spira-env from {sha}: {e}{unchanged}")
    })?;
    match &built.before {
        Some(before) if *before == built.after => {
            eprintln!("release: spira-env unchanged ({})", built.after.display())
        }
        before => eprintln!(
            "release: spira-env {} -> {}",
            before
                .as_deref()
                .map_or("(none)".into(), |b| b.display().to_string()),
            built.after.display()
        ),
    }
    Ok(Some(built))
}

/// Switch the running system onto release `sha`: render and install units, swap
/// `current`, daemon-reload, restart what changed, check it came up, and undo all of it
/// when something did not.
fn switch(
    ctx: &Ctx,
    sha: &str,
    install_new: bool,
    require_ready: bool,
    live: &Live<'_>,
    intent: &Intent,
    back: &ConfigBack,
) -> Result<Switched, String> {
    let judged = back.judged;
    let cfg = ctx.cfg;
    let rel = verify::release_dir(cfg, sha)?;
    let instance = cfg.instance();
    let host = cfg.host_values()?;
    let mut changes = Vec::new();
    let mut rendered = Vec::new();
    let mut errors = Vec::new();
    let mut retiring = Vec::new();
    let builtin = match &intent.plan {
        Some(plan) => {
            rendered = planned_units(plan);
            Vec::new()
        }
        None => units::installed(&cfg.unit_dir, &rel, &instance)?,
    };
    for m in builtin {
        // sp-xtdqi-2: a template whose gate has closed (its installing key is unset) is
        // never rendered — not even to discover it is unchanged. The unit was installed
        // before the gate existed (a hand-render, or an earlier release that had no gate at
        // all); the new release's own answer is that it should not exist, the same answer
        // `install`'s manifest already gives a fresh box.
        if !units::gate_open(&m.template, &host) {
            retiring.push(m);
            continue;
        }
        if units::left_to_unit_ensure(&m.template, &host) {
            continue;
        }
        let tp = rel.join("systemd").join(&m.template);
        let text =
            fs::read_to_string(&tp).map_err(|e| format!("cannot read {}: {e}", tp.display()))?;
        let new = match units::render(
            &m.template,
            &text,
            &rel,
            &host,
            m.watcher.as_deref(),
            &instance,
        ) {
            Ok(n) => n,
            Err(e) => {
                errors.push(format!("{}: {e}", m.installed));
                continue;
            }
        };
        let path = cfg.unit_dir.join(&m.installed);
        let old = fs::read_to_string(&path)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        let changed = units::without_documentation(&old) != units::without_documentation(&new);
        rendered.push((m.installed.clone(), old.clone(), new.clone(), changed));
        if changed {
            changes.push(Change {
                unit: m.installed,
                path,
                old,
                new,
            });
        }
    }
    if !errors.is_empty() {
        return Err(format!(
            "cannot render units against {sha}; nothing changed:\n  {}",
            errors.join("\n  ")
        ));
    }

    // The one connection every state read below is made over.
    let mut watch = Watch::open(ctx.sc, ctx.now)
        .map_err(|e| format!("{e}; nothing was restarted; nothing changed"))?;
    let snap = (!intent.is_idle())
        .then(|| {
            deploy::Snapshot::take(
                ctx.sc,
                &mut watch,
                &cfg.state_dir()?,
                intent.plan.as_ref(),
                &intent.removals,
            )
        })
        .transpose()?;

    // Before any unit changes: units resolve their tools through the env this links.
    let env = build_env(ctx, &rel, sha)?;

    let cur_link = cfg.releases.join(CURRENT);
    let prev = fs::read_link(&cur_link)
        .ok()
        .map(|t| t.to_string_lossy().to_string());
    let prev_root = prev.as_ref().map(|p| cfg.releases.join(p));
    let roots = Roots {
        old: prev_root.as_deref(),
        new: &rel,
    };

    for (written, c) in changes.iter().enumerate() {
        if let Err(e) = fsutil::write_atomic(&c.path, &c.new) {
            restore_files(&changes[..written]);
            return Err(format!(
                "{e}{}",
                incomplete(restore_env(ctx, env.as_ref()).err())
            ));
        }
    }
    if let (Some(snap), Some(plan)) = (&snap, &intent.plan) {
        if let Err(e) = snap.place(plan) {
            let errs = snap
                .restore_files()
                .into_iter()
                .chain(restore_env(ctx, env.as_ref()).err());
            return Err(format!("{e}{}", incomplete(errs)));
        }
    }
    if let Err(e) = fsutil::atomic_symlink(&cur_link, sha) {
        restore_files(&changes);
        let errs = snap
            .iter()
            .flat_map(deploy::Snapshot::restore_files)
            .chain(restore_env(ctx, env.as_ref()).err());
        return Err(format!("{e}{}", incomplete(errs)));
    }
    eprintln!(
        "release: current -> {sha} ({} unit file(s) rewritten)",
        changes.len()
    );
    let mut retired = Vec::new();
    for m in &retiring {
        if let Err(e) = ctx.sc.disable_now(&m.installed) {
            eprintln!(
                "release: {} is gated off by {sha} but could not be disabled: {e}",
                m.installed
            );
            continue;
        }
        match fs::remove_file(cfg.unit_dir.join(&m.installed)) {
            Ok(()) => {
                eprintln!("release: retired {} (its gate key is unset)", m.installed);
                retired.push(m.installed.clone());
            }
            Err(e) => eprintln!(
                "release: disabled {} but could not remove its file: {e}",
                m.installed
            ),
        }
    }
    if let Some(snap) = &snap {
        let taken = snap
            .take_away(ctx.sc, &intent.removals)
            .and_then(|()| snap.write_record(intent.plan.as_ref()));
        if let Err(e) = taken {
            let undo = undo(
                ctx,
                env.as_ref(),
                &changes,
                None,
                prev.as_deref(),
                Some(snap),
                None,
                sha,
                back,
            );
            return Err(format!("{e}; rolled back{undo}"));
        }
    }
    if let Err(e) = reload_retrying(ctx.sc, &unit_names(&changes)) {
        if matches!(e, ReloadFailure::TimedOut(_)) {
            judged.cause.set(Some(Cause::ManagerTimedOut));
        }
        let e = e.said().to_string();
        let undo = undo(
            ctx,
            env.as_ref(),
            &changes,
            None,
            prev.as_deref(),
            snap.as_ref(),
            None,
            sha,
            back,
        );
        return Err(format!("daemon-reload failed: {e}; rolled back{undo}"));
    }

    // Before the new release's unit-ensure: it writes the same file, and a write made there
    // would never be seen here and so never restart the broker.
    let broker_unit = broker::installed_unit(&instance);
    let conf = if rendered.iter().any(|r| r.0 == broker_unit) {
        match follow_broker_conf(cfg, &rel, &host) {
            Ok(replaced) => replaced,
            Err(e) => {
                let undo = undo(
                    ctx,
                    env.as_ref(),
                    &changes,
                    None,
                    prev.as_deref(),
                    snap.as_ref(),
                    None,
                    sha,
                    back,
                );
                return Err(format!("{e}; nothing was restarted; rolled back{undo}"));
            }
        }
    } else {
        None
    };

    let mut enabled = Vec::new();
    if let (Some(plan), Some(snap)) = (&intent.plan, &snap) {
        match snap.enable_new(ctx.sc, plan) {
            Ok(started) => enabled = started,
            Err(e) => {
                let undo = undo(
                    ctx,
                    env.as_ref(),
                    &changes,
                    conf.as_ref(),
                    prev.as_deref(),
                    Some(snap),
                    None,
                    sha,
                    back,
                );
                return Err(format!("{e}; nothing was restarted; rolled back{undo}"));
            }
        }
    } else if install_new {
        let before = unit_files(&cfg.unit_dir);
        if let Err(e) = (ctx.unit_ensure)(cfg, sha) {
            let added: Vec<String> = unit_files(&cfg.unit_dir)
                .difference(&before)
                .cloned()
                .collect();
            let undo = undo(
                ctx,
                env.as_ref(),
                &changes,
                conf.as_ref(),
                prev.as_deref(),
                snap.as_ref(),
                None,
                sha,
                back,
            );
            let shipped = if added.is_empty() {
                String::new()
            } else {
                format!(" (units new in {sha}: {})", added.join(", "))
            };
            return Err(format!(
                "{e}{shipped}; nothing was restarted; rolled back{undo}"
            ));
        }
    }

    let mut out = Switched {
        rewritten: changes
            .iter()
            .map(|c| c.unit.clone())
            .chain(
                intent
                    .plan
                    .iter()
                    .flat_map(|_| rendered.iter().filter(|r| r.3).map(|r| r.0.clone())),
            )
            .collect(),
        retired,
        enabled,
        removed: intent
            .removals
            .iter()
            .map(|(_, p)| p.display().to_string())
            .collect(),
        ..Default::default()
    };
    let mut up = Vec::new();
    let mut up_before = Vec::new();
    for (unit, old, text, changed) in &rendered {
        if !unit.ends_with(".service") {
            continue;
        }
        let st = match watch.state(unit) {
            Ok(st) => st,
            Err(e) => {
                let undo = undo(
                    ctx,
                    env.as_ref(),
                    &changes,
                    conf.as_ref(),
                    prev.as_deref(),
                    snap.as_ref(),
                    None,
                    sha,
                    back,
                );
                return Err(format!(
                    "cannot read the state of {unit}: {e}; rolled back{undo}"
                ));
            }
        };
        if is_up(&st.active) && st.kind != "oneshot" {
            up.push((unit.clone(), text.clone()));
            up_before.push((unit.clone(), old.clone()));
        } else if *changed {
            out.deferred.push(unit.clone());
        }
    }
    out.restarted = units::restart_order(STORE_SERVER, &up);
    let waited_on = units::depended_on(&up);
    let mut held = out.restarted.clone();
    if intent.probe.is_some() {
        held.extend(out.enabled.iter().cloned());
    }
    let _waiting = if held.is_empty() {
        None
    } else {
        match cfg
            .state_dir()
            .and_then(|state| waiting::begin(&state, sha, &held))
        {
            Ok(held) => Some(held),
            Err(e) => {
                let undo = undo(
                    ctx,
                    env.as_ref(),
                    &changes,
                    conf.as_ref(),
                    prev.as_deref(),
                    snap.as_ref(),
                    None,
                    sha,
                    back,
                );
                return Err(format!("cannot record that {sha} waits on its units, so the reconciler would restart them: {e}; nothing was restarted; rolled back{undo}"));
            }
        }
    };
    let mut failed = Vec::new();
    let mut attempted = Vec::new();
    let mut logs = OwnLogs::default();
    let mut timings = Timings::new(ctx.downtime, ctx.now);
    // `None` for a rollback, which asks the store nothing.
    let mut store_wait = install_new.then_some(Duration::ZERO);
    let order = out.restarted.clone();
    // Restarted by the manager along with an earlier unit: a second restart would stop it mid-start.
    let mut carried = BTreeSet::new();
    for u in &order {
        let issued = (ctx.now)();
        let cycle: Vec<String> = match carried.contains(u) {
            true => Vec::new(),
            false => std::iter::once(u.clone())
                .chain(carried_by(ctx.sc, u, &up))
                .filter(|m| !carried.contains(m))
                .collect(),
        };
        let mut marked = Ok(());
        for m in &cycle {
            eprintln!("release: restarting {m}");
            if let Some(text) = rendered.iter().find(|r| &r.0 == m).map(|r| &r.2) {
                logs.mark(m, text);
            }
            attempted.push(m.clone());
            timings.issue(m);
            marked = marked.and_then(|()| {
                watch
                    .mark(m)
                    .map_err(|e| format!("cannot read its invocation before the restart: {e}"))
                    .and_then(|()| ctx.sc.reset_failed(m))
            });
        }
        if let Err(e) = marked.and_then(|()| match cycle.is_empty() {
            true => Ok(()),
            false => restart_unit(ctx.sc, &mut watch, u),
        }) {
            for m in &cycle {
                watch.forget(m);
            }
            let bound = (u == STORE_SERVER)
                .then(|| ctx.sc.start_budget(u))
                .flatten()
                .map(|b| format!(" (its start bound is TimeoutStartSec={}s)", b.as_secs()))
                .unwrap_or_default();
            failed.push(format!(
                "{u}: restart failed: {e}{bound}{}",
                logs.since_restart(u)
            ));
            break;
        }
        for m in &cycle {
            timings.returned(m);
        }
        carried.extend(cycle.into_iter().skip(1));
        let content_store = install_new && u == CONTENT_STORE;
        // The content store is asked only once settled: its killed predecessor could answer.
        if content_store || waited_on.contains(u) {
            let settled = watch
                .settle(ctx.sc, std::slice::from_ref(u), ctx.settle)
                .remove(0);
            if let Some(why) = unsettled(&settled) {
                failed.push(format!(
                    "{u}: not up ({why}), and units that depend on it are restarted after it{}",
                    logs.since_restart(u)
                ));
                break;
            }
        }
        if content_store {
            first_answer(ctx, &rel, u, issued, &mut timings);
        }
        if let (STORE_SERVER, Some(spent)) = (u.as_str(), store_wait.as_mut()) {
            *spent = first_answer(ctx, &rel, u, issued, &mut timings);
        }
    }
    if failed.is_empty() && !out.restarted.is_empty() {
        for settled in watch.settle(ctx.sc, &out.restarted, ctx.settle) {
            timings.settled(&settled);
            let u = settled.unit;
            if let Some(why) = settled.stuck {
                failed.push(format!("{u}: {why}"));
                continue;
            }
            match settled.state {
                Ok(st) if st.active == "active" => {}
                Ok(st) => failed.push(format!(
                    "{u}: did not come up (ActiveState={}, Result={}){}",
                    st.active,
                    st.result,
                    logs.since_restart(&u)
                )),
                Err(e) => failed.push(format!("{u}: cannot read its state: {e}")),
            }
        }
    }
    if failed.is_empty() {
        failed.extend(stayed_up(ctx, &mut watch, &out.restarted, &logs));
    }
    if failed.is_empty() {
        failed.extend(heal_stale_executables(
            ctx,
            &rendered,
            &rel,
            &mut out,
            &mut attempted,
            (&mut timings, &mut watch),
            &mut store_wait,
        ));
    }
    // A rollback returns to a release that served before; refusing it would strand the box.
    if let (true, Some(spent)) = (failed.is_empty(), store_wait) {
        match serves_reads(ctx.reads, &rel) {
            Err((e, cause)) => {
                failed.push(e);
                judged.cause.set(judged.cause.get().or(cause));
            }
            Ok(()) => {
                if let Err(e) = warmed(ctx, &rel, spent) {
                    eprintln!("release: WARN: the store server is still cold: {e}");
                }
            }
        }
    }
    let undoes_failure = install_new || require_ready;
    if !failed.is_empty() && !undoes_failure {
        for f in &failed {
            eprintln!("release: {f}");
        }
        out.down = restart_again_under_target(
            ctx,
            &out.restarted,
            &attempted,
            &failed,
            &up,
            &mut timings,
            &mut watch,
        );
        failed.clear();
    }
    if let (Some(probe), true) = (&intent.probe, failed.is_empty() && out.down.is_empty()) {
        let units: Vec<String> = intent.plan.iter().flat_map(planned_names).collect();
        let answer = ask_ready(ctx, probe, sha, &units);
        if let Ready::No(why) = &answer {
            match undoes_failure {
                true => failed.push(format!("{sha} is not ready: {why}")),
                false => out.not_ready = Some(why.clone()),
            }
        }
        *judged.ready.borrow_mut() = Some(answer);
    }
    if failed.is_empty() {
        if let Err(e) = live(&out.restarted, judged.ready.borrow().as_ref()) {
            failed.push(format!("cannot record the activation of {sha}: {e}"));
        }
    }
    if !failed.is_empty() {
        let undo = undo(
            ctx,
            env.as_ref(),
            &changes,
            conf.as_ref(),
            prev.as_deref(),
            snap.as_ref(),
            Some(Cycling {
                restarted: &attempted,
                watch: &mut watch,
                waited_on: &waited_on,
                up: &up_before,
            }),
            sha,
            back,
        );
        *judged.why.borrow_mut() = one_line(&failed.join("; "));
        let config_failure = judged.config_failure.borrow().clone();
        if !config_failure.is_empty() {
            let mut why = judged.why.borrow_mut();
            *why = format!("CONFIG RESTORE INCOMPLETE: {config_failure}; {why}");
        }
        let restored = restored_outcome(
            ctx,
            intent.probe.as_ref(),
            prev.as_deref(),
            &attempted,
            &mut watch,
        );
        let verdict = restored.as_ref().map(describe_restored).unwrap_or_default();
        *judged.previous.borrow_mut() = restored;
        let standing = prev.as_deref().unwrap_or("no current release");
        if !install_new {
            return Err(format!(
                "rollback to {sha} refused, {standing} restored:\n  {}{undo}{verdict}\n  plain `release rollback` selects {sha} even when it is not ready",
                failed.join("\n  ")
            ));
        }
        return Err(format!(
            "activating {sha} failed, rolled back to {standing}:\n  {}{undo}{verdict}",
            failed.join("\n  ")
        ));
    }
    revive_failed(ctx, &mut watch, &mut out);
    out.unlinked = remove_dangling_bin_links(ctx);
    for s in units::path_shadows(&cfg.unit_dir, &rel, &cfg.releases) {
        eprintln!("release: WARN: {s}");
    }
    if install_new {
        start_changed_triggers(ctx, &rendered, &roots, &mut out);
        give_channel_plugin(ctx, &roots, sha);
        ensure_window_indexes(ctx, &rel, sha);
    }
    Ok(out)
}

fn planned_names(plan: &deploy::Plan) -> Vec<String> {
    plan.units().map(deploy::Entry::name).collect()
}

fn ask_ready(ctx: &Ctx, probe: &Probe, sha: &str, units: &[String]) -> Ready {
    eprintln!("release: asking the deployment adapter whether {sha} is ready");
    deploy::ready(
        ctx.adapter,
        &probe.program,
        &deploy::ReadyRequest {
            sha,
            release: &ctx.cfg.releases.join(sha),
            instance: &ctx.cfg.instance(),
            units,
        },
        probe.deadline,
    )
}

/// After an undo: whether the release put back works. `None` when no probe is asked of it: no
/// adapter, or an undo that restarted nothing. Its units are checked up before the probe is asked,
/// and a unit that is not up is the answer.
fn restored_outcome(
    ctx: &Ctx,
    probe: Option<&Probe>,
    prev: Option<&str>,
    restarted: &[String],
    watch: &mut Watch,
) -> Option<Previous> {
    let probe = probe?;
    let Some(prev) = prev else {
        return Some(Previous::NoRelease);
    };
    if restarted.is_empty() {
        return None;
    }
    let mut down = Vec::new();
    let mut settled = Vec::new();
    for s in watch.settle(ctx.sc, restarted, ctx.settle) {
        if let Some(why) = &s.stuck {
            down.push(format!("{}: {why}", s.unit));
            continue;
        }
        match s.state {
            Ok(st) if st.active == "active" => settled.push(s.unit),
            Ok(st) => down.push(format!(
                "{}: not up (ActiveState={}, Result={})",
                s.unit, st.active, st.result
            )),
            Err(e) => down.push(format!("{}: cannot read its state: {e}", s.unit)),
        }
    }
    down.extend(stayed_up(ctx, watch, &settled, &OwnLogs::default()));
    let ready = if down.is_empty() {
        let units = match probe.previous_units.as_slice() {
            [] => restarted,
            named => named,
        };
        ask_ready(ctx, probe, prev, units)
    } else {
        Ready::No(one_line(&down.join("; ")))
    };
    Some(Previous::Release {
        sha: prev.to_string(),
        ready,
    })
}

fn describe_restored(p: &Previous) -> String {
    match p {
        Previous::NoRelease => "\n  there was no previous release to restore".into(),
        Previous::Release {
            sha,
            ready: Ready::Yes,
        } => {
            format!("\n  previous release {sha} restored and ready")
        }
        Previous::Release {
            sha,
            ready: Ready::No(why),
        } => {
            format!("\n  previous release {sha} restored and NOT READY: {why}")
        }
    }
}

/// Removes the `~/.local/bin` links this release left pointing at nothing; run once the
/// activation can no longer be undone, so a rolled-back activation removes none.
fn remove_dangling_bin_links(ctx: &Ctx) -> Vec<String> {
    let Ok(home) = ctx.cfg.home() else {
        return Vec::new();
    };
    let bin = home.join(".local/bin");
    let roots = [
        ctx.cfg.releases.clone(),
        home.join(spira_config::SPIRA_ENV_REL),
    ];
    let found = match spira_config::dangling_links::scan(&bin, &roots) {
        Ok(found) => found,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(e) => {
            eprintln!(
                "release: WARN: cannot look for dangling links in {}: {e}",
                bin.display()
            );
            return Vec::new();
        }
    };
    let mut removed = Vec::new();
    for d in found {
        match fs::remove_file(&d.link) {
            Ok(()) => {
                let line = format!("{} -> {}", d.link.display(), d.target.display());
                eprintln!("release: removed dangling link {line}");
                removed.push(line);
            }
            Err(e) => eprintln!(
                "release: WARN: cannot remove dangling link {}: {e}",
                d.link.display()
            ),
        }
    }
    removed
}

/// Starts each installed unit whose `X-Spira-StartWhenChanged` paths differ between the old and
/// new release. Runs after the restarts have settled and reads are served, so what it starts
/// sees the new release; a failed start is named and never undoes the activation.
fn start_changed_triggers(
    ctx: &Ctx,
    rendered: &[(String, String, String, bool)],
    roots: &Roots,
    out: &mut Switched,
) {
    for (unit, _, new, _) in rendered {
        let paths = units::start_when_changed(new);
        if paths.is_empty() {
            continue;
        }
        let Some(why) = listed_paths_changed(&paths, roots) else {
            continue;
        };
        eprintln!("release: starting {unit}: {why}");
        match ctx.sc.start_no_block(unit) {
            Ok(()) => out.started.push(format!("{unit} ({why})")),
            Err(e) => eprintln!("release: WARN: could not start {unit} ({why}): {e}"),
        }
    }
}

/// Runs `ctx.channel_plugin` for a release that ships the plugin's marketplace, only when its
/// plugin tree differs from the previous release's or cannot be compared: each reinstall
/// detaches and re-attaches the client's channel. A failure is warned of and never undoes the
/// activation.
fn give_channel_plugin(ctx: &Ctx, roots: &Roots, sha: &str) {
    use spira_config::claude_channel::RELEASE_MARKETPLACE;
    if !roots
        .new
        .join(RELEASE_MARKETPLACE)
        .join(".claude-plugin/marketplace.json")
        .is_file()
    {
        return;
    }
    let Some(why) = listed_paths_changed(&[RELEASE_MARKETPLACE.to_string()], roots) else {
        (ctx.report)("release: spira-sub channel plugin unchanged; not reinstalled");
        return;
    };
    (ctx.report)(&format!(
        "release: installing the spira-sub channel plugin: {why}"
    ));
    if let Err(e) = (ctx.channel_plugin)(ctx.cfg, sha) {
        (ctx.report)(&format!(
            "release: WARN: {sha} is active; the spira-sub channel plugin was not installed: {e}"
        ));
    }
}

/// Has the new release create whichever window indexes the beads database lacks. Skipped where
/// install's phase 4.4 skips it; a failure is warned of and never undoes the activation, because
/// the content door serves without them.
fn ensure_window_indexes(ctx: &Ctx, rel: &Path, sha: &str) {
    if ctx.cfg.lc_system_mode {
        (ctx.report)("release: window indexes not ensured: spira-lc runs as a system service, and its credentials are under /etc/spira-lc");
    } else if ctx.cfg.lc_store_considered() {
        (ctx.report)(
            "release: window indexes not ensured: SPIRA_INSTALL_LC_STORE_CONSIDERED is set",
        );
    } else {
        match ctx
            .reads
            .lc_within(rel, INDEX_BOUND, &["admin-ensure-indexes"])
        {
            Ok(line) => (ctx.report)(&format!("release: {}", one_line(&line))),
            Err(e) => (ctx.report)(&format!(
                "release: WARN: {sha} is active; the window indexes were not ensured: {e}"
            )),
        }
    }
}

/// Every file at `rel` under `root` by path (the file itself, or all under a directory); empty
/// when it does not exist; `None` when it cannot be read.
fn tree_of(root: &Path, rel: &Path) -> Option<std::collections::BTreeMap<PathBuf, Vec<u8>>> {
    let mut files = std::collections::BTreeMap::new();
    let full = root.join(rel);
    if full.is_dir() {
        collect_files(root, rel, &mut files)?;
    } else if full.exists() {
        files.insert(rel.to_path_buf(), std::fs::read(&full).ok()?);
    }
    Some(files)
}

/// The path of a program in a release other than `new`, as `/proc/<pid>/exe` shows it: the
/// release it runs from and its path inside it. `None` for a program outside the releases
/// directory or inside `new`.
fn superseded_program(exe: &Path, releases: &Path, new: &Path) -> Option<PathBuf> {
    let shown = exe.to_string_lossy();
    let shown = shown.strip_suffix(" (deleted)").unwrap_or(&shown);
    let mut parts = Path::new(shown).strip_prefix(releases).ok()?.components();
    let release = parts.next()?.as_os_str();
    (release != new.file_name()? && release != CURRENT).then(|| parts.as_path().to_path_buf())
}

/// Up, long-lived units with a process executing a binary from a superseded release whose
/// bytes differ from the same program in `new`, each with that binary.
fn stale_executables(
    ctx: &Ctx,
    watch: &mut Watch,
    rendered: &[(String, String, String, bool)],
    new: &Path,
) -> Result<Vec<(String, PathBuf)>, String> {
    let mut stale = Vec::new();
    for (unit, _, _, _) in rendered {
        if !unit.ends_with(".service") {
            continue;
        }
        let st = watch
            .state(unit)
            .map_err(|e| format!("{unit}: cannot read its state: {e}"))?;
        if !is_up(&st.active) || st.kind == "oneshot" {
            continue;
        }
        for exe in ctx.sc.executables(unit) {
            let Some(rel_path) = superseded_program(&exe, &ctx.cfg.releases, new) else {
                continue;
            };
            if matches!((fs::read(&exe), fs::read(new.join(&rel_path))), (Ok(a), Ok(b)) if a == b) {
                continue;
            }
            stale.push((unit.clone(), exe));
            break;
        }
    }
    Ok(stale)
}

/// Activation does not finish while a long-lived service still executes a superseded
/// release's binary: restart it, say so, and fail (rolling back) if it is still there.
fn heal_stale_executables(
    ctx: &Ctx,
    rendered: &[(String, String, String, bool)],
    new: &Path,
    out: &mut Switched,
    attempted: &mut Vec<String>,
    (timings, watch): (&mut Timings, &mut Watch),
    store_wait: &mut Option<Duration>,
) -> Vec<String> {
    let first = match stale_executables(ctx, watch, rendered, new) {
        Ok(found) => found,
        Err(e) => return vec![e],
    };
    let mut failed = Vec::new();
    for (unit, exe) in &first {
        eprintln!(
            "release: HEALED: {unit}: a process runs {}; restarting it onto {}",
            exe.display(),
            new.display()
        );
        attempted.push(unit.clone());
        let issued = (ctx.now)();
        timings.issue(unit);
        if let Err(e) = watch
            .mark(unit)
            .and_then(|()| ctx.sc.reset_failed(unit))
            .and_then(|()| restart_unit(ctx.sc, watch, unit))
        {
            watch.forget(unit);
            failed.push(format!(
                "{unit}: still executes a superseded release and restarting it failed: {e}"
            ));
        } else {
            timings.returned(unit);
            if !out.restarted.contains(unit) {
                out.restarted.push(unit.clone());
            }
            if let (STORE_SERVER, Some(spent)) = (unit.as_str(), store_wait.as_mut()) {
                *spent = first_answer(ctx, new, unit, issued, timings);
            }
        }
    }
    if first.is_empty() || !failed.is_empty() {
        return failed;
    }
    let healed: Vec<String> = first.into_iter().map(|(u, _)| u).collect();
    for settled in watch.settle(ctx.sc, &healed, ctx.settle) {
        timings.settled(&settled);
        if unsettled(&settled).is_some() {
            failed.push(format!(
                "{}: did not come up after the restart that cleared its superseded executable",
                settled.unit
            ));
        }
    }
    match stale_executables(ctx, watch, rendered, new) {
        Ok(still) => failed.extend(still.into_iter().filter(|(u, _)| healed.contains(u)).map(
            |(u, e)| {
                format!(
                    "{u}: a process still runs {} after its restart",
                    e.display()
                )
            },
        )),
        Err(e) => failed.push(e),
    }
    failed
}

/// A rollback's second chance: the target release is the one that served before, so a unit
/// that is slow to start is restarted once more under it and reported if still down, never
/// undone onto the release being left. Units the first pass never reached are restarted too.
fn restart_again_under_target(
    ctx: &Ctx,
    restarted: &[String],
    attempted: &[String],
    failed: &[String],
    up_units: &[(String, String)],
    timings: &mut Timings,
    watch: &mut Watch,
) -> Vec<Down> {
    let mut down = Vec::new();
    let mut waiting = Vec::new();
    let mut seen = BTreeSet::new();
    for u in restarted.iter().chain(attempted) {
        if !seen.insert(u.clone()) {
            continue;
        }
        let named = failed.iter().any(|f| f.starts_with(&format!("{u}: ")));
        let up = attempted.contains(u)
            && !named
            && matches!(watch.state(u), Ok(st) if st.active == "active");
        if up {
            continue;
        }
        let cycle: Vec<String> = std::iter::once(u.clone())
            .chain(
                carried_by(ctx.sc, u, up_units)
                    .into_iter()
                    .filter(|m| restarted.contains(m) || attempted.contains(m))
                    .filter(|m| seen.insert(m.clone())),
            )
            .collect();
        let mut marked = Ok(());
        for m in &cycle {
            eprintln!("release: restarting {m} once more under the rollback target");
            timings.issue(m);
            marked = marked.and_then(|()| watch.mark(m).and_then(|()| ctx.sc.reset_failed(m)));
        }
        match marked.and_then(|()| restart_unit(ctx.sc, watch, u)) {
            Ok(()) => {
                for m in cycle {
                    timings.returned(&m);
                    waiting.push(m);
                }
            }
            Err(e) => down.extend(cycle.into_iter().map(|unit| Down {
                unit,
                state: format!("restart failed: {e}"),
            })),
        }
    }
    for settled in watch.settle(ctx.sc, &waiting, ctx.settle) {
        timings.settled(&settled);
        let u = settled.unit;
        if let Some(why) = settled.stuck {
            down.push(Down {
                unit: u,
                state: why,
            });
            continue;
        }
        match settled.state {
            Ok(st) if st.active == "active" => {}
            Ok(st) => down.push(Down {
                unit: u,
                state: format!("ActiveState={}, Result={}", st.active, st.result),
            }),
            Err(e) => down.push(Down {
                unit: u,
                state: format!("cannot read its state: {e}"),
            }),
        }
    }
    let settled: Vec<String> = waiting
        .into_iter()
        .filter(|u| !down.iter().any(|d| &d.unit == u))
        .collect();
    for f in stayed_up(ctx, watch, &settled, &OwnLogs::default()) {
        if let Some((unit, state)) = f.split_once(": ") {
            down.push(Down {
                unit: unit.into(),
                state: state.into(),
            });
        }
    }
    down
}

const OWN_LINE_CHARS: usize = 300;
const OWN_LOG_TAIL_BYTES: u64 = 64 * 1024;

/// Each restarted unit's own append log and its length when the restart was issued, so a
/// failure can quote only what the unit wrote afterwards.
#[derive(Default)]
struct OwnLogs(std::collections::BTreeMap<String, (PathBuf, u64)>);

impl OwnLogs {
    fn mark(&mut self, unit: &str, rendered: &str) {
        if let Some(path) = units::own_log(rendered) {
            let len = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            self.0.insert(unit.into(), (path, len));
        }
    }

    /// The suffix for a failure line: the unit's last line since its restart, or that it wrote none.
    fn since_restart(&self, unit: &str) -> String {
        let Some((path, from)) = self.0.get(unit) else {
            return String::new();
        };
        match last_line_since(path, *from) {
            Some(line) => format!(
                " — its own last line: \"{}\"",
                line.chars().take(OWN_LINE_CHARS).collect::<String>()
            ),
            None => format!(
                " — its own log {} got no line after its restart",
                path.display()
            ),
        }
    }
}

fn last_line_since(path: &Path, from: u64) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let start = if len < from { 0 } else { from }.max(len.saturating_sub(OWN_LOG_TAIL_BYTES));
    f.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::new();
    f.take(OWN_LOG_TAIL_BYTES).read_to_end(&mut buf).ok()?;
    String::from_utf8_lossy(&buf)
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(str::to_string)
}

/// A restarted unit that reached `active` and then left it did not come up: a service that
/// fails after its start job is reported ready is caught by watching it for the settle time,
/// not by one read.
fn stayed_up(ctx: &Ctx, watch: &mut Watch, units: &[String], logs: &OwnLogs) -> Vec<String> {
    const POLLS: u32 = 5;
    let mut gone: BTreeSet<String> = BTreeSet::new();
    let mut failed = Vec::new();
    for _ in 0..POLLS {
        std::thread::sleep(ctx.settle / POLLS);
        for u in units {
            if gone.contains(u) {
                continue;
            }
            let why = match watch.state(u) {
                Ok(st) if st.active == "active" => continue,
                Ok(st) => format!(
                    "did not stay up after its restart (ActiveState={}, Result={}){}",
                    st.active,
                    st.result,
                    logs.since_restart(u)
                ),
                Err(e) => format!("cannot read its state: {e}"),
            };
            gone.insert(u.clone());
            failed.push(format!("{u}: {why}"));
        }
    }
    failed
}

fn revive_failed(ctx: &Ctx, watch: &mut Watch, out: &mut Switched) {
    let failed = match ctx.sc.list_failed("spira-*.service") {
        Ok(f) => f,
        Err(e) => return eprintln!("release: WARN: cannot list failed units: {e}"),
    };
    for u in failed {
        if out.restarted.contains(&u) || !ctx.cfg.unit_dir.join(&u).exists() {
            continue;
        }
        eprintln!("release: {u} is failed; resetting and starting it under the new release");
        match ctx
            .sc
            .reset_failed(&u)
            .and_then(|()| restart_unit(ctx.sc, watch, &u))
        {
            Ok(()) => out.revived.push(u),
            Err(e) => eprintln!("release: WARN: {u} is still failed: {e}"),
        }
    }
}

fn restore_files(changes: &[Change]) -> Vec<String> {
    let mut errs = Vec::new();
    for c in changes {
        if let Err(e) = fsutil::write_atomic(&c.path, &c.old) {
            errs.push(e);
        }
    }
    errs
}

/// Points the env link, and its source stamp, back at what they held before this switch built
/// over them. With no env before, the new one stays linked, so its stamp stays too.
fn restore_env(ctx: &Ctx, env: Option<&spira_env::Built>) -> Result<(), String> {
    let Some(built) = env.filter(|b| b.before.is_some()) else {
        return Ok(());
    };
    let home = ctx.cfg.home()?;
    if let Some(before) = built.replaced() {
        spira_env::restore(&home, before)?;
    }
    spira_env::restore_stamp(&home, built)
}

/// The broker config a switch rewrote, as it was before; `None` when there was none.
struct ReplacedConf {
    path: PathBuf,
    before: Option<String>,
}

impl ReplacedConf {
    fn restore(&self) -> Result<(), String> {
        match &self.before {
            Some(text) => fsutil::write_atomic(&self.path, text),
            None => fs::remove_file(&self.path)
                .map_err(|e| format!("cannot remove {}: {e}", self.path.display())),
        }
    }
}

/// Places the broker config `rel` ships, so the broker runs the one of the release it is on;
/// `Some` when that rewrote the file. A release without the template places nothing.
fn follow_broker_conf(
    cfg: &Config,
    rel: &Path,
    host: &std::collections::BTreeMap<String, String>,
) -> Result<Option<ReplacedConf>, String> {
    let templates = rel.join("systemd");
    if !templates.join(broker::CONF_FILE).is_file() {
        return Ok(None);
    }
    let run = cfg
        .run
        .as_ref()
        .ok_or_else(|| format!("no run directory to place {} in", broker::CONF_FILE))?;
    let path = run.join(broker::CONF_FILE);
    let before = match fs::read_to_string(&path) {
        Ok(text) => Some(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
    };
    let socket = host
        .get(spira_config::broker::SOCKET_KEY)
        .map(String::as_str)
        .unwrap_or_default();
    let wrote = broker::place_conf(&templates, socket, run).map_err(|e| {
        match cfg.broker_socket_refusal.as_str() {
            "" => e,
            why => format!("{e} ({why})"),
        }
    })?;
    if wrote {
        eprintln!("release: wrote {}", path.display());
    }
    Ok(wrote.then_some(ReplacedConf { path, before }))
}

/// The cycle in progress: its events, and the units whose dependants wait on them.
struct Cycling<'w, 'a> {
    restarted: &'w [String],
    watch: &'w mut Watch<'a>,
    waited_on: &'w BTreeSet<String>,
    /// The restarted units' text as the manager has it once the undo has reloaded.
    up: &'w [(String, String)],
}

/// Why a unit's cycle did not end with a new invocation `active`, in words; `None` when it did.
fn unsettled(s: &Settled) -> Option<String> {
    if let Some(why) = &s.stuck {
        return Some(why.clone());
    }
    match &s.state {
        Ok(st) if st.active == "active" => None,
        Ok(st) => Some(format!(
            "the new invocation was not active by its start bound (ActiveState={}, Result={})",
            st.active, st.result
        )),
        Err(e) => Some(format!("cannot read its state: {e}")),
    }
}

fn unit_names(changes: &[Change]) -> Vec<String> {
    changes.iter().map(|c| c.unit.clone()).collect()
}

/// A daemon-reload that, when it hits its call limit, is sent again only if the manager says the
/// timed-out one did not take effect; only a second limit is returned as a timeout.
fn reload_retrying(sc: &dyn Systemctl, units: &[String]) -> Result<(), ReloadFailure> {
    match sc.reload() {
        Err(ReloadFailure::TimedOut(_)) => match sc.loaded(units) {
            Loaded::OnDisk => Ok(()),
            _ => sc.reload(),
        },
        other => other,
    }
}

/// Which release's unit files the rewritten paths hold now.
pub(crate) fn on_disk(changes: &[Change], prev: Option<&str>, sha: &str) -> String {
    let mut held: Vec<String> = changes
        .iter()
        .map(|c| match fs::read_to_string(&c.path) {
            Ok(t) if t == c.new => sha.to_string(),
            Ok(t) if t == c.old => prev.unwrap_or("none").to_string(),
            Ok(_) => "neither release".to_string(),
            Err(e) => format!("unreadable ({e})"),
        })
        .collect();
    held.sort();
    held.dedup();
    match held.len() {
        0 => prev.unwrap_or("none").to_string(),
        1 => held.remove(0),
        _ => format!("a mix of {}", held.join(" and ")),
    }
}

fn current_release(link: &Path) -> String {
    match fs::read_link(link) {
        Ok(t) => t.file_name().map_or_else(
            || t.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        ),
        Err(e) => format!("none ({e})"),
    }
}

/// Put everything back: the tool env, unit files, the broker config, `current`, daemon-reload, and restart what was
/// restarted so it runs the old release again. Returns "" or the problems undoing hit.
#[allow(clippy::too_many_arguments)] // each is one thing the undo puts back
fn undo(
    ctx: &Ctx,
    env: Option<&spira_env::Built>,
    changes: &[Change],
    conf: Option<&ReplacedConf>,
    prev: Option<&str>,
    snap: Option<&deploy::Snapshot>,
    cycling: Option<Cycling>,
    sha: &str,
    back: &ConfigBack,
) -> String {
    let config = back.restore();
    // The env goes first: what is restarted below must resolve the old release's tools.
    let mut errs: Vec<String> = restore_env(ctx, env).err().into_iter().collect();
    errs.extend(snap.map(|s| s.undo_added(ctx.sc)).unwrap_or_default());
    errs.extend(restore_files(changes));
    errs.extend(
        snap.map(deploy::Snapshot::restore_files)
            .unwrap_or_default(),
    );
    errs.extend(conf.and_then(|c| c.restore().err()));
    let cur_link = ctx.cfg.releases.join(CURRENT);
    match prev {
        Some(p) => {
            if let Err(e) = fsutil::atomic_symlink(&cur_link, p) {
                errs.push(e);
            }
        }
        None => {
            if let Err(e) = fs::remove_file(&cur_link) {
                errs.push(format!("cannot remove {}: {e}", cur_link.display()));
            }
        }
    }
    let units = unit_names(changes);
    if let Err(e) = reload_retrying(ctx.sc, &units) {
        let mut said = format!("daemon-reload: {}", e.said());
        if matches!(e, ReloadFailure::TimedOut(_)) {
            said.push_str(&format!(
                "\n    unit files on disk: {}; current: {}; the manager has loaded: {}",
                on_disk(changes, prev, sha),
                current_release(&cur_link),
                ctx.sc.loaded(&units)
            ));
        }
        errs.push(said);
    }
    if let Some(c) = cycling {
        let mut carried = BTreeSet::new();
        for u in c.restarted {
            let cycle: Vec<String> = match carried.contains(u) {
                true => Vec::new(),
                false => std::iter::once(u.clone())
                    .chain(carried_by(ctx.sc, u, c.up))
                    .filter(|m| c.restarted.contains(m) && !carried.contains(m))
                    .collect(),
            };
            let mut unmarked = BTreeSet::new();
            for m in &cycle {
                if let Err(e) = c.watch.mark(m) {
                    errs.push(format!(
                        "cannot read the invocation of {m} before its restart: {e}"
                    ));
                    unmarked.insert(m.clone());
                }
            }
            if !cycle.is_empty() {
                if let Err(e) = restart_unit(ctx.sc, c.watch, u) {
                    errs.push(format!("restart {u} on the previous release: {e}"));
                    for m in &cycle {
                        c.watch.forget(m);
                    }
                    continue;
                }
            }
            carried.extend(cycle.into_iter().skip(1));
            if !unmarked.contains(u) && c.waited_on.contains(u) {
                let s = c
                    .watch
                    .settle(ctx.sc, std::slice::from_ref(u), ctx.settle)
                    .remove(0);
                if let Some(why) = unsettled(&s) {
                    errs.push(format!("{u}: {why}"));
                }
            }
        }
    }
    errs.extend(snap.map(|s| s.restore_units(ctx.sc)).unwrap_or_default());
    format!("{config}{}", incomplete(errs))
}

/// The config transaction a failed switch puts back, and where its failure is recorded.
struct ConfigBack<'a> {
    txn: Option<&'a Txn>,
    judged: &'a Judged,
}

impl ConfigBack<'_> {
    /// Puts the config back, once; the text of its failure, or "".
    fn restore(&self) -> String {
        let Some(txn) = self.txn else {
            return String::new();
        };
        if self.judged.config_restored.replace(true) {
            return String::new();
        }
        let errs = txn.restore();
        if errs.is_empty() {
            return String::new();
        }
        let text = format!(
            "\n  CONFIG RESTORE INCOMPLETE:\n    {}",
            errs.join("\n    ")
        );
        *self.judged.config_failure.borrow_mut() = one_line(&errs.join("; "));
        text
    }
}

fn incomplete(errs: impl IntoIterator<Item = String>) -> String {
    let errs: Vec<String> = errs.into_iter().collect();
    if errs.is_empty() {
        String::new()
    } else {
        format!("\n  UNDO INCOMPLETE:\n    {}", errs.join("\n    "))
    }
}

/// What the deployment adapter, or the record of its last plan, asks a switch to do besides
/// what the built-in renderer does.
#[derive(Default)]
struct Intent {
    /// The adapter's accepted plan; `None` selects the built-in renderer.
    plan: Option<deploy::Plan>,
    /// The files the last plan placed that this switch takes away.
    removals: Vec<(deploy::Kind, PathBuf)>,
    /// The adapter's readiness probe; `None` when no adapter is named.
    probe: Option<Probe>,
}

/// Records an activation that stands: the units it restarted and the probe's outcome.
type Live<'a> = dyn Fn(&[String], Option<&Ready>) -> Result<(), String> + 'a;

/// How a switch asks the adapter whether a release is ready.
struct Probe {
    program: PathBuf,
    deadline: Duration,
    /// The units the last plan placed: what the probe is told of the release being restored.
    previous_units: Vec<String>,
}

/// What the switch learned that the release's record keeps: set as it learns, read by the caller
/// when the switch fails.
#[derive(Default)]
struct Judged {
    cause: Cell<Option<Cause>>,
    ready: RefCell<Option<Ready>>,
    previous: RefCell<Option<Previous>>,
    why: RefCell<String>,
    config_restored: Cell<bool>,
    config_failure: RefCell<String>,
}

impl Intent {
    fn is_idle(&self) -> bool {
        self.plan.is_none() && self.removals.is_empty()
    }
}

/// The units of `plan` already on the host as the switch's render step holds them: name, text now,
/// text planned, changed. A new unit is started by the switch, not restarted by it.
fn planned_units(plan: &deploy::Plan) -> Vec<(String, String, String, bool)> {
    plan.units()
        .filter(|e| e.path.exists())
        .map(|e| {
            let old = fs::read_to_string(&e.path).unwrap_or_default();
            let changed = old != e.content || dropin_changed(plan, &e.name());
            (e.name(), old, e.content.clone(), changed)
        })
        .collect()
}

/// Whether a drop-in of `parent` is new on the host, or differs from it in content or mode.
fn dropin_changed(plan: &deploy::Plan, parent: &str) -> bool {
    plan.entries
        .iter()
        .filter(|e| e.kind == deploy::Kind::DropIn)
        .filter(|e| deploy::dropin_parent(&e.path).as_deref() == Some(parent))
        .any(|e| {
            let on_host = fs::read(&e.path).ok().zip(fs::metadata(&e.path).ok());
            on_host.is_none_or(|(bytes, m)| {
                bytes != e.content.as_bytes()
                    || std::os::unix::fs::MetadataExt::mode(&m) & 0o7777 != e.mode
            })
        })
}

/// Judges what `sha` is to be switched onto before anything changes: the adapter's plan, or
/// without an adapter the recorded files of a plan that the built-in renderer does not manage.
fn intend(ctx: &Ctx, sha: &str, rel: &Path, txn: Option<&Txn>) -> Result<Intent, String> {
    let cfg = ctx.cfg;
    if !cfg.deploy_adapter_refusal.is_empty() {
        return Err(format!(
            "cannot tell whether a deployment adapter is named, so no renderer is chosen; nothing changed: {}",
            cfg.deploy_adapter_refusal
        ));
    }
    let program = deploy::adapter_path(&cfg.deploy_adapter)?;
    let deadline = program
        .as_ref()
        .map(|_| deploy::ready_deadline(&cfg.deploy_ready_secs, &cfg.deploy_ready_secs_refusal))
        .transpose()?;
    let record = deploy::read_record(&cfg.state_dir()?)?;
    let instance = cfg.instance();
    let Some(program) = program else {
        if record.is_empty() {
            return Ok(Intent::default());
        }
        let templates = units::templates(rel)?;
        let managed = |kind: deploy::Kind, path: &Path| {
            kind == deploy::Kind::Unit
                && path.file_name().is_some_and(|n| {
                    units::template_for(&n.to_string_lossy(), &templates, &instance).is_some()
                })
        };
        return Ok(Intent {
            plan: None,
            removals: deploy::removals(&record, None, &managed)?,
            probe: None,
        });
    };
    let host = cfg.host_values()?;
    let managed = units::installed(&cfg.unit_dir, rel, &instance)?
        .into_iter()
        .filter(|m| units::gate_open(&m.template, &host))
        .filter(|m| !units::left_to_unit_ensure(&m.template, &host))
        .map(|m| m.installed)
        .collect();
    let rules = deploy::Rules {
        unit_dir: &cfg.unit_dir,
        releases: &cfg.releases,
        run: cfg.run.as_deref(),
        config_files: cfg
            .toml_spec()
            .iter()
            .flat_map(|s| s.split(':').map(PathBuf::from))
            .collect(),
        managed,
        local_units: deploy::LocalManifest::of(&cfg.local_units, &cfg.local_units_refusal),
    };
    let scratch = txn.map(|_| config_delta::scratch_dir()).transpose()?;
    let config = match (txn, &scratch) {
        (Some(t), Some(dir)) => t.stage(dir),
        _ => cfg
            .toml_spec()
            .ok_or_else(|| "SPIRA_TOML names no config to show the adapter".to_string()),
    };
    let plan = config.and_then(|config| {
        deploy::render(
            ctx.adapter,
            &program,
            &deploy::Request {
                sha,
                release: rel,
                instance: &instance,
                unit_dir: &cfg.unit_dir,
                config: &config,
            },
            &rules,
        )
    });
    if let Some(dir) = scratch {
        let _ = fs::remove_dir_all(dir);
    }
    let plan = plan?;
    let removals = deploy::removals(&record, Some(&plan), &|_, _| false)?;
    let previous_units = record
        .iter()
        .filter(|(k, _)| *k == deploy::Kind::Unit)
        .filter_map(|(_, p)| p.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .collect();
    Ok(Intent {
        plan: Some(plan),
        removals,
        probe: deadline.map(|deadline| Probe {
            program,
            deadline,
            previous_units,
        }),
    })
}

/// Switch onto `sha` with the config changes `delta` carries: validated by `sha`'s own
/// `spira-config` before anything changes, added keys written before the flip, dropped keys
/// removed after it, and the config put back when the switch fails. `Ok` carries the undo
/// record and any problem dropping keys hit after the flip (the switch itself stood).
fn switch_with_config(
    ctx: &Ctx,
    sha: &str,
    txn: Option<&Txn>,
    install_new: bool,
    require_ready: bool,
    live: &Live<'_>,
    judged: &Judged,
) -> Result<(Switched, Option<String>), String> {
    let rel = verify::release_dir(ctx.cfg, sha)?;
    let problems = verify::check_files(&rel, sha);
    if !problems.is_empty() {
        return Err(format!(
            "release {sha} does not match its MANIFEST; not activating:\n  {}",
            problems.join("\n  ")
        ));
    }
    let intent = intend(ctx, sha, &rel, txn)?;
    let _sessions = sessions::finish_first(ctx, &rel)?;
    if let Some(t) = txn {
        t.apply_pre()?;
    }
    let back = ConfigBack { txn, judged };
    let out = match switch(ctx, sha, install_new, require_ready, live, &intent, &back) {
        Ok(o) => o,
        Err(e) => {
            let late = back.restore();
            return Err(format!("{e}{late}"));
        }
    };
    let late = txn
        .and_then(|t| t.apply_post().err())
        .map(|e| format!("{sha} is active but the config keys it drops could not be removed: {e}"));
    Ok((out, late))
}

/// The bound on a step of the new release that waits for nothing of systemd's.
const RELEASE_STEP: Duration = Duration::from_secs(120);

/// Tells `unit-ensure` to wait out a slow systemd.
pub const WAIT_FOR_SYSTEMD: &str = "--wait-for-systemd";

/// Install and enable the units the release at `sha` ships that the box does not have yet,
/// through the release's own `unit-ensure` (which owns the manifest: gates, enable flags,
/// watchers). `switch` only rewrites units already on disk. A release with no `unit-ensure`
/// has nothing to install them with and is skipped.
pub fn ensure_new_units(cfg: &Config, sha: &str) -> Result<(), String> {
    let rel = verify::release_dir(cfg, sha)?;
    if !fsutil::is_executable(&rel.join("bin/unit-ensure")) {
        return Ok(());
    }
    // Only the activation waits long for systemd; the landing pass runs unit-ensure without this.
    let args = ["--retire", WAIT_FOR_SYSTEMD];
    // No limit on the whole step: each of its calls to systemd has its own.
    let status = run_new_release(cfg, &rel, "unit-ensure", &args, Duration::ZERO)?;
    if status.success() {
        return Ok(());
    }
    Err(format!(
        "{sha}: unit-ensure could not install its new units ({status})"
    ))
}

/// Gives the client the channel plugin through the release's own `spira-install`, which this
/// crate cannot link: `install` depends on it.
pub fn install_channel_plugin(cfg: &Config, sha: &str) -> Result<(), String> {
    let rel = verify::release_dir(cfg, sha)?;
    let status = run_new_release(
        cfg,
        &rel,
        "spira-install",
        &["--channel-plugin"],
        RELEASE_STEP,
    )?;
    if status.success() {
        return Ok(());
    }
    Err(format!(
        "{sha}: spira-install --channel-plugin failed ({status})"
    ))
}

/// Points `cmd` at the release at `rel`: its pre-activate environment, and no inherited repo.
pub(crate) fn in_release(cmd: &mut Command, cfg: &Config, rel: &Path) -> Result<(), String> {
    cmd.env_remove("SPIRA_REPO");
    for (k, v) in verify::pre_activate_env(cfg, rel)? {
        cmd.env(k, v);
    }
    Ok(())
}

/// Runs the release's own `bin/<tool> <arg>` under its pre-activate environment, printing
/// what it says.
fn run_new_release(
    cfg: &Config,
    rel: &Path,
    tool: &str,
    args: &[&str],
    bound: Duration,
) -> Result<std::process::ExitStatus, String> {
    let bin = rel.join("bin").join(tool);
    // batch-job: one step of the new release's own; a zero bound is none to timeout(1)
    let mut cmd = spira_config::bounded::timeout();
    cmd.arg(bound.as_secs().to_string()).arg(&bin).args(args);
    if args.contains(&WAIT_FOR_SYSTEMD) {
        // Live, so that what the step is waiting on is seen while it waits.
        cmd.stderr(std::process::Stdio::inherit());
    }
    in_release(&mut cmd, cfg, rel)?;
    let out = cmd
        .counted()
        .output()
        .map_err(|e| format!("cannot run {}: {e}", bin.display()))?;
    for l in String::from_utf8_lossy(&out.stdout)
        .lines()
        .chain(String::from_utf8_lossy(&out.stderr).lines())
    {
        eprintln!("release: {l}");
    }
    Ok(out.status)
}

/// The unit whose `RefuseManualStop=yes` denies a restart job; `systemctl kill` plus its
/// `Restart=always` is the sanctioned way to cycle it.
const KILL_RESTARTED: &str = spira_config::restart_bound::STORE_UNIT;

/// The compiler cache's storage backend; its restart leaves the sccache server holding dead
/// connections, so [`cycle_cache_server`] follows it.
const COMPILER_CACHE_BACKEND: &str = "sccache-dav.service";

/// Generated registry files; the index carries a stat-derived stamp that differs on every build.
pub(crate) const GENERATED_KEYS: &str = "spira/conf.d.keys.generated.sh";
const REGISTRY_DERIVED: [&str; 2] = ["spira/conf.d.index", GENERATED_KEYS];

/// The two release roots a unit's paths resolve under: the one `current` named before this
/// switch, and the one it switches to.
struct Roots<'a> {
    /// `None` when no release was current.
    old: Option<&'a Path>,
    new: &'a Path,
}

fn collect_files(
    root: &Path,
    dir: &Path,
    files: &mut std::collections::BTreeMap<PathBuf, Vec<u8>>,
) -> Option<()> {
    for entry in std::fs::read_dir(root.join(dir)).ok()? {
        let rel = dir.join(entry.ok()?.file_name());
        let full = root.join(&rel);
        if full.is_dir() {
            collect_files(root, &rel, files)?;
        } else {
            files.insert(rel, std::fs::read(&full).ok()?);
        }
    }
    Some(())
}

/// The first of `paths` (files, or directories taken whole) whose bytes differ between the old
/// and new release root, with the first differing file in it; `Err` says why they cannot be
/// compared, and no old root is such a case. `None` when every one matches.
fn first_change<'a>(
    paths: &[&'a str],
    roots: &Roots,
) -> Option<Result<(&'a str, PathBuf), String>> {
    let Some(old) = roots.old else {
        return Some(Err("no previous release to compare against".into()));
    };
    for &p in paths {
        let (Some(mut o), Some(mut n)) =
            (tree_of(old, Path::new(p)), tree_of(roots.new, Path::new(p)))
        else {
            return Some(Err(format!("cannot compare {p} between releases")));
        };
        for derived in REGISTRY_DERIVED {
            o.remove(Path::new(derived));
            n.remove(Path::new(derived));
        }
        if let Some(file) = first_difference(&o, &n) {
            return Some(Ok((p, file.clone())));
        }
    }
    None
}

/// [`first_change`] as a reason naming the listed path.
fn listed_paths_changed(paths: &[String], roots: &Roots) -> Option<String> {
    let paths: Vec<&str> = paths.iter().map(String::as_str).collect();
    first_change(&paths, roots)
        .map(|c| c.map_or_else(|why| why, |(listed, _)| format!("{listed} changed")))
}

fn first_difference<'a>(
    o: &'a std::collections::BTreeMap<PathBuf, Vec<u8>>,
    n: &'a std::collections::BTreeMap<PathBuf, Vec<u8>>,
) -> Option<&'a PathBuf> {
    o.keys()
        .chain(n.keys())
        .filter(|p| o.get(*p) != n.get(*p))
        .min()
}

/// The units of `up` a restart of `unit` restarts too. `PartOf=` leaves a stopped or failed one
/// where it is, and a kill carries nothing.
fn carried_by(sc: &dyn Systemctl, unit: &str, up: &[(String, String)]) -> Vec<String> {
    if unit == KILL_RESTARTED {
        return Vec::new();
    }
    let mut with = units::restarted_with(unit, up);
    with.retain(|m| matches!(sc.state(m), Ok(st) if is_up(&st.active)));
    with
}

fn restart_unit(sc: &dyn Systemctl, watch: &mut Watch, unit: &str) -> Result<(), String> {
    if unit == KILL_RESTARTED {
        return sc.kill(unit);
    }
    sc.restart(unit)?;
    if unit == COMPILER_CACHE_BACKEND {
        if let Some(warning) = cycle_cache_server(sc, watch) {
            eprintln!("{warning}");
        }
    }
    Ok(())
}

/// Cycled as a unit so only its cgroup is signalled: other sccache servers belong to someone
/// else. An inactive unit is left for the next build setup. Best effort: a failure is only the
/// returned warning.
pub(crate) fn cycle_cache_server(sc: &dyn Systemctl, watch: &mut Watch) -> Option<String> {
    let unit = format!("{}.service", spira_config::build::SERVER_UNIT);
    let cycled = watch.state(&unit).and_then(|s| match s.active.as_str() {
        "active" => sc.restart(&unit),
        _ => Ok(()),
    });
    cycled
        .err()
        .map(|e| format!("release: {unit} did not restart: {}", one_line(&e)))
}

/// The binary that must perform `release <cmd> <sha>`, for the verbs that judge the target
/// release: its own, so another release's code never judges it. `None` when `me` already is that
/// binary, the release carries none, or `cmd` is another verb; an error when its files fail the
/// manifest check.
///
/// Takes the releases directory alone: deciding whether to hand over must not resolve config,
/// because the process-wide config resolves once and a resolution before the release's delta is
/// staged caches its refusal of every key the delta adds.
pub fn handover_target(
    cmd: &str,
    rest: &[String],
    releases: &Path,
    me: &Path,
) -> Result<Option<PathBuf>, String> {
    let ("verify" | "activate", Some(sha)) = (cmd, rest.first()) else {
        return Ok(None);
    };
    // Judged by the running program: an older release's own binary may not know the name.
    if cmd == "verify" && verify::is_named_by_version(releases, sha) {
        return Ok(None);
    }
    if !crate::is_sha(sha) {
        return Err(format!(
            "{sha:?} is not a full commit sha (40 hex digits); releases are named by exactly that"
        ));
    }
    let rel = releases.join(sha);
    if !rel.is_dir() {
        return Err(format!("no release {sha} in {}", releases.display()));
    }
    let bin = rel.join("bin").join("release");
    let (Ok(bin_real), Ok(me_real)) = (fs::canonicalize(&bin), fs::canonicalize(me)) else {
        return Ok(None);
    };
    if bin_real == me_real {
        return Ok(None);
    }
    let problems = verify::check_files(&rel, sha);
    if !problems.is_empty() {
        return Err(format!(
            "release {sha} fails verify; not handing {cmd} to its binary:\n  {}",
            problems.join("\n  ")
        ));
    }
    Ok(Some(bin))
}

/// The home and repo a release's own `spira-config resolve` is pointed at: the release itself.
pub(crate) fn resolve_env(rel: &Path) -> [(&'static str, PathBuf); 2] {
    [
        ("SPIRA_HOME", rel.join("spira")),
        ("SPIRA_REPO", rel.to_path_buf()),
    ]
}

/// `release activate <sha> [--hotfix <reason>]`.
pub fn activate(ctx: &Ctx, sha: &str, hotfix_reason: Option<&str>) -> Result<Switched, String> {
    let state = ctx.cfg.state_dir()?;
    fs::create_dir_all(&state).map_err(|e| format!("cannot create {}: {e}", state.display()))?;
    let rel = verify::release_dir(ctx.cfg, sha)?;
    let standing = read_hotfix(&state)?;
    let after = hotfix_rule(ctx, standing.clone(), sha, hotfix_reason)?;
    let history = read_history(&state)?;
    let (delta, kept) = config_delta::complete_for(ctx.cfg, &rel, config_delta::load(&rel)?)?;
    let delta = delta.or_else(|| {
        (!config_delta::load_retired(&state).is_empty()
            || config_delta::must_resolve(ctx.cfg, &rel))
        .then(config_delta::Delta::default)
    });
    let txn = delta
        .as_ref()
        .map(|d| config_delta::prepare(ctx.cfg, &rel, d, true))
        .transpose()?;
    let entry = HistEntry {
        sha: sha.to_string(),
        hotfix: hotfix_reason.map(one_line),
    };
    let mut activated = history.clone();
    if activated.last() != Some(&entry) {
        activated.push(entry);
    }
    let recorded = std::cell::Cell::new(false);
    let live = |restarted: &[String], ready: Option<&Ready>| {
        write_history(&state, &activated)?;
        let detail = Detail {
            restarted: restarted.to_vec(),
            ready: ready.cloned(),
            previous: None,
            cause: None,
        };
        if let Err(e) = machine::enter_detailed(
            &state,
            sha,
            ReleaseState::Activated,
            "current switched",
            &detail,
        ) {
            return write_history(&state, &history).and(Err(e));
        }
        recorded.set(true);
        match &after {
            HotfixAfter::Unchanged | HotfixAfter::Superseded(_) => {}
            HotfixAfter::Record(h) => {
                eprintln!("release: RUNNING UNLANDED {}: {}", h.sha, h.reason);
                write_hotfix(&state, Some(h))?;
            }
        }
        if let Some(t) = &txn {
            config_delta::save_undo(&state, sha, &t.undo, &t.undo_writers)?;
            config_delta::save_retired(&state, &t.deferred)?;
        }
        Ok(())
    };
    let mut cleared = false;
    if let HotfixAfter::Superseded(h) = &after {
        eprintln!(
            "release: hotfix {} has landed and is in {sha}; superseded",
            h.sha
        );
        write_hotfix(&state, None)?;
        cleared = true;
    }
    let judged = Judged::default();
    let (mut out, late) =
        match switch_with_config(ctx, sha, txn.as_ref(), true, true, &live, &judged) {
            Ok(done) => done,
            Err(e) => {
                let unrecorded = recorded
                    .get()
                    .then(|| write_history(&state, &history))
                    .and_then(Result::err)
                    .or_else(|| {
                        (cleared || recorded.get())
                            .then(|| write_hotfix(&state, standing.as_ref()))
                            .and_then(Result::err)
                    })
                    .or_else(|| undone_in_record(&state, sha, &judged).err());
                return Err(match unrecorded {
                    Some(why) => {
                        format!("{e}\n  THE RECORD OF THE UNDONE ACTIVATION IS STILL THERE: {why}")
                    }
                    None => e,
                });
            }
        };
    // The release is in force even when its config could not be shed.
    clear_retired_alarms(ctx, sha);
    if let Some(e) = late {
        return Err(e);
    }
    announce(ctx, sha, &out.restarted);
    out.notices.extend(kept);
    Ok(out)
}

const ANNOUNCE_FLUSH: Duration = Duration::from_secs(1);

/// Publishes `release/active` and waits for the broker to take it: the process may exit next.
/// The switch already stands, so a failure is only said.
fn announce(ctx: &Ctx, sha: &str, restarted: &[String]) {
    let at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let payload = serde_json::json!({ "sha": sha, "at": at, "restarted": restarted });
    let sent = (ctx.publisher)().and_then(|p| {
        declare(&p);
        p.publish(spira_pub::Class::State, "release/active", &payload)
            .and_then(|()| {
                clear_orphaned_conditions(ctx, &p);
                p.flush(ANNOUNCE_FLUSH)
            })
    });
    if let Err(e) = sent {
        eprintln!("release: WARN: {sha} is active; release/active was not published: {e}");
    }
}

/// Has the release now in force clear the held alarms on its retired list (`incident
/// clear-retired`). The switch already stands, so a failure is only said; the next activation
/// tries again. A release that ships no list predates the verb, and is not asked.
fn clear_retired_alarms(ctx: &Ctx, sha: &str) {
    let done = verify::release_dir(ctx.cfg, sha).and_then(|rel| {
        if !rel.join("spira/retired-alarms").is_file() {
            return Ok(());
        }
        let status = run_new_release(ctx.cfg, &rel, "incident", &["clear-retired"], RELEASE_STEP)?;
        status
            .success()
            .then_some(())
            .ok_or_else(|| status.to_string())
    });
    if let Err(e) = done {
        (ctx.report)(&format!(
            "release: WARN: {sha} is active; its retired alarms were not all cleared: {e}"
        ));
    }
}

fn declare(p: &spira_pub::Publisher) {
    p.ended_values(
        spira_pub::Ended::Clears,
        &[spira_pub::topics::WATCH_ROWS, spira_pub::topics::ALARMS],
    );
}

/// The conditions deleted writers last held: no writer is left to clear them.
const ORPHANED_CONDITIONS: [&str; 3] = [
    "watch/publish-backlog/#",
    "watch/transitions/#",
    "alarm/host-round-slot",
];

fn clear_orphaned_conditions(ctx: &Ctx, p: &spira_pub::Publisher) {
    for filter in ORPHANED_CONDITIONS {
        let held = match (ctx.retained)(filter) {
            Ok(held) => held,
            Err(e) => {
                eprintln!("release: WARN: {filter} was not read, so it stays: {e}");
                continue;
            }
        };
        for topic in held.keys() {
            if let Err(e) = p.clear(topic) {
                eprintln!("release: WARN: {topic} was not cleared: {e}");
            }
        }
    }
}

/// A failed activation leaves its release `rolled_back`, whether or not it got as far as
/// `activated`. A release that never reached `published` has no activation to undo.
fn undone_in_record(state: &Path, sha: &str, judged: &Judged) -> Result<(), String> {
    const WHY_CHARS: usize = 500;
    match machine::load(state, sha)?.and_then(|r| r.state()) {
        None | Some(ReleaseState::Published | ReleaseState::Activated) => {
            let why = judged.why.borrow();
            let reason = match why.as_str() {
                "" => "activation failed and was undone".to_string(),
                w => format!(
                    "activation failed and was undone: {}",
                    w.chars().take(WHY_CHARS).collect::<String>()
                ),
            };
            let detail = Detail {
                cause: judged.cause.get(),
                restarted: Vec::new(),
                ready: judged.ready.borrow().clone(),
                previous: judged.previous.borrow().clone(),
            };
            machine::enter_detailed(state, sha, ReleaseState::RolledBack, &reason, &detail)
        }
        Some(_) => Ok(()),
    }
}

/// `release activate`'s and `release rollback`'s exit status while another of either runs.
/// No other failure of those commands uses it.
pub const BUSY_STATUS: u8 = 75;

/// Why `release activate` or `release rollback` did not succeed, with its exit status.
#[derive(Debug, PartialEq, Eq)]
pub struct Refusal {
    pub status: u8,
    pub message: String,
}

impl From<String> for Refusal {
    fn from(message: String) -> Refusal {
        Refusal { status: 1, message }
    }
}

/// Takes the exclusion between activations and rollbacks, or refuses before anything changes.
/// It is never `<queue dir>/<repo>/lock.activate`: callers hold that one while running us.
pub(crate) fn exclusive(state: &Path) -> Result<waiting::Run, Refusal> {
    waiting::claim(state).map_err(|e| match e {
        waiting::NotClaimed::Held(sha) => Refusal {
            status: BUSY_STATUS,
            message: format!(
                "an activation of {} is running; nothing changed; run `release activating`, and run this again when it prints `none`",
                if sha.is_empty() { "a release not yet named" } else { &sha }
            ),
        },
        waiting::NotClaimed::Unusable(why) => Refusal::from(format!(
            "cannot exclude another activation, so nothing changed: {why}; make the file usable, then run this again"
        )),
    })
}

/// Leaves `sha`'s record able to become `activated`, or refuses before any unit changes.
pub(crate) fn settle_record(cfg: &Config, state: &Path, sha: &str) -> Result<(), String> {
    let recorded = machine::load(state, sha)?.and_then(|r| r.state());
    if recorded == Some(ReleaseState::Cut) {
        return Err(format!(
            "release {sha} is cut; it cannot become activated; run `release verify {sha}`, then activate it again"
        ));
    }
    let unpublished = matches!(
        recorded,
        Some(ReleaseState::Accepted | ReleaseState::RolledBack)
    );
    if unpublished || current(cfg).as_deref() != Some(sha) {
        machine::enter(state, sha, ReleaseState::Published, "activation started")?;
    }
    Ok(())
}

/// `release rollback`: [`rollback`] or [`rollback_requiring_ready`] under the exclusion, the
/// release left then recorded `rolled_back`.
pub fn rollback_recording(ctx: &Ctx, require_ready: bool) -> Result<String, Refusal> {
    let state = ctx.cfg.state_dir()?;
    let mut run = exclusive(&state)?;
    let history = read_history(&state)?;
    if let Some(target) = history.len().checked_sub(2).map(|i| &history[i].sha) {
        run.start(target)?;
    }
    let from = current(ctx.cfg);
    let sha = rollback_with(ctx, require_ready)?;
    if let Some(from) = from {
        let why = format!("rolled back to {sha}");
        machine::enter(&state, &from, ReleaseState::RolledBack, &why)?;
    }
    Ok(sha)
}

/// `release rollback`: activate the release below the top of the history stack, leaving it
/// current even when it is not ready.
pub fn rollback(ctx: &Ctx) -> Result<String, String> {
    rollback_with(ctx, false)
}

/// `release rollback --require-ready`: the same, but the switch is undone, and nothing recorded,
/// unless the target comes up and is ready.
pub fn rollback_requiring_ready(ctx: &Ctx) -> Result<String, String> {
    rollback_with(ctx, true)
}

fn rollback_with(ctx: &Ctx, require_ready: bool) -> Result<String, String> {
    let state = ctx.cfg.state_dir()?;
    let mut history = read_history(&state)?;
    let Some(top) = history.last().cloned() else {
        return Err("no activation history; nothing to roll back".into());
    };
    let cur = current(ctx.cfg);
    if cur.as_deref() != Some(top.sha.as_str()) {
        return Err(format!(
            "current is {} but the last activation recorded is {}; the record and the system disagree, refusing to guess",
            cur.as_deref().unwrap_or("unset"),
            top.sha
        ));
    }
    if history.len() < 2 {
        return Err(format!(
            "{} is the only release ever activated; nothing to roll back to",
            top.sha
        ));
    }
    let prev = history[history.len() - 2].clone();
    let undo = config_delta::load_undo(&state, &top.sha)?;
    let txn = match &undo {
        Some(d) => {
            let rel = verify::release_dir(ctx.cfg, &prev.sha)?;
            let mut txn = config_delta::prepare(ctx.cfg, &rel, d, false)?;
            txn.carry(config_delta::load_undo_writers(&state, &top.sha)?);
            Some(txn)
        }
        None => None,
    };
    let (switched, late) = switch_with_config(
        ctx,
        &prev.sha,
        txn.as_ref(),
        false,
        require_ready,
        &|_, _| Ok(()),
        &Judged::default(),
    )?;
    config_delta::clear_undo(&state, &top.sha);
    config_delta::save_retired(&state, &[])?;
    history.pop();
    write_history(&state, &history)?;
    let rec = prev.hotfix.as_ref().map(|r| Hotfix {
        sha: prev.sha.clone(),
        reason: r.clone(),
        at: fsutil::now_rfc3339(),
    });
    write_hotfix(&state, rec.as_ref())?;
    announce(ctx, &prev.sha, &switched.restarted);
    clear_retired_alarms(ctx, &prev.sha);
    if !switched.down.is_empty() {
        let units: Vec<String> = switched
            .down
            .iter()
            .map(|d| {
                format!(
                    "{} ({}): systemctl --user start {}",
                    d.unit, d.state, d.unit
                )
            })
            .collect();
        let config = late.map(|e| format!("\n  {e}")).unwrap_or_default();
        return Err(format!(
            "rolled back to {}; {} unit(s) not up:\n  {}{config}",
            prev.sha,
            units.len(),
            units.join("\n  ")
        ));
    }
    let mut problems: Vec<String> = Vec::new();
    if let Some(why) = switched.not_ready {
        problems.push(format!(
            "rolled back to {}, which stays current; the deployment adapter says it is not ready: {why}",
            prev.sha
        ));
    }
    problems.extend(late);
    match problems.is_empty() {
        true => Ok(prev.sha),
        false => Err(problems.join("\n  ")),
    }
}

/// `release status`. Reads the hotfix record itself, never re-derived elsewhere: doctor,
/// the ops pane and watchtower all key off THIS text (`RUNNING UNLANDED` / `ALERT`) instead
/// of reading `$SPIRA_RUN/release/hotfix` or computing an age of their own (sp-6p20x).
pub fn status(cfg: &Config) -> Result<String, String> {
    let mut s = format!(
        "current {}\n",
        current(cfg).unwrap_or_else(|| "none".into())
    );
    if let Ok(state) = cfg.state_dir() {
        let h = read_history(&state)?;
        if h.len() >= 2 {
            s.push_str(&format!("previous {}\n", h[h.len() - 2].sha));
        }
        if let Some(hf) = read_hotfix(&state)? {
            s.push_str(&format!(
                "RUNNING UNLANDED {}: {} (since {})\n",
                hf.sha, hf.reason, hf.at
            ));
            // ALERT once the hotfix has stood at least `hotfix_alert_hours` (default 4h,
            // DESIGN.md "Hotfix: visibility"). A `since` this crate itself did not write
            // (corrupt or hand-edited) never alerts silently-as-zero: it is simply not aged.
            if let Some(started) = fsutil::parse_rfc3339(&hf.at) {
                let threshold = cfg.hotfix_alert_hours()?;
                let age_hours = fsutil::now_secs().saturating_sub(started) / 3600;
                if age_hours >= threshold {
                    s.push_str(&format!(
                        "ALERT hotfix {} standing {age_hours}h >= threshold {threshold}h\n",
                        hf.sha
                    ));
                }
            }
        }
    }
    Ok(s)
}

#[cfg(test)]
mod handover_tests {
    use super::*;

    const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

    /// A releases dir holding one release, with `bin/release` when `with_bin`, and a MANIFEST
    /// that `check_files` accepts; and another file standing for the caller's binary.
    fn releases(with_bin: bool) -> (testkit::TempDir, PathBuf, PathBuf) {
        let dir = testkit::TempDir::new("handover");
        let releases = dir.join("releases");
        let rel = releases.join(SHA);
        fs::create_dir_all(rel.join("bin")).unwrap();
        if with_bin {
            fs::write(rel.join("bin/release"), "").unwrap();
        }
        let m = crate::manifest::Manifest {
            commit: SHA.into(),
            built: None,
            repo: None,
            entries: crate::manifest::Manifest::scan(&rel).unwrap(),
        };
        fs::write(rel.join("MANIFEST"), m.render()).unwrap();
        assert_eq!(verify::check_files(&rel, SHA), Vec::<String>::new());
        let me = dir.join("caller");
        fs::write(&me, "").unwrap();
        (dir, releases, me)
    }

    fn decide(cmd: &str, releases: &Path, me: &Path) -> Result<Option<PathBuf>, String> {
        handover_target(cmd, &[SHA.to_string()], releases, me)
    }

    #[test_id(t1n3fay)]
    #[test]
    fn verify_and_activate_by_another_binary_go_to_the_targets_own() {
        let (_dir, releases, me) = releases(true);
        let own = releases.join(SHA).join("bin/release");
        for cmd in ["verify", "activate"] {
            assert_eq!(decide(cmd, &releases, &me), Ok(Some(own.clone())), "{cmd}");
            assert_eq!(
                decide(cmd, &releases, &own),
                Ok(None),
                "{cmd} by the target's binary"
            );
        }
        assert_eq!(
            decide("status", &releases, &me),
            Ok(None),
            "no other verb is handed over"
        );
    }

    #[test_id(tjaytzl)]
    #[test]
    fn a_release_without_a_release_binary_is_left_to_the_caller() {
        let (_dir, releases, me) = releases(false);
        for cmd in ["verify", "activate"] {
            assert_eq!(decide(cmd, &releases, &me), Ok(None), "{cmd}");
        }
    }

    #[test_id(tb6yevj)]
    #[test]
    fn a_target_failing_its_manifest_is_refused_naming_the_verb_and_the_problem() {
        let (_dir, releases, me) = releases(true);
        fs::write(releases.join(SHA).join("stray"), "").unwrap();
        let e = decide("verify", &releases, &me).expect_err("an unverifiable target is refused");
        assert!(e.contains("not handing verify to its binary"), "{e}");
        assert!(e.contains("stray"), "{e}");
    }
}

#[cfg(test)]
mod declared {
    use super::*;

    #[test_id(tksn9bp)]
    #[test]
    fn release_declares_watch_rows_and_alarms_cleared() {
        let publisher = spira_pub::Publisher::offline("release").unwrap();
        declare(&publisher);
        assert_eq!(
            publisher.up_record()["ended"],
            serde_json::json!({"alarm/#": "clears", "watch/#": "clears"}),
        );
    }
}
