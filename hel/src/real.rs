//! The real world: the destruction chokepoint in-process (`reap.rs`, sp-9envm); base
//! (family W) in-process too (sp-o88bx, "wave 4.12", `spira_config::repos`); what has not
//! moved too: the bead reads, the landed close and the label removal the lib.sh seam used to
//! answer are the store's own verbs over [`LcClient`], in-process. `gh` is the one child, for
//! the one forge question.

use spira_config::bounded::Counted as _;
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use serde_json::Value;
use spira_store::lc_call::LcClient;

use crate::ports::{Base, PrFailure, PrView, Repo, Sent, World};
use crate::reap;

/// The settings the retired lib.sh context seam echoed: `reaplog` (display text for "see …")
/// and `gh_timeout` (`${GH_TIMEOUT:-120}`), read from the same environment lib.sh saw.
pub fn context_settings(env: &dyn Fn(&str) -> Option<String>) -> BTreeMap<String, String> {
    let mut m = BTreeMap::new();
    m.insert(
        "reaplog".to_string(),
        env("SPIRA_REAPLOG").unwrap_or_default(),
    );
    m.insert(
        "gh_timeout".to_string(),
        env("GH_TIMEOUT")
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "120".into()),
    );
    m
}

/// lib.sh `json_only`: the answer from its first `[` or `{` line on, parsed.
pub fn json_only(text: &str) -> Option<Value> {
    let start = text
        .lines()
        .position(|l| matches!(l.trim_start().chars().next(), Some('[' | '{')))?;
    let body: Vec<&str> = text.lines().skip(start).collect();
    serde_json::from_str(body.join("\n").trim()).ok()
}

const PREFETCH_IDS: usize = 100;

pub struct Real {
    home: PathBuf,
    run: PathBuf,
    reaplog: PathBuf,
    status: String,
    settings: BTreeMap<String, String>,
    pub submitted_label: String,
    /// `SPIRA_GH`, a registered config key; empty means the system gh.
    gh: String,
    beads: RefCell<Option<BTreeMap<String, Value>>>,
    /// The sweep's one `spira-lc list`, keyed by bead id: the claim witness for every bead
    /// the pass judges (sp-mve9i).
    claims: RefCell<Option<std::collections::HashMap<String, spira_store::lc_state::Row>>>,
    /// Set when the forge or the store gave no answer and a fact was read as its negative.
    unanswered: Cell<bool>,
    /// The store client; `None` resolves the configured one per call.
    lc: Option<LcClient>,
    /// The repository registry; `None` resolves it from the process's config per call.
    registry: Option<spira_config::repos::Registry>,
}

impl Real {
    /// Read the context once. Err: lib.sh could not be loaded, or it names no repository.
    /// Used by the full sweep, which needs the repository list; the chokepoint subcommands
    /// (destroy-worktree/destroy-branch/witness/reap-landed-branch) use `minimal` instead —
    /// they are handed a repo PATH directly, as the retired bash functions were, and must
    /// not be made to depend on the repo-name registry resolving at all.
    pub fn new(home: PathBuf, status: Option<String>) -> Result<(Real, Vec<Repo>), String> {
        let run = run_dir()?;
        let mut r = Real::minimal(home, run.clone(), status).with_reaplog(reaplog_path_in(&run));
        // The two settings the retired context seam echoed from lib.sh's environment.
        r.settings = context_settings(&|k| std::env::var(k).ok());
        // spira_repos/repo_root/repo_land_queued (family U) in-process (sp-k6lku, "wave
        // 4.13"), not this seam's own loop — Registry::all() always puts the home repo
        // first, so (unlike the retired bash loop) this can no longer come back empty.
        let repos = r.repos();
        // SPIRA_SUBMITTED_LABEL/SPIRA_GH are registered config keys (spira/conf.d) — the one
        // source of config, read here rather than through the lib.sh context seam's own
        // (now-removed) `${VAR:-default}` echoes.
        r.submitted_label = spira_config::process::cfg("SPIRA_SUBMITTED_LABEL")?;
        r.gh = spira_config::process::cfg("SPIRA_GH")?;
        Ok((r, repos))
    }

    /// No context seam call at all — just `home`/`status`, for a caller that only needs
    /// the Base/Bead seams (each self-contained) and never the repository registry.
    pub fn minimal(home: PathBuf, run: PathBuf, status: Option<String>) -> Real {
        Real {
            home,
            reaplog: run.join(REAPLOG_NAME),
            run,
            status: status.unwrap_or_default(),
            settings: BTreeMap::new(),
            submitted_label: String::new(),
            gh: String::new(),
            beads: RefCell::new(None),
            claims: RefCell::new(None),
            unanswered: Cell::new(false),
            lc: None,
            registry: None,
        }
    }

    /// Every repository question through `r` instead of the process's config (a test's own).
    pub fn with_registry(mut self, r: spira_config::repos::Registry) -> Real {
        self.registry = Some(r);
        self
    }

    /// Where reap-log lines go; `minimal` defaults to `reap.log` under its run directory.
    pub fn with_reaplog(mut self, path: PathBuf) -> Real {
        self.reaplog = path;
        self
    }

    /// The forge program and its per-call timeout in seconds, for `pr_merged_tip`, from a
    /// caller that pinned them (the scheduler's `hel.sweep`).
    pub fn with_gh(mut self, gh: &str, timeout_secs: &str) -> Real {
        self.gh = gh.to_string();
        self.settings
            .insert("gh_timeout".to_string(), timeout_secs.to_string());
        self
    }

    /// Every store call through `c` instead of the configured client (a test's scripted one).
    pub fn with_lc(mut self, c: LcClient) -> Real {
        self.lc = Some(c);
        self
    }

    /// `gh pr view` through `spawn`, counted as `hel:pr-view` when it exits. Exit 1 with "no pull
    /// requests found" is an answer; any other failure is kept with gh's exit code and stderr.
    pub(crate) fn pr_view_via(
        &self,
        sink: &spira_otel::metrics::MetricsSink,
        repo: &Path,
        br: &str,
        spawn: &dyn Fn(&[&str], &Path) -> std::io::Result<std::process::Output>,
    ) -> PrView {
        let argv = [
            "pr",
            "view",
            br,
            "--json",
            "state,headRefOid",
            "-q",
            r#"select(.state=="MERGED") | .headRefOid"#,
        ];
        let o =
            match forge::spend::counted_output(sink, "hel:pr-view", &argv, || spawn(&argv, repo)) {
                Ok(o) => o,
                Err(e) => {
                    return PrView::Failed(PrFailure {
                        code: None,
                        stderr: e.to_string(),
                    })
                }
            };
        let stderr = String::from_utf8_lossy(&o.stderr).trim().to_string();
        if !o.status.success() && !stderr.contains("no pull requests found") {
            return PrView::Failed(PrFailure {
                code: o.status.code(),
                stderr,
            });
        }
        let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
        PrView::Answered((!s.is_empty()).then_some(s))
    }

    pub(crate) fn pr_merged_tip_via(
        &self,
        sink: &spira_otel::metrics::MetricsSink,
        repo: &Path,
        br: &str,
        spawn: &dyn Fn(&[&str], &Path) -> std::io::Result<std::process::Output>,
    ) -> Option<String> {
        match self.pr_view_via(sink, repo, br, spawn) {
            PrView::Answered(tip) => tip,
            PrView::Failed(_) => {
                self.unanswered.set(true);
                None
            }
        }
    }

    fn gh_spawn(&self, argv: &[&str], dir: &Path) -> std::io::Result<std::process::Output> {
        Command::new("timeout")
            .arg(self.setting("gh_timeout", "5"))
            .arg(if self.gh.is_empty() { "gh" } else { &self.gh })
            .args(argv)
            .current_dir(dir)
            .stdin(Stdio::null())
            .counted()
            .output()
    }

    /// The store, in-process over the lifecycle socket.
    fn lc(&self) -> Result<LcClient, String> {
        match &self.lc {
            Some(c) => Ok(c.clone()),
            None => LcClient::configured(),
        }
    }

    /// One bead-content read (`spira-lc content <argv> --json`), parsed; `None` when the store
    /// did not answer with JSON.
    fn content_json(&self, argv: &[&str]) -> Option<Value> {
        let mut a = vec!["content"];
        a.extend_from_slice(argv);
        a.push("--json");
        let out = self.lc().ok()?.answer(&a).ok()?;
        json_only(&out)
    }

    fn setting(&self, k: &str, default: &str) -> String {
        self.settings
            .get(k)
            .filter(|v| !v.is_empty())
            .cloned()
            .unwrap_or_else(|| default.to_string())
    }

    /// The repo registry, in-process (sp-o88bx, "wave 4.12": family W — `spira_landref`/
    /// `spira_landrefs`/`ref_remote` — the `Op::Base` seam used to shell into, one bash
    /// subprocess per checkout). `Registry::from_env` (sp-k6lku, following the structural
    /// fix for sp-z3eyk) is the one production door onto a registry — building one from
    /// a bare `std::env::vars()` directly, with no resolution, found NO map and NO
    /// landref in production (conf.sh exports none of `SPIRA_REPO_MAP`/`SPIRA_HOME_REPO`/
    /// `SPIRA_REPO`/`SPIRA_REPO_DERIVED`); `from_env` resolves them in-process instead.
    fn repo_registry(&self) -> spira_config::repos::Registry {
        if let Some(r) = &self.registry {
            return r.clone();
        }
        spira_config::repos::Registry::from_env(std::env::vars().collect(), &self.home)
    }

    /// Every registered repository, the home repo first, from the registry in-process.
    pub fn repos(&self) -> Vec<Repo> {
        let reg = self.repo_registry();
        reg.all()
            .into_iter()
            .map(|name| {
                let root = reg.root(&name).map(PathBuf::from);
                let forge_queued = reg.land_forge_queued(&name);
                Repo {
                    name,
                    root,
                    forge_queued,
                }
            })
            .collect()
    }

    /// Whether, since the last [`Real::forget`], a "no" was only the lack of an answer: it must not
    /// be held as the repository's state.
    pub fn unanswered(&self) -> bool {
        self.unanswered.get()
    }

    /// Drops the prefetched records, so one repository's are never read for the next.
    pub fn forget(&self) {
        self.unanswered.set(false);
        *self.beads.borrow_mut() = None;
        *self.claims.borrow_mut() = None;
    }

    /// `SPIRA_RUN`, through [`run_dir`] — not through the context seam, so this works
    /// whether or not that seam ran.
    pub fn run(&self) -> PathBuf {
        self.run.clone()
    }

    fn resume_path(&self, repo: &str) -> PathBuf {
        self.run
            .join(format!("hel-resume.{}", repo.replace('/', "_")))
    }

    /// `${SPIRA_REAPLOG:-$SPIRA_RUN/reap.log}` — the chokepoint's own log, as a real path
    /// (distinct from the `World::reaplog` trait method, which is display text for a "see
    /// …" message and keeps its existing placeholder default unchanged).
    pub fn reaplog_path(&self) -> PathBuf {
        self.reaplog.clone()
    }

    /// `bdq label remove <id> <label>`, needed by
    /// `reap::reap_landed_branch` (law-branch-affinity-is-recorded) but not part of the
    /// `World` trait since nothing else in this crate calls it standalone.
    pub fn label_remove(&self, id: &str, label: &str) {
        if let Ok(c) = self.lc() {
            let _ = c.call(&["content", "update", id, "--remove-label", label]);
        }
    }

    pub fn resolve_repo(&self, arg: &str) -> Result<PathBuf, String> {
        reap::resolve_repo(&self.repo_registry(), arg)
    }

    /// `hel destroy-branch`'s own entry point: the trait only has the combined `send`
    /// (witness recheck + full reap), so a standalone destroy-branch (for bash callers that
    /// are not the sweep itself — lib.sh's `spira_destroy_branch` shim) goes
    /// through this instead.
    #[allow(clippy::too_many_arguments)]
    pub fn destroy_branch(
        &self,
        id: &str,
        br: &str,
        repo: &Path,
        why: &str,
        caller: &str,
        base: Option<&str>,
    ) -> Result<(), reap::DestroyBranchErr> {
        reap::destroy_branch(
            &self.run(),
            &self.reaplog_path(),
            id,
            br,
            repo,
            why,
            caller,
            base,
            self,
        )
    }

    /// `hel salvage`'s own entry point.
    pub fn salvage(&self, id: &str, w: &Path) -> Result<Option<PathBuf>, String> {
        reap::salvage(&self.run(), &self.reaplog_path(), id, w)
    }
}

fn p(x: &Path) -> String {
    x.to_string_lossy().into_owned()
}

impl Real {
    fn lc_row(&self, id: &str) -> Option<spira_store::lc_state::Row> {
        match self.claims.borrow().as_ref() {
            Some(m) => m.get(id).cloned(),
            None => self
                .lc()
                .and_then(|c| spira_store::lc_state::row_on(&c, id))
                .ok()
                .flatten(),
        }
    }
}

impl World for Real {
    fn base(&self, root: &Path) -> Option<Base> {
        // spira_config::repos (sp-o88bx, "wave 4.12") in-process, instead of the
        // spira_landref/spira_landrefs/ref_remote Op::Base bash seam.
        let reg = self.repo_registry();
        let root_s = p(root);
        let read = || {
            let (landref, local) = spira_config::repos::landrefs(&reg, &root_s)?;
            let landrefs = match &local {
                Some(l) => vec![landref.clone(), l.clone()],
                None => vec![landref.clone()],
            };
            let remote = spira_config::repos::ref_remote(&landref, Some(&root_s));
            Some(Base {
                landref,
                landrefs,
                remote,
            })
        };
        // Held while its inputs stand: the declared base, the checkout's config and its refs.
        let declared = reg.name_at(&root_s).and_then(|n| reg.base(&n));
        let key = spira_config::git_refs::refs_digest(root)
            .zip(spira_config::git_refs::config_stamp(root))
            .map(|(refs, config)| format!("{refs:x}|{config}|{declared:?}"));
        match key {
            Some(key) => spira_config::git_refs::held(root, "hel base", &key, || {
                read().ok_or_else(String::new)
            })
            .ok(),
            None => read(),
        }
    }
    fn prefetch(&self, ids: &[String]) -> Result<(), String> {
        if !self.status.is_empty() || ids.is_empty() {
            return Ok(());
        }
        let c = self.lc()?;
        let mut map: BTreeMap<String, Value> = BTreeMap::new();
        for chunk in ids.chunks(PREFETCH_IDS) {
            let out = c.answer(&[
                "content",
                "list",
                "--all",
                "--limit",
                "0",
                "--json",
                "--id",
                &chunk.join(","),
            ])?;
            let Some(Value::Array(rows)) = json_only(&out) else {
                return Err("the store's bead read was not a JSON array".into());
            };
            map.extend(
                rows.into_iter()
                    .filter_map(|r| Some((r.get("id")?.as_str()?.to_string(), r))),
            );
        }
        let mut rows = Vec::new();
        for chunk in ids.chunks(PREFETCH_IDS) {
            rows.extend(spira_store::lc_state::parse_rows(&c.answer(&[
                "list",
                "--ids",
                &chunk.join(","),
            ])?)?);
        }
        *self.beads.borrow_mut() = Some(map);
        *self.claims.borrow_mut() = Some(spira_store::lc_state::index(rows));
        Ok(())
    }
    fn witness(&self, id: &str) -> Option<String> {
        if let Some(m) = self.claims.borrow().as_ref() {
            return reap::holder_witnesses(&self.run(), id, &Cached(m.get(id).cloned()));
        }
        reap::holder_witnesses(&self.run(), id, self)
    }
    fn bead(&self, id: &str) -> Option<Value> {
        if let Some(m) = self.beads.borrow().as_ref() {
            return m.get(id).cloned();
        }
        let v = self.content_json(&["show", id])?;
        match v {
            Value::Array(mut xs) if !xs.is_empty() => Some(xs.swap_remove(0)),
            Value::Object(_) => Some(v),
            _ => None,
        }
    }
    /// send_branch: the mid-send recheck, then the verified deletion — in one call so
    /// nothing can claim the bead between the two, exactly as the retired bash seam ran
    /// both in one process.
    fn send(&self, id: &str, br: &str, repo: &Path, why: &str, caller: &str) -> Sent {
        if let Some(held) = reap::holder_witnesses(&self.run(), id, self) {
            return Sent::Held(held);
        }
        // The base and its remote, re-derived here exactly as lib.sh's own
        // spira_reap_landed_branch re-derived them rather than trusting a value the sweep
        // read earlier in the pass.
        let base_info = self.base(repo);
        let base_ref = base_info.as_ref().map(|b| b.landref.as_str());
        let remote = base_info.as_ref().and_then(|b| b.remote.as_deref());
        let (run, reaplog_path) = (self.run(), self.reaplog_path());
        match reap::reap_landed_branch(
            &run,
            &reaplog_path,
            id,
            br,
            repo,
            why,
            caller,
            base_ref,
            remote,
            self,
            &|m| self.log(m),
            &|i, l| self.label_remove(i, l),
        ) {
            reap::ReapOutcome::Done => Sent::Done,
            reap::ReapOutcome::Queued => Sent::Queued,
            reap::ReapOutcome::Failed(m) => Sent::Failed(m),
        }
    }
    fn close_on_land(&self, id: &str, sha: &str) {
        if let Err(e) = self
            .lc()
            .and_then(|c| spira_store::lifecycle_row::record_landed_on(&c, id, sha, "hel"))
        {
            self.log(&format!("close_on_land {id}: {e}"));
        }
    }
    fn destroy_worktree(&self, id: &str, w: &Path, repo: &Path, why: &str) -> Result<(), String> {
        reap::destroy_worktree(&self.run(), &self.reaplog_path(), id, w, repo, why, self)
    }
    fn resume_after(&self, repo: &str) -> Option<String> {
        std::fs::read_to_string(self.resume_path(repo))
            .ok()
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
    }
    fn set_resume_after(&self, repo: &str, br: Option<&str>) {
        let path = self.resume_path(repo);
        match br {
            Some(b) => {
                let _ = std::fs::write(&path, b);
            }
            None => {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
    fn prune(&self, repo: &Path) {
        reap::prune_worktrees(&self.reaplog_path(), repo);
        let landrefs = self.base(repo).map(|b| b.landrefs).unwrap_or_default();
        reap::reap_strays(&self.run, &self.reaplog_path(), repo, &landrefs);
    }
    fn lc_past_builder(&self, id: &str) -> bool {
        let row = match self.claims.borrow().as_ref() {
            Some(m) => m.get(id).cloned(),
            None => self
                .lc()
                .and_then(|c| spira_store::lc_state::row_on(&c, id))
                .ok()
                .flatten(),
        };
        row.is_some_and(|r| r.past_builder())
    }
    fn lc_terminal(&self, id: &str) -> bool {
        self.lc_row(id).is_some_and(|r| r.terminal())
    }
    fn lc_state(&self, id: &str) -> Option<String> {
        self.lc_row(id).map(|r| r.state)
    }
    fn lc_asking(&self, id: &str) -> bool {
        self.lc_row(id)
            .is_some_and(|r| !r.terminal() && r.held("ask"))
    }
    fn lc_landed(&self, id: &str) -> bool {
        if let Some(m) = self.claims.borrow().as_ref() {
            return m.get(id).is_some_and(|r| r.state == "LANDED");
        }
        // Bounded: a hung record answers "not landed".
        let state = self.lc().and_then(|c| {
            c.within(Duration::from_secs(5))
                .answer(&["state", id])
                .map_err(|e| e.to_string())
        });
        self.unanswered.set(self.unanswered.get() || state.is_err());
        state.is_ok_and(|s| s.trim() == "LANDED")
    }
    fn content_on_base(&self, id: &str, proof: &str) {
        if let Ok(c) = self.lc() {
            if let Err(e) = spira_store::lifecycle_row::content_on_base_on(&c, id, proof, "hel") {
                self.log(&format!("hel: content-on-base {id}: {e}"));
            }
        }
    }
    fn pr_merged_tip(&self, repo: &Path, br: &str) -> Option<String> {
        let sink = forge::telemetry::sink();
        self.pr_merged_tip_via(&sink, repo, br, &|argv, dir| self.gh_spawn(argv, dir))
    }
    fn pr_view(&self, repo: &Path, br: &str) -> PrView {
        let sink = forge::telemetry::sink();
        self.pr_view_via(&sink, repo, br, &|argv, dir| self.gh_spawn(argv, dir))
    }
    fn emit(&self, line: &str) {
        println!("{line}");
    }
    fn log(&self, msg: &str) {
        println!("{} spira: {msg}", reap::utc_now());
    }
    fn reaplog(&self) -> String {
        self.setting("reaplog", "the reap log")
    }
    fn worktrees(&self) -> PathBuf {
        self.run().join("worktree")
    }
}

/// A row from the prefetched `spira-lc list`: the listing answered, so a bead missing from it
/// has no row.
struct Cached(Option<spira_store::lc_state::Row>);

impl reap::ClaimProbe for Cached {
    fn probe(&self, _id: &str) -> Result<Option<spira_store::lc_state::Row>, String> {
        Ok(self.0.clone())
    }
}

impl reap::ClaimProbe for Real {
    /// `spira-lc show <id>`: the bead's lifecycle row, the one claim question
    /// `reap::holder_witnesses` cannot answer itself.
    fn probe(&self, id: &str) -> Result<Option<spira_store::lc_state::Row>, String> {
        spira_store::lc_state::row_on(&self.lc()?, id)
    }

    fn note(&self, id: &str, text: &str) -> Result<(), String> {
        let argv = ["content", "note", id, "--stdin", "--writer", "hel"];
        let r = self
            .lc()?
            .call_stdin(&argv, text)
            .map_err(|e| e.to_string())?;
        (r.code == 0)
            .then_some(())
            .ok_or_else(|| format!("content note exited {}: {}", r.code, r.out.trim()))
    }
}

const REAPLOG_NAME: &str = "reap.log";

/// `$SPIRA_REAPLOG`, else `reap.log` under `run`.
pub fn reaplog_path_in(run: &Path) -> PathBuf {
    match spira_config::process::cfg("SPIRA_REAPLOG") {
        Ok(rl) if !rl.is_empty() => PathBuf::from(rl),
        _ => run.join(REAPLOG_NAME),
    }
}

/// `SPIRA_RUN`, a registered config key (spira/conf.d) — the one source of config, through
/// `spira_config::process::cfg`; an error, named, when it cannot resolve. An empty run
/// directory would put the reap log at the filesystem root.
pub fn run_dir() -> Result<PathBuf, String> {
    spira_config::process::cfg("SPIRA_RUN")
        .map(PathBuf::from)
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tkw983j)]
    #[test]
    fn a_pr_view_through_a_fake_gh_is_counted_once_under_hel_pr_view() {
        use std::os::unix::process::ExitStatusExt;
        let dir = testkit::TempDir::new("hel-real-pr-view");
        let r = Real::minimal(dir.path().to_path_buf(), dir.join("run"), None);
        let fake = |_: &[&str], _: &Path| {
            Ok(std::process::Output {
                status: std::process::ExitStatus::from_raw(0),
                stdout: b"abc123\n".to_vec(),
                stderr: Vec::new(),
            })
        };
        let (tip, got) = spira_otel::metrics::fixture::capture(|sink| {
            r.pr_merged_tip_via(sink, dir.path(), "spira/sp-x", &fake)
        });
        assert_eq!(tip.as_deref(), Some("abc123"));
        let series: Vec<_> = got
            .iter()
            .filter(|s| s.name == forge::spend::CALLS)
            .collect();
        assert_eq!(series.len(), 1, "{got:?}");
        assert_eq!(
            (
                series[0].label("caller"),
                series[0].label("outcome"),
                series[0].value as u64
            ),
            (Some("hel:pr-view"), Some("fresh"), 1)
        );
    }

    #[test_id(tq7hc2m)]
    #[test]
    fn an_empty_gh_key_is_the_gh_on_path_from_config_and_pinned() {
        let dir = testkit::TempDir::new("hel-real-empty-gh");
        testkit::write_exe(&dir.join("gh"), "#!/bin/sh\necho abc123\n");
        let run = dir.join("run").display().to_string();
        let toml = spira_config::process::fixture_toml(
            dir.path(),
            &[("SPIRA_GH", ""), ("SPIRA_RUN", &run)],
        );
        let path = format!("{}:{}", dir.path().display(), testkit::script_path());
        let _env = testkit::env(&[
            ("SPIRA_TOML", Some(toml.to_str().unwrap())),
            ("PATH", Some(&path)),
        ]);
        let (configured, _) = Real::new(dir.path().to_path_buf(), None).unwrap();
        let pinned =
            Real::minimal(dir.path().to_path_buf(), dir.join("run"), None).with_gh("", "60");
        for r in [configured, pinned] {
            assert_eq!(
                r.pr_merged_tip(dir.path(), "spira/sp-x").as_deref(),
                Some("abc123")
            );
        }
    }

    #[test_id(tfyenyn)]
    #[test]
    fn a_forge_or_store_read_with_no_answer_is_told_apart_from_a_no() {
        use std::os::unix::process::ExitStatusExt;
        let (_s, r, dir) = over(|a| {
            if a[1] == "sp-silent" {
                (2, "cannot tell".into())
            } else {
                (0, "SUBMITTED\n".into())
            }
        });
        let gh = |code: i32, err: &'static str| {
            move |_: &[&str], _: &Path| {
                Ok(std::process::Output {
                    status: std::process::ExitStatus::from_raw(code << 8),
                    stdout: vec![],
                    stderr: err.as_bytes().to_vec(),
                })
            }
        };
        let sink = spira_otel::metrics::MetricsSink::new(None, "hel", Duration::from_secs(1));
        r.pr_merged_tip_via(&sink, dir.path(), "spira/sp-x", &gh(0, ""));
        r.pr_merged_tip_via(
            &sink,
            dir.path(),
            "spira/sp-x",
            &gh(1, "no pull requests found for branch"),
        );
        assert!(!r.lc_landed("sp-a") && !r.unanswered());
        for (code, err) in [(124, ""), (1, "error connecting to api.github.com")] {
            r.forget();
            r.pr_merged_tip_via(&sink, dir.path(), "spira/sp-x", &gh(code, err));
            assert!(r.unanswered(), "gh exit {code} {err:?}");
        }
        r.forget();
        assert!(!r.lc_landed("sp-silent") && r.unanswered());
    }

    #[test_id(tsqwuc8)]
    #[test]
    fn the_resume_cursor_round_trips_per_repository_and_clears() {
        let dir = testkit::TempDir::new("hel-real-resume");
        std::fs::create_dir_all(dir.join("run")).unwrap();
        let r = Real::minimal(dir.path().to_path_buf(), dir.join("run"), None);
        assert_eq!(r.resume_after("spira"), None);
        r.set_resume_after("spira", Some("spira/sp-m"));
        assert_eq!(r.resume_after("spira").as_deref(), Some("spira/sp-m"));
        assert_eq!(r.resume_after("other"), None);
        r.set_resume_after("spira", None);
        assert_eq!(r.resume_after("spira"), None);
    }

    #[test_id(tkgyod1)]
    #[test]
    fn base_is_none_for_a_path_that_is_not_a_git_checkout() {
        let dir = testkit::TempDir::new("hel-real-base-not-a-repo");
        let r = Real::minimal(dir.path().to_path_buf(), dir.join("run"), None);
        assert_eq!(r.base(dir.path()), None);
    }

    /// The store as a scripted socket: every argv is recorded and answered by `reply`.
    struct Store {
        seen: std::sync::Mutex<Vec<String>>,
        reply: fn(&[String]) -> (i32, String),
    }

    impl spira_store::lc_call::Transport for Store {
        fn exchange(
            &self,
            argv: &[String],
            _stdin: Option<&str>,
            _d: Duration,
        ) -> Result<spira_store::lc_call::Reply, String> {
            self.seen.lock().unwrap().push(argv.join(" "));
            let (code, out) = (self.reply)(argv);
            Ok(spira_store::lc_call::Reply {
                code,
                out,
                err: String::new(),
                read_ended: false,
            })
        }
    }

    fn over(
        reply: fn(&[String]) -> (i32, String),
    ) -> (std::sync::Arc<Store>, Real, testkit::TempDir) {
        let dir = testkit::TempDir::new("hel-real-store");
        let store = std::sync::Arc::new(Store {
            seen: Default::default(),
            reply,
        });
        let r = Real::minimal(dir.path().to_path_buf(), dir.join("run"), None)
            .with_lc(LcClient::over(store.clone(), true));
        (store, r, dir)
    }

    #[test_id(tloqyft)]
    #[test]
    fn the_bead_record_is_the_stores_content_verb_not_a_lib_sh_seam() {
        let (store, r, _d) = over(|a| match a.join(" ").as_str() {
            "content show sp-a --json" => (
                0,
                "warning: noise\n[{\"id\":\"sp-a\",\"status\":\"open\"}]\n".into(),
            ),
            _ => (1, String::new()),
        });
        assert_eq!(
            r.bead("sp-a")
                .and_then(|b| b["status"].as_str().map(str::to_string))
                .as_deref(),
            Some("open")
        );
        assert_eq!(
            *store.seen.lock().unwrap(),
            vec!["content show sp-a --json"]
        );
    }

    #[test_id(t6mv1r1)]
    #[test]
    fn the_writes_and_the_landed_read_go_to_the_store_in_process() {
        let (store, r, _d) = over(|a| match a[0].as_str() {
            "state" => (0, "LANDED\n".into()),
            "show" => (0, SUBMITTED_V3.into()),
            _ => (0, String::new()),
        });
        r.label_remove("sp-a", "branch:x");
        r.close_on_land("sp-a", "abc");
        r.content_on_base("sp-a", "proof");
        assert!(r.lc_landed("sp-a"));
        assert_eq!(
            *store.seen.lock().unwrap(),
            vec![
                "content update sp-a --remove-label branch:x",
                "show sp-a",
                r#"event bead sp-a --expect SUBMITTED --version 3 --actor hel --kind {"ContentOnBase":{"proof":"landed:abc"}}"#,
                "show sp-a",
                r#"event bead sp-a --expect SUBMITTED --version 3 --actor hel --kind {"ContentOnBase":{"proof":"proof"}}"#,
                "state sp-a"
            ]
        );
    }

    const SUBMITTED_V3: &str = r#"{"bead":{"state":"SUBMITTED","version":3}}"#;

    #[test_id(tc4s24m)]
    #[test]
    fn a_refused_content_on_base_sends_no_event_and_does_not_panic() {
        let (store, r, _d) = over(|_| (1, "refused".into()));
        r.content_on_base("sp-a", "merge-tree:abc");
        assert_eq!(*store.seen.lock().unwrap(), vec!["show sp-a".to_string()]);
    }

    #[test_id(t29w33i)]
    #[test]
    fn content_on_base_is_sent_as_a_bead_event_because_the_socket_refuses_the_caller_verb() {
        let (store, r, _d) = over(|a| match a[0].as_str() {
            "content-on-base" => (2, "usage: spira-lc show ...".into()),
            "show" => (0, SUBMITTED_V3.into()),
            _ => (0, String::new()),
        });
        r.content_on_base("sp-a", "merge-tree:abc");
        assert_eq!(
            *store.seen.lock().unwrap(),
            vec![
                "show sp-a".to_string(),
                r#"event bead sp-a --expect SUBMITTED --version 3 --actor hel --kind {"ContentOnBase":{"proof":"merge-tree:abc"}}"#.to_string()
            ]
        );
    }

    #[test_id(t8rfz7q)]
    #[test]
    fn a_store_that_does_not_say_landed_is_not_landed() {
        let (_s, r, _d) = over(|_| (2, "cannot tell".into()));
        assert!(!r.lc_landed("sp-a"));
        assert_eq!(r.bead("sp-a"), None);
    }

    fn bounded_store(a: &[String]) -> (i32, String) {
        if spira_store::lc_call::reads_whole_history(a) {
            return (3, "reads every bead ever filed and is refused".into());
        }
        match a[0].as_str() {
            "content" if a.iter().any(|x| x == "--id") => (0, r#"[{"id":"sp-a","labels":[]},{"id":"sp-b","labels":[]},{"id":"sp-c","labels":[]}]"#.into()),
            "list" if a.iter().any(|x| x == "--ids") => (
                0,
                r#"[{"bead_id":"sp-a","state":"LANDED"},{"bead_id":"sp-b","state":"WORKING","holder":"w"},{"bead_id":"sp-c","state":"READY"}]"#.into(),
            ),
            _ => (1, String::new()),
        }
    }

    #[test_id(t20n0xi)]
    #[test]
    fn a_prefetch_of_the_judged_ids_reads_no_whole_history_and_no_per_bead_show() {
        let (store, r, _d) = over(bounded_store);
        let ids: Vec<String> = ["sp-a", "sp-b", "sp-c"].map(String::from).to_vec();
        r.prefetch(&ids).unwrap();
        for id in &ids {
            assert!(r.bead(id).is_some(), "{id} is served from the prefetch");
            let _ = r.witness(id);
        }
        assert!(r.lc_past_builder("sp-a"));
        assert!(!r.lc_past_builder("sp-c"));
        let seen = store.seen.lock().unwrap();
        assert!(
            !seen
                .iter()
                .any(|s| s.starts_with("show ") || s.starts_with("content show")),
            "{seen:?}"
        );
    }

    #[test_id(t86rtgh)]
    #[test]
    fn a_refused_or_faulted_branch_read_is_an_error_with_the_stores_text_and_caches_nothing() {
        let (_s, r, _d) = over(|a| {
            if a[0] == "content" {
                (2, "store deadline passed".into())
            } else {
                bounded_store(a)
            }
        });
        let e = r.prefetch(&["sp-a".to_string()]).unwrap_err();
        assert!(e.contains("store deadline passed"), "{e}");
        assert!(r.beads.borrow().is_none() && r.claims.borrow().is_none());
    }

    #[test_id(tdaasl9)]
    #[test]
    fn a_faulted_lifecycle_read_is_an_error_with_the_stores_text_and_caches_nothing() {
        let (_s, r, _d) = over(|a| {
            if a[0] == "list" {
                (2, "lifecycle deadline passed".into())
            } else {
                bounded_store(a)
            }
        });
        let e = r.prefetch(&["sp-a".to_string()]).unwrap_err();
        assert!(e.contains("lifecycle deadline passed"), "{e}");
        assert!(r.beads.borrow().is_none() && r.claims.borrow().is_none());
    }

    #[test_id(to8eucv)]
    #[test]
    fn an_empty_id_list_makes_no_store_call() {
        let (store, r, _d) = over(bounded_store);
        r.prefetch(&[]).unwrap();
        assert!(store.seen.lock().unwrap().is_empty());
    }

    #[test_id(tsoh2mg)]
    #[test]
    fn the_context_settings_are_the_environment_lib_sh_saw() {
        let m = context_settings(&|k| (k == "SPIRA_REAPLOG").then(|| "r/reap.log".to_string()));
        assert_eq!(m["reaplog"], "r/reap.log");
        assert_eq!(m["gh_timeout"], "120");
    }
}
